#!/usr/bin/env python3
"""Benchmark a Pumpkin server binary inside Docker.

Needs Linux with Docker and cgroup v2, and nothing but the Python standard library.

    python3 bench.py --binary ./pumpkin                      # everything
    python3 bench.py --binary ./pumpkin --quick              # a few minutes
    python3 bench.py --binary ./new --baseline old.json      # compare with an earlier run

Each run uses a throwaway world, publishes no ports and removes its container afterwards.
The server is driven through its console, so no players are involved: player networking
is not measured.
"""
import argparse
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

ANSI = re.compile(r"\x1b\[[0-9;]*m")
SEED = "1794945453147587878"
IMAGE = "debian:trixie-slim"


class Server:
    """One server process in its own container, driven through stdin."""

    def __init__(self, binary, folder, cpus=None, memory=None):
        self.name = f"pumpkin-bench-{os.getpid()}-{int(time.time() * 1000)}"
        command = ["docker", "run", "-i", "--rm", "--name", self.name,
                   "-v", f"{folder}:/server", "-v", f"{binary}:/usr/local/bin/pumpkin:ro",
                   "-w", "/server", "--user", f"{os.getuid()}:{os.getgid()}"]
        if cpus:
            command += ["--cpus", str(cpus)]
        if memory:
            command += ["--memory", memory]
        command += [IMAGE, "pumpkin"]
        self.log = []
        self.launched = time.monotonic()
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.STDOUT, text=True, bufsize=1)
        threading.Thread(target=self._read, daemon=True).start()
        self.cgroup = None

    def _read(self):
        for line in self.process.stdout:
            self.log.append((time.monotonic(), ANSI.sub("", line.rstrip())))

    def send(self, command):
        self.process.stdin.write(command + "\n")
        self.process.stdin.flush()

    def wait(self, pattern, since=0, timeout=600):
        """The first match of `pattern` in a line from index `since` on, with its time."""
        regex = re.compile(pattern)
        end = time.monotonic() + timeout
        index = since
        while time.monotonic() < end:
            while index < len(self.log):
                at, line = self.log[index]
                index += 1
                match = regex.search(line)
                if match:
                    return match, at
            if self.process.poll() is not None and index >= len(self.log):
                break
            time.sleep(0.01)
        tail = "\n".join(line for _, line in self.log[-15:])
        raise RuntimeError(f"no line matching {pattern!r}; last output:\n{tail}")

    def ask(self, command, pattern, timeout=120):
        since = len(self.log)
        self.send(command)
        return self.wait(pattern, since, timeout)[0]

    def started(self):
        _, at = self.wait(r"Started server")
        self.find_cgroup()
        return at - self.launched

    def find_cgroup(self):
        full = subprocess.run(["docker", "inspect", "-f", "{{.Id}}", self.name],
                              capture_output=True, text=True, check=True).stdout.strip()
        for candidate in (f"/sys/fs/cgroup/system.slice/docker-{full}.scope",
                          f"/sys/fs/cgroup/docker/{full}"):
            if os.path.isdir(candidate):
                self.cgroup = Path(candidate)

    def cpu_seconds(self):
        if not self.cgroup:
            return None
        text = (self.cgroup / "cpu.stat").read_text()
        return int(re.search(r"usage_usec (\d+)", text).group(1)) / 1e6

    def memory_mb(self, name="memory.current"):
        if not self.cgroup or not (self.cgroup / name).exists():
            return None
        return int((self.cgroup / name).read_text()) / 1048576

    def anonymous_mb(self):
        """Memory the server allocated itself, without the file cache."""
        if not self.cgroup:
            return None
        text = (self.cgroup / "memory.stat").read_text()
        return int(re.search(r"^anon (\d+)", text, re.M).group(1)) / 1048576

    def stop(self):
        began = time.monotonic()
        try:
            self.send("stop")
            self.process.wait(300)
        except (BrokenPipeError, subprocess.TimeoutExpired):
            subprocess.run(["docker", "rm", "-f", self.name], capture_output=True)
        return time.monotonic() - began

    def problems(self):
        return [line for _, line in self.log if re.search(r"\bERROR\b|panicked", line)]


