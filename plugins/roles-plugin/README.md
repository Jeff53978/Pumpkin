# pumpkin-roles

Rollen met eigen permissies, chat-prefix, nametag-prefix boven het hoofd en een eigen tablist. Alleen operators (op-level 2 of de console) kunnen rollen maken, bewerken en toewijzen.

Elke speler heeft één rol: de standaardrol, tenzij een operator een andere geeft. Standaard zijn er vier rollen: `speler` (standaard), `vip`, `mod` en `admin`. Elke rol erft van de vorige.

## Commands

Alles onder `/role` (of `/roles`), alleen voor operators. Een tekstwaarde `-` maakt hem leeg.

| Command | Wat het doet |
| :-- | :-- |
| `/role list` | Alle rollen met gewicht, aantal spelers en voorbeeld. |
| `/role info <rol>` | Alle instellingen van een rol. |
| `/role create <rol>` / `/role delete <rol>` | Rol maken of verwijderen (spelers krijgen dan de standaardrol). |
| `/role prefix <rol> <tekst>` | Prefix in de chat, bijv. `&8[&5&lAdmin&8]`. |
| `/role nametag <rol> <tekst>` | Prefix boven het hoofd in-game. |
| `/role tabprefix <rol> <tekst>` | Prefix in de tablist (`-` = zelfde als chat). |
| `/role chatfont <rol> <font>` | Font van de chat-prefix, bijv. `flamex:chat` (`-` = standaardfont). |
| `/role namecolor <rol> <&code>` | Kleur van de naam (chat, tab en boven het hoofd). |
| `/role chatcolor <rol> <&code>` | Kleur van het chatbericht. |
| `/role weight <rol> <getal>` | Hogere gewichten staan hoger in de tablist. |
| `/role inherit <rol> <andere rol>` | Ook de permissies van een andere rol krijgen (`-` = niets meer erven). |
| `/role permadd <rol> <node>` / `/role permremove <rol> <node>` | Permissie geven. Met een `-` ervoor wordt hij juist geweigerd, bijv. `-minecraft:command.gamemode`. |
| `/role default <rol>` | Standaardrol voor nieuwe spelers. |
| `/role set <speler> <rol>` / `/role reset <speler>` | Rol toewijzen of terug naar de standaardrol. |
| `/role reload` | Config en rollen opnieuw inlezen. |

Een spatie achter een prefix wordt automatisch toegevoegd.

## Resourcepack-prefixen (badges)

Packs zoals *Flamex SMP Panels* tekenen badges als tekens in een private-use-bereik (OWNER = `U+E004`, ADMIN = `U+E005`). Zo'n pack heeft vaak twee fonts:

- `minecraft:default` voor nametags en de tablist;
- een eigen chat-font (`flamex:chat`) dat net anders uitlijnt.

De plugin ondersteunt beide:

- **Glyphs typen**: in elke prefix kun je `:owner:` of `:admin:` gebruiken (gedefinieerd onder `glyphs` in `config.json`), of direct ``.
- **Chat-font**: `/role chatfont <rol> flamex:chat` zet het font van alleen de chat-prefix. Nametag en tablist blijven op het standaardfont, zoals het pack verwacht.
- Zet `&f` voor een badge: Minecraft kleurt bitmap-tekens met de tekstkleur, en wit laat de afbeelding ongewijzigd.

De rollen `owner` en `admin` gebruiken standaard de badges:

```
/role prefix owner &f:owner:
/role nametag owner &f:owner:
/role chatfont owner flamex:chat
```

Spelers zonder het resourcepack zien een leeg vakje; stuur het pack dus mee als server-resourcepack.

## Config

In `plugins/data/pumpkin-roles/`:

- `config.json` (zie `config.example.json`):
  - `chat_format`: `{prefix} {name_color} {name} {chat_color} {message} {role}`
  - `tab_name_format`: `{tab_prefix} {name_color} {name} {role}`
  - `tab_header` / `tab_footer`: `{player} {role} {online} {max} {ping} {tps} {mspt}`, met `\n` voor een nieuwe regel.
  - `chat_color_permission`: wie deze permissie heeft, mag `&`-kleuren in chat gebruiken (standaard alleen ops).
- `roles.json`: de rollen en wie welke rol heeft (zie `roles.example.json`).

## Installeren

Zet `pumpkin-roles.wasm` in `plugins/` en keur de bestandsrechten goed in `pumpkin.toml`:

```toml
[plugins.overrides.pumpkin-roles]
allowed_permissions = ["fs.read.data", "fs.write.data"]
```

## Bouwen

```bash
cargo build --release --target wasm32-wasip2
```
