# Pumpkin Voxy VSS plugin

The plugin targets the Fabric Voxy Server Side client for Minecraft 1.21.11. It builds against Pumpkin's local plugin API/WIT and must be compiled for `wasm32-wasip2`.

On first load it creates `plugins/data/pumpkin-voxy-vss/vss-server-config.json`. Restart Pumpkin after editing it.

| Setting | Default | Purpose |
| --- | ---: | --- |
| `enabled` | `true` | Enable VSS requests and streaming. |
| `lod_distance_chunks` | `512` | Maximum server-advertised radius. The client may choose a smaller radius in its Voxy settings. |
| `max_chunks_per_tick` | `16` | Maximum chunks processed per player per tick. |
| `max_pending_chunks_per_player` | `30000` | Bound each player's request queue. |
| `max_requests_per_packet` | `1024` | Reject oversized request payloads. |
| `enable_chunk_generation` | `true` | Force-load missing chunks so Pumpkin can generate them. |
| `generation_concurrency_limit_per_player` | `16` | Bound outstanding forced chunk loads per player. |
| `generation_concurrency_limit_global` | `64` | Bound outstanding forced chunk loads across all VSS players. |
| `bytes_per_second_limit_per_player` | `8388608` | Per-player pre-compression send cap. |
| `bytes_per_second_limit_global` | `67108864` | Global pre-compression send cap. |
| `data_version` | `4671` | Minecraft 1.21.11 registry/data version sent to VSS. |

The request queue is re-centered after player movement/teleport, using the active client's observed VSS radius. Chunk sections are read using one bulk Wasm host call per section rather than one host call per block.

Run `/lod pregen <block-x> <block-z> <radius-in-chunks>` in-game as an operator (permission `pumpkin-voxy-vss:command.lod`, granted to op level 2 by default) while connected with Voxy. It queues a circular chunk area, generates missing world chunks, serializes each Voxy LOD column, and saves it under the plugin data folder. Pre-generation does not stream the whole area to the client, avoiding outbound-buffer overflow; the client receives cached columns when it requests them. The maximum radius is 120 chunks. Pre-generation continues in the background; the command reports the queued chunk count.