def tick_query(server):
    average = float(server.ask("tick query", r"Average time per tick: ([\d.]+)")[1])
    match, _ = server.wait(r"P50: ([\d.]+)ms.*?P95: ([\d.]+)ms.*?P99: ([\d.]+)ms",
                           max(0, len(server.log) - 6), 30)
    return {"avg": average, "p50": float(match[1]), "p95": float(match[2]),
            "p99": float(match[3])}


def sample(server, seconds):
    """MSPT, CPU and memory over a stretch of at least `seconds`.

    The server reports the last 100 ticks, so each query covers a fresh five seconds.
    """
    queries, memory = [], []
    cpu_start, wall_start = server.cpu_seconds(), time.monotonic()
    for _ in range(max(1, round(seconds / 5))):
        time.sleep(5.2)
        queries.append(tick_query(server))
        memory.append(server.anonymous_mb())
    cpu_end, wall = server.cpu_seconds(), time.monotonic() - wall_start
    result = {f"mspt_{key}": round(statistics.median(q[key] for q in queries), 3)
              for key in ("avg", "p50", "p95", "p99")}
    # A tick that takes longer than 50 ms is what lowers the tick rate.
    result["tps"] = round(min(20.0, 1000 / max(result["mspt_avg"], 0.001)), 2)
    if cpu_start is not None:
        result["cpu_percent"] = round(100 * (cpu_end - cpu_start) / wall, 1)
        result["memory_mb"] = round(statistics.median(memory), 1)
    return result


def folder_mb(path):
    return round(sum(f.stat().st_size for f in Path(path).rglob("*") if f.is_file()) / 1048576, 1)


def prepare_config(binary, folder):
    """The binary's own default configuration, with a fixed seed."""
    server = Server(binary, folder)
    server.started()
    server.stop()
    config = Path(folder) / "pumpkin.toml"
    text = config.read_text()
    text = re.sub(r'^seed = .*$', f'seed = "{SEED}"', text, count=1, flags=re.M)
    config.write_text(text)
    for entry in Path(folder).iterdir():
        if entry.name.startswith("world"):
            shutil.rmtree(entry)


# ------------------------------------------------------------------------- scenarios

def bench_startup(args, folder, results):
    runs = []
    for run in range(args.repeat):
        for entry in Path(folder).iterdir():
            if entry.name.startswith("world"):
                shutil.rmtree(entry)
        row = {}
        for kind in ("new_world", "existing_world"):
            server = Server(args.binary, folder, args.cpus, args.memory)
            row[f"{kind}_s"] = server.started()
            time.sleep(3)
            row[f"{kind}_memory_mb"] = server.anonymous_mb()
            row[f"{kind}_shutdown_s"] = server.stop()
        runs.append(row)
        print(f"  startup run {run + 1}/{args.repeat}: {row['new_world_s']:.2f}s new, "
              f"{row['existing_world_s']:.2f}s existing")
    results["startup"] = {key: round(statistics.median(r[key] for r in runs), 3)
                          for key in runs[0] if runs[0][key] is not None}


def flat_platform(server, size):
    """A stone floor at y=200 over `size` x `size` blocks, in force-loaded chunks."""
    server.ask(f"forceload add 0 0 {size - 1} {size - 1}", r"[Ff]orce|[Mm]arked|chunk")
    deadline = time.monotonic() + 600
    corner = f"execute if loaded {size - 1} 200 {size - 1}"
    while "passed" not in server.ask(corner, r"Test (passed|failed)")[0]:
        if time.monotonic() > deadline:
            raise RuntimeError("the benchmark area never loaded")
        time.sleep(1)
    time.sleep(10)
    for x in range(0, size, 32):
        server.ask(f"fill {x} 199 0 {min(x + 31, size - 1)} 199 {size - 1} stone",
                   r"filled|No blocks")


def counted(server, selector):
    since = len(server.log)
    server.send(f"execute if entity @e[{selector}]")
    match, _ = server.wait(r"Test (passed|failed)(?:\D*?Count: (\d+))?", since, 120)
    return int(match[2] or 0)


