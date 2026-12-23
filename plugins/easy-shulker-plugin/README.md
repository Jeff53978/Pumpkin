# pumpkin-easy-shulker-boxes

Server-side support voor de Fabric-mod [Easy Shulker Boxes](https://github.com/Fuzss/easy-shulker-boxes) (26.3, met Item Interactions en Puzzles Lib). Spelers met de mod kunnen shulker boxes en ender chests vanuit elk scherm vullen, legen en bekijken. Spelers zonder de mod merken er niets van.

| Kanaal | Richting | Inhoud |
| :-- | :-- | :-- |
| `iteminteractions:handshake` | beide | Alleen de registratie, zo herkennen beide kanten de mod. |
| `iteminteractions:main/0` | client → server | Muisknoppen en de stand voor losse items. |
| `iteminteractions:main/1` | client → server | Het gekozen vak. |
| `iteminteractions:main/2` | server → client | De hele ender chest. |
| `iteminteractions:main/3` | server → client | Eén vak van de ender chest. |
| `iteminteractions:main/4` | client → server | De ender chest na een wijziging in het creative-scherm, alleen voor spelers in creative. |
| `iteminteractions:main/5` | server → client | Welke items opslag hebben: de 17 shulker boxes en de ender chest. |

Menu's die hun klikken annuleren (graves, hub, admin, homes) gaan altijd voor.

## Installeren

Zet `pumpkin_easy_shulker_boxes.wasm` in de `plugins/` map. De server moet `inventory-interact-pickup` en `change-screen-slot` in de plugin-API hebben. Er is geen config.

## Bouwen

```bash
cargo build --release --target wasm32-wasip3
```
