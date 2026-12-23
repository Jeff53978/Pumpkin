# Pumpkin Voxy VSS plugin

The plugin targets the Fabric Voxy Server Side client for Minecraft 1.21.11. It builds against Pumpkin's local plugin API/WIT and must be compiled for `wasm32-wasip3`.

On first load it creates `plugins/data/pumpkin-voxy-vss/vss-server-config.json`. Restart Pumpkin after editing it.

| Setting | Default | Purpose |
| --- | ---: | --- |
| `enabled` | `true` | Enable VSS requests and streaming. |
| `lod_distance_chunks` | `512` | Maximum server-advertised radius. The client may choose a smaller radius in its Voxy settings. |
| `max_chunks_per_tick` | `16` | Maximum chunks processed per player per tick. |
| `max_pending_chunks_per_player` | `30000` | Bound each player's request queue. |
| `max_requests_per_packet` | `1024` | Reject oversized request payloads. |
| `enable_chunk_generation` | `true` | Force-load chunks that players request and that are missing, so Pumpkin can generate them. |
| `generation_concurrency_limit_per_player` | `16` | Bound outstanding forced chunk loads per player. |
| `generation_concurrency_limit_global` | `64` | Bound outstanding forced chunk loads across all VSS players. |
| `bytes_per_second_limit_per_player` | `8388608` | Per-player pre-compression send cap. |
| `bytes_per_second_limit_global` | `67108864` | Global pre-compression send cap. |
| `data_version` | `4671` | Minecraft 1.21.11 registry/data version sent to VSS. |
| `adaptive_limits` | `true` | Scale the chunk, generation and tick-time limits with MSPT (see below). |
| `progress_report_interval_seconds` | `10` | How often pre-generation progress is posted to the console and to online operators. |

The request queue is re-centered after player movement/teleport, using the active client's observed VSS radius. Chunk sections are read using one bulk Wasm host call per section rather than one host call per block.

## Pre-generating LODs

No player needs to be online. Commands work from the server console or in-game (permission `pumpkin-voxy-vss:command.lod`, op level 2 by default):

| Command | Purpose |
| --- | --- |
| `/lod pregen <block-x> <block-z> <radius-in-chunks> [lodonly or chunkonly]` | Generate missing chunks in a circle (inside out) and cache their Voxy LOD columns. `lodonly` only caches LOD columns and skips the final world save; `chunkonly` only generates chunks. Maximum radius 512. |
| `/lod status` | Show progress of the running and queued jobs. |
| `/lod cancel` | Stop all jobs and release their force-loaded chunks. |

In-game the sender's world is used; from the console, the default world. Columns are cached for Voxy protocol 20 only (LSS 0.24 and newer); a protocol 18 client gets the chunks that are loaded. Pre-generation also works with `enable_chunk_generation` off, which only stops player requests from generating chunks. Clients get the cached columns when they request them. When players or explosions change a chunk, its column is cached again within about 10 seconds and the clients in range are told to request it. Jobs run one at a time on the server tick. Every `progress_report_interval_seconds` the console and online operators get a line like `[LOD] 480.2 chunks/s | 4122/11289 (36.5%) | ETA 17s | 1868 generating | MSPT 21.5 | x12.80`.

### Dynamic limits

With `adaptive_limits` on, the configured `max_chunks_per_tick`, `generation_concurrency_limit_global`, `generation_concurrency_limit_per_player` and the plugin's per-tick time budget (6 ms base) are multiplied by a scale factor (x0.25 to x16) that is re-evaluated every second against MSPT, against the 50 ms tick (20 TPS):

- below 30 ms, while work is waiting: x1.5
- 30 to 40 ms: unchanged
- above 40 ms: x0.8
- 50 ms or more: x0.5

The MSPT used here includes the plugin's own tick time, which the server's figure leaves out. The plugin never plans past 45 ms minus the server's own MSPT. Chunk generation itself runs on the server's worker threads, so more chunks generating at once is what uses more cores; serialization runs on the tick thread. This also applies to chunks streamed to Voxy players. The world is saved when a job finishes. Jobs are not persisted across restarts.

When the server runs without an interactive console, pre-approve the plugin's file access in `pumpkin.toml`: `allowed_permissions = ["fs.read.data", "fs.write.data"]` under `[plugins]`.

## Xaero's World Map (optional)

Set `"xaero": { "enabled": true }` in `vss-server-config.json` to serve Xaero's World Map data to
clients that have the **MapSyncer for Xaero's World Map** mod (Fabric 26.3, Xaero's World Map
1.40.11 or newer). The plugin speaks MapSyncer's `mapsyncer:*` protocol, so terrain the server
already has shows on the map without walking there.

- Chunks are scanned when they are loaded near a player (`capture_radius_chunks`) and when the
  LOD pre-generation (`/lod pregen`) reads them, and stored per region in `xaero/`.
- Overworld and end only. No light shading, water is the only overlay, colours come from the client.
- Not checked against a real client yet: join with the mod, run `/mapsyncer sync` on the client
  and look at the map.
