# pumpkin-appleskin

Server-side support voor de [AppleSkin](https://github.com/squeek502/AppleSkin) mod (getest tegen het protocol van 1.21.11-fabric).

Vanilla stuurt saturation alleen als die 0 wordt en exhaustion helemaal niet, dus zonder server-side support toont AppleSkin die niet goed. Deze plugin stuurt dezelfde pakketten als AppleSkin zelf:

| Kanaal | Inhoud | Wanneer |
| :-- | :-- | :-- |
| `appleskin:saturation` | float (4 bytes, big-endian) | Elke tick dat de saturation veranderd is. |
| `appleskin:exhaustion` | float | Als de exhaustion minstens 0,01 veranderd is. |
| `appleskin:natural_regeneration` | boolean (1 byte) | Als de gamerule `natural_health_regeneration` uit staat of verandert. |

Clients zonder AppleSkin negeren de pakketten. Bedrock-spelers worden overgeslagen.

## Installeren

Zet `pumpkin-appleskin.wasm` in de `plugins/` map. Er is geen config en de plugin vraagt geen extra rechten.

## Bouwen

```bash
cargo build --release --target wasm32-wasip2
```
