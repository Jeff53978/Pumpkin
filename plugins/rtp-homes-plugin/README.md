# pumpkin-rtp-homes

Random teleport, homes, TPA en een combat-timer voor Pumpkin, in één wasm-plugin.

## Commands

| Command | Wat het doet |
| :-- | :-- |
| `/rtp` (`/tpr`, `/wild`) | Teleporteert naar een veilige willekeurige plek rond de world spawn (standaard 10k x 10k). |
| `/home` of `/homes` | Opent een menu met een bed per home. Klik om te teleporteren, shift-rechtsklik om te verwijderen. |
| `/home <naam>` | Teleporteert direct naar die home. |
| `/sethome [naam]` | Zet een home op je huidige plek (zonder naam: `home`). |
| `/delhome <naam>` | Verwijdert een home. |
| `/tpa <speler>` | Vraagt of je naar een speler mag. Die krijgt klikbare **[ACCEPT]** en **[DENY]** knoppen. |
| `/tpahere <speler>` | Vraagt een speler naar jou toe te komen. |
| `/tpaccept [speler]`, `/tpdeny [speler]` | Accepteert of weigert een verzoek. |
| `/rtphomes reload` | Herlaadt de config (op-level 2). |

Elke teleport heeft een countdown (standaard 5 s). Tijdens de countdown mag je niet bewegen of in combat zijn, staat er een balk boven de hotbar en zien alle spelers enderman-deeltjes om je heen.

Wie geraakt wordt door een speler of mob, of zelf een speler slaat, is 8 s in combat. De resterende tijd staat boven de hotbar, en in combat kun je niet teleporteren.

## Installeren

1. Zet `pumpkin-rtp-homes.wasm` in de `plugins/` map van de server.
2. Keur de bestandsrechten goed in `pumpkin.toml`:

   ```toml
   [plugins.overrides."pumpkin-rtp-homes"]
   allowed_permissions = ["fs.read.data", "fs.write.data"]
   ```

3. De server moet `close-inventory` in de v0.1 plugin-API hebben (deze repo heeft dat).

## Config

`plugins/data/pumpkin-rtp-homes/config.json` wordt bij de eerste start aangemaakt; zie `config.example.json`. Homes staan in `homes.json` in dezelfde map.

- Kleuren: `&`-codes. `{p}` en `{a}` in teksten zijn de hoofd- en accentkleur (standaard paars `&5` en `&d`).
- `rtp.radius`: halve zijde van het vierkant rond het midden. 5000 geeft 10k x 10k. `center_x`/`center_z` leeg betekent de world spawn.
- `*_warmup_seconds`: duur van de countdown. `*_cooldown_seconds`: wachttijd tussen twee teleports (0 = uit).
- `combat.seconds`: duur van de combat-timer. `combat.tag_on_mob_damage`: ook combat bij schade door mobs.
- `rtp.unsafe_blocks`, `rtp.avoid_leaves`: waar je nooit op of in landt.

## Bouwen

```bash
cargo build --release --target wasm32-wasip2
```