def bench_world(args, folder, results):
    """Idle load, then tick time against the number of entities and block entities."""
    server = Server(args.binary, folder, args.cpus, args.memory)
    try:
        server.started()
        for rule in ("spawn_mobs false", "advance_time false", "random_tick_speed 3"):
            server.send(f"gamerule {rule}")
        server.send("time set midnight")
        time.sleep(args.settle)
        results["idle"] = sample(server, args.seconds)
        print(f"  idle: {results['idle']}")

        size = 96
        flat_platform(server, size)
        results["platform_idle"] = sample(server, args.seconds)
        results["entities"] = {}
        for kind in args.entities:
            rows = {}
            alive = 0
            for count in args.counts:
                # Spread evenly, so collisions grow with density and not with one pile.
                for index in range(alive, count):
                    x = 4 + (index * 7) % (size - 8)
                    z = 4 + (index * 7 // (size - 8)) * 3 % (size - 8)
                    if kind == "item":
                        nbt = '{Item:{id:"minecraft:stone",count:1},PickupDelay:32767,Age:-32768}'
                        server.send(f"summon item {x}.5 200 {z}.5 {nbt}")
                    else:
                        server.send(f"summon {kind} {x}.5 200 {z}.5")
                    if index % 200 == 199:
                        time.sleep(0.5)
                alive = count
                time.sleep(args.settle)
                row = sample(server, args.seconds)
                row["alive"] = counted(server, f"type={kind}")
                rows[str(count)] = row
                print(f"  {kind} x{count}: {row}")
            results["entities"][kind] = rows
            server.send(f"kill @e[type={kind}]")
            time.sleep(3)
            server.send("kill @e[type=item]")
            server.send("kill @e[type=experience_orb]")
            time.sleep(args.settle)

        hoppers = args.hoppers
        for index in range(hoppers):
            server.send(f"setblock {index % size} {201 + 2 * (index // size)} 0 hopper")
        time.sleep(args.settle)
        results["hoppers"] = {"count": hoppers, **sample(server, args.seconds)}
        print(f"  hoppers x{hoppers}: {results['hoppers']}")
        results["peak_memory_mb"] = server.memory_mb("memory.peak")
    finally:
        results["shutdown_s"] = round(server.stop(), 3)
        results.setdefault("errors", []).extend(server.problems()[:10])
    results["world_size_mb"] = folder_mb(Path(folder) / "world")


def bench_generation(args, folder, results):
    """Chunks generated per second, into a fresh world."""
    for entry in Path(folder).iterdir():
        if entry.name.startswith("world"):
            shutil.rmtree(entry)
    server = Server(args.binary, folder, args.cpus, args.memory)
    try:
        server.started()
        time.sleep(args.settle)
        # Force-loading is limited to 256 chunks a command.
        side = args.generate
        corners = [(x, z) for x in range(0, side, 16) for z in range(0, side, 16)]
        origin = 160
        cpu_start, start = server.cpu_seconds(), time.monotonic()
        for x, z in corners:
            x2, z2 = min(x + 15, side - 1), min(z + 15, side - 1)
            server.send(f"forceload add {(origin + x) * 16} {(origin + z) * 16} "
                        f"{(origin + x2) * 16} {(origin + z2) * 16}")
        waiting = [((origin + x) * 16, (origin + z) * 16)
                   for x in range(side) for z in range(side)]
        while waiting:
            x, z = waiting[-1]
            if "passed" in server.ask(f"execute if loaded {x} 100 {z}", r"Test (passed|failed)")[0]:
                waiting.pop()
            else:
                time.sleep(0.2)
            if time.monotonic() - start > 1800:
                raise RuntimeError(f"{len(waiting)} chunks still missing after 30 minutes")
        seconds = time.monotonic() - start
        results["generation"] = {
            "chunks": side * side,
            "seconds": round(seconds, 2),
            "chunks_per_second": round(side * side / seconds, 1),
        }
        if cpu_start is not None:
            results["generation"]["cpu_percent"] = round(
                100 * (server.cpu_seconds() - cpu_start) / seconds, 1)
            results["generation"]["peak_memory_mb"] = server.memory_mb("memory.peak")
        print(f"  generation: {results['generation']}")
    finally:
        server.stop()
        results.setdefault("errors", []).extend(server.problems()[:10])


def reset_world(folder):
    for entry in Path(folder).iterdir():
        if entry.name.startswith("world"):
            shutil.rmtree(entry)


def send_all(server, commands):
    """Sends many commands and returns once the server has run the last of them."""
    for index, command in enumerate(commands):
        server.send(command)
        if index % 500 == 499:
            counted(server, "type=player")
    counted(server, "type=player")


def stress_server(args, folder):
    reset_world(folder)
    server = Server(args.binary, folder, args.cpus, args.memory)
    server.started()
    for rule in ("spawn_mobs false", "advance_time false"):
        server.send(f"gamerule {rule}")
    server.send("time set midnight")
    flat_platform(server, args.area)
    time.sleep(args.settle)
    return server


def spread(count, side):
    """`count` positions evenly over a `side` x `side` area."""
    step = (side - 8) / max(1, int(count ** 0.5) + 1)
    columns = max(1, int((side - 8) / step))
    for index in range(count):
        yield (4 + (index % columns) * step, 4 + (index // columns % columns) * step)


ITEMS = ["stone", "dirt", "cobblestone", "oak_log", "iron_ingot", "wheat", "arrow", "bone"]


def bench_spread(args, folder, results):
    """Thousands of dropped items, then mobs on top, over many loaded chunks."""
    server = stress_server(args, folder)
    try:
        rows = results["spread"] = {"chunks": (args.area // 16) ** 2}
        rows["empty"] = sample(server, args.seconds)
        send_all(server, (
            f"summon item {x:.2f} 201 {z:.2f} "
            f'{{Item:{{id:"minecraft:{ITEMS[i % len(ITEMS)]}",count:1}},Age:-32768,PickupDelay:32767}}'
            for i, (x, z) in enumerate(spread(args.spread_items, args.area))))
        time.sleep(args.settle)
        rows["items"] = sample(server, args.seconds)
        rows["items"]["alive"] = counted(server, "type=item")
        print(f"  items: {rows['items']}")
        kinds = ["zombie", "cow", "villager", "skeleton", "sheep"]
        send_all(server, (f"summon {kinds[i % len(kinds)]} {x:.2f} 200 {z:.2f}"
                          for i, (x, z) in enumerate(spread(args.spread_mobs, args.area))))
        time.sleep(args.settle)
        rows["items_and_mobs"] = sample(server, args.seconds)
        print(f"  items and mobs: {rows['items_and_mobs']}")
        results["spread"]["peak_memory_mb"] = server.memory_mb("memory.peak")
    finally:
        server.stop()
        results.setdefault("errors", []).extend(server.problems()[:10])


def bench_tnt(args, folder, results):
    """A bomber's worth of primed TNT going off over a few seconds."""
    server = stress_server(args, folder)
    try:
        results["tnt"] = {}
        # In the middle of the loaded area: blasts throw TNT far, and TNT that lands outside
        # stops ticking, which would measure something else.
        corner = max(args.area // 2 - 32, 0)
        for count in args.tnt:
            for z in (corner, corner + 32):
                server.ask(f"fill {corner} 196 {z} {corner + 63} 199 {z + 31} stone",
                           r"filled|No blocks")
            time.sleep(args.settle)
            # Frozen while placing, so every run starts the fuses together.
            server.send("tick freeze")
            send_all(server, (
                f"summon tnt {corner + x:.2f} 201 {corner + z:.2f} {{fuse:{20 + i % 40}s}}"
                for i, (x, z) in enumerate(spread(count, 64))))
            cpu_start, start = server.cpu_seconds(), time.monotonic()
            server.send("tick unfreeze")
            while counted(server, "type=tnt"):
                if time.monotonic() - start > 600:
                    raise RuntimeError("the TNT never finished exploding")
                time.sleep(0.2)
            row = {"seconds": round(time.monotonic() - start, 2)}
            # Primed TNT lasts 59 ticks at most, so the last 100 ticks hold every explosion.
            row.update({f"mspt_{k}": v for k, v in tick_query(server).items()})
            if cpu_start is not None:
                row["cpu_seconds"] = round(server.cpu_seconds() - cpu_start, 2)
            row["items_left"] = counted(server, "type=item")
            results["tnt"][str(count)] = row
            print(f"  tnt x{count}: {row}")
            server.send("kill @e[type=item]")
            time.sleep(3)
    finally:
        server.stop()
        results.setdefault("errors", []).extend(server.problems()[:10])


# --------------------------------------------------------------------------- report

def flatten(value, prefix=""):
    if isinstance(value, dict):
        for key, item in value.items():
            yield from flatten(item, f"{prefix}.{key}" if prefix else key)
    elif isinstance(value, (int, float)):
        yield prefix, value


def report(results, baseline):
    before = dict(flatten(baseline)) if baseline else {}
    lines = [f"# Server benchmark, {results['meta']['when']}", "",
             f"Binary `{results['meta']['binary']}` on {results['meta']['host']}, "
             f"{results['meta']['cpus']} CPUs, {results['meta']['memory_gb']} GB.", ""]
    if baseline:
        lines += ["| measurement | baseline | now | change |", "|---|---|---|---|"]
    else:
        lines += ["| measurement | value |", "|---|---|"]
    for key, value in flatten({k: v for k, v in results.items() if k != "meta"}):
        shown = f"{value:g}" if isinstance(value, int) else f"{value:.2f}"
        if baseline:
            old = before.get(key)
            if old is None:
                lines.append(f"| {key} | | {shown} | |")
            else:
                change = f"{100 * (value - old) / old:+.1f}%" if old else ""
                lines.append(f"| {key} | {old:.2f} | {shown} | {change} |")
        else:
            lines.append(f"| {key} | {shown} |")
    if results.get("errors"):
        lines += ["", "## Errors in the server log", ""] + [f"- `{e}`" for e in results["errors"]]
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", required=True, help="Linux pumpkin binary to measure")
    parser.add_argument("--out", default="bench-results", help="folder for the report")
    parser.add_argument("--baseline", help="results.json of an earlier run to compare with")
    parser.add_argument("--quick", action="store_true", help="shorter samples, fewer counts")
    parser.add_argument("--cpus", type=float, help="limit the container's CPUs")
    parser.add_argument("--memory", help="limit the container's memory, e.g. 4g")
    parser.add_argument("--entities", default="armor_stand,item,cow,zombie,villager")
    parser.add_argument("--counts", default="100,250,500,1000")
    parser.add_argument("--hoppers", type=int, default=500)
    parser.add_argument("--generate", type=int, default=48, help="side of the area in chunks")
    parser.add_argument("--area", type=int, default=256, help="side of the stress area in blocks")
    parser.add_argument("--spread-items", type=int, default=5000)
    parser.add_argument("--spread-mobs", type=int, default=1000)
    parser.add_argument("--tnt", default="100,500,1000", help="amounts of primed TNT")
    parser.add_argument("--only", default="startup,world,spread,tnt,generation")
    args = parser.parse_args()
    args.binary = str(Path(args.binary).resolve())
    os.chmod(args.binary, 0o755)
    args.entities = [e for e in args.entities.split(",") if e]
    args.counts = sorted(int(c) for c in args.counts.split(","))
    args.tnt = sorted(int(c) for c in args.tnt.split(","))
    args.repeat, args.seconds, args.settle = 5, 30, 8
    if args.quick:
        args.repeat, args.seconds, args.settle = 2, 10, 4
        args.counts = args.counts[::2]
        args.generate = min(args.generate, 24)

    results = {"meta": {
        "when": time.strftime("%Y-%m-%d %H:%M"), "host": platform.node(),
        "binary": Path(args.binary).name, "cpus": args.cpus or os.cpu_count(),
        "memory_gb": round(os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES") / 2**30, 1),
        "load_before": os.getloadavg()[0],
    }}
    if results["meta"]["load_before"] > 1.0:
        print(f"warning: load is {results['meta']['load_before']:.1f}; results will be noisy")
    subprocess.run(["docker", "pull", "-q", IMAGE], check=True, capture_output=True)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix="pumpkin-bench-") as folder:
        prepare_config(args.binary, folder)
        for name, run in (("startup", bench_startup), ("world", bench_world),
                          ("spread", bench_spread), ("tnt", bench_tnt),
                          ("generation", bench_generation)):
            if name in args.only.split(","):
                print(f"[{name}]")
                run(args, folder, results)

    baseline = json.loads(Path(args.baseline).read_text()) if args.baseline else None
    (out / "results.json").write_text(json.dumps(results, indent=2))
    (out / "report.md").write_text(report(results, baseline))
    print(f"\nreport: {out / 'report.md'}\ndata:   {out / 'results.json'}")


if __name__ == "__main__":
    main()
