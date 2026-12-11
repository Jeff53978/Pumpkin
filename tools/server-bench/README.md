# Server benchmark

Measures a Pumpkin Linux binary inside Docker. Needs Docker, cgroup v2 and Python 3.

```sh
python3 bench.py --binary ./pumpkin                                   # about 20 minutes
python3 bench.py --binary ./pumpkin --quick                           # a few minutes
python3 bench.py --binary ./new --out new --baseline old/results.json # compare two builds
```

The server runs in a throwaway world with a fixed seed, publishes no ports and is removed
afterwards, so it can run next to a live server. Other load on the machine does make the
numbers noisier.

| scenario | measures |
|---|---|
| `startup` | time to start (new and existing world), memory at rest, shutdown time |
| `world` | idle MSPT/CPU/memory, MSPT per number of entities, hoppers, peak memory, world size |
| `spread` | MSPT with thousands of dropped items, then mobs too, over many loaded chunks |
| `tnt` | tick times and CPU while primed TNT goes off |
| `generation` | generated chunks per second, CPU and peak memory while generating |

MSPT values are the median of repeated `tick query` results (average, P50, P95, P99).
TPS is derived from the average: below 50 ms per tick it is 20. CPU is the container's
usage, where 100% is one core. Memory is what the server allocated itself, without the
file cache; `peak_memory_mb` includes it.

Not measured: player networking, because no clients connect.

Useful options: `--only spread,tnt`, `--area 256`, `--spread-items 5000`, `--spread-mobs 1000`, `--tnt 100,1000`, `--entities zombie,villager`,
`--counts 100,500`, `--hoppers 1000`, `--generate 64` (side in chunks), `--cpus 2`,
`--memory 4g`.

The report is written to `<out>/report.md`, the raw numbers to `<out>/results.json`.
