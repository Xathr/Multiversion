# multiversion: a Pumpkin plugin that lets other Minecraft versions join


> **Note:** Due to other commitments, I am no longer able to maintain this plugin. I will keep the github open and available for those who would like to fork this plugin. If anyone does fork this plugin, they are therefor granted permission to create their own market listing with updates. Thank you all for your support with this.





<img src="market/logo.png" width="96" align="right" alt="Multiversion logo">

`Multiversion.wasm` is a Pumpkin plugin. Once installed, players on other Minecraft Java versions
can join your 26.4 server: the plugin speaks their protocol version and translates every packet to
and from Pumpkin's. It needs no Java, no separate proxy process and no extra port to open. Everything
runs inside the server, as a WebAssembly plugin, configured by one `config.toml`.

> **Note:** this plugin is an independent project. It has nothing to do with [Pumpkin-MC/pumpkin-java-multiversion](https://github.com/Pumpkin-MC/pumpkin-java-multiversion) and shares no code with it.

![Supported versions](market/screenshot-versions.png)

| Client version | Status |
|---|---|
| 26.4 (protocol 778) | native, passed through untouched |
| 26.3 (protocol 777) | translated |
| 26.2 (protocol 776) | translated |
| 26.1 (protocol 775) | translated |
| 1.21.11 (protocol 774) | translated |
| 1.21.9 / 1.21.10 (protocol 773) | translated |
| 1.21.7 / 1.21.8 (protocol 772) | translated |
| 1.21.6 (protocol 771) | translated |
| 1.21.5 (protocol 770) | translated |
| 1.21.4 (protocol 769) | translated |
| 1.21.2 / 1.21.3 (protocol 768) | translated |
| 1.21 / 1.21.1 (protocol 767) | translated |
| 1.20.5 / 1.20.6 (protocol 766) | translated |
| 1.20.3 / 1.20.4 (protocol 765) | translated |
| 1.20.2 (protocol 764) | translated |
| 1.20 / 1.20.1 (protocol 763) | translated (the plugin goes through configuration for them) |
| 1.19.4 (protocol 762) | translated |
| 1.19.3 (protocol 761) | translated |
| 1.19.1 / 1.19.2 (protocol 760) | translated (chat is unsigned, see below) |
| 1.19 (protocol 759) | translated (chat is unsigned, see below) |
| 1.18.2 (protocol 758) | translated (chat is unsigned, see below) |
| 1.18 / 1.18.1 (protocol 757) | translated (chat is unsigned, see below) |
| 1.17.1 (protocol 756) | translated (chat is unsigned, see below) |
| 1.17 (protocol 755) | translated (chat is unsigned, see below) |
| 1.16.4 / 1.16.5 (protocol 754) | translated (chat is unsigned; the world from Y 0 to 255, see below) |
| 1.16.3 (protocol 753) | translated, as 1.16.4 |
| 1.16.2 (protocol 751) | translated, as 1.16.4 |
| 1.16.1 (protocol 736) | translated, as 1.16.4, with its own biomes (see below) |
| 1.16 (protocol 735) | translated, as 1.16.1 |

1.19 to 1.19.2 sign chat in a way newer versions cannot check, and 1.18 and older do not sign chat at all,
so those players' messages reach the server unsigned and other players' chat reaches them as plain
server messages (no reporting, no "hide this player's messages"). They cannot chat on a server
that enforces secure chat.

1.16 cannot show a world taller than 256 blocks. Players on 1.16 to 1.16.5 are sent the world from
Y 0 to Y 255 and nothing below or above it, so caves under Y 0 are empty space to them. 1.16 and
1.16.1 also know only their own biomes and three kinds of world: a newer biome is shown as the one
most like it, and a custom kind of world as the overworld, Nether or End it looks like.

Content an older client doesn't have shows as its nearest equivalent: new mobs as similar old mobs,
new items and blocks as similar old ones. Translation has been checked with unit tests on hand-built
packets; report anything that disconnects a real client.

## How it works

Pumpkin only implements one protocol version. Its plugin API gives plugins a WASI sandbox with
real TCP sockets, so the plugin runs a
small proxy inside the server process. (Pumpkin 0.3.0 has packet hooks for plugins, the way
ViaVersion works on Paper, but they cannot yet carry the encrypted login of older clients, which
online-mode servers need. When they can, the plugin can use them and Pumpkin can stay on its own
port.)

```
player (26.2) ──► plugin listener :25565 ──► translator chain ──► Pumpkin 127.0.0.1:25566 (26.4)
                   │ handshake / status / login in the client's version
                   │ Mojang session check (online mode)
                   └ real UUID, skin and IP handed to Pumpkin via Velocity forwarding (HMAC-signed)
```

1. **Listener.** On load the plugin binds the public port (`[listen].address`) and Pumpkin itself
   is moved to a localhost-only port. Pumpkin tells the plugin which port it is on, so on a first start the plugin
   takes the port your players already use, whatever it is, and after setup it follows Pumpkin if
   you give it another local port. Pumpkin runs a plugin's calls one at a time, so the proxy runs in short
   slices, one per server tick, from a scheduled task.
2. **Login.** The plugin does the whole login with the client in the client's own version:
   encryption request, session check with Mojang (through WASI HTTP), compression. It then logs
   into Pumpkin as a 26.4 client and answers Pumpkin's `velocity:player_info` request with the
   verified profile, signed with the shared secret. Pumpkin's built-in Velocity forwarding verifies
   it, so players keep their real UUID, skin and IP and nobody can forge an identity.
3. **Translation.** Configuration and play packets go through a chain of per-version translators
   (26.4→26.3→26.2→26.1→…→1.21→1.20.5→1.20.3→1.20.2→1.20→1.19.4→1.19.3→1.19.1→1.19→1.18.2→1.18→1.17.1→1.17→1.16.4→1.16.3→1.16.2→1.16.1→1.16), each converting one version step. Registry id tables (blocks, items,
   entities, sounds, particles, data components, argument types) are generated from per-version
   registry mapping data; structural changes follow the vanilla protocol differences between steps.

## Install

Requirements: a Pumpkin 26.4 server (Pumpkin 0.3.0, commit `cf5fb33`). Nothing else: no Java, no proxy, no extra process.

1. Copy `Multiversion.wasm` into your server's `plugins/` folder. The [Pumpkin Market](https://market.pumpkinmc.org/plugin/s7e5Nz2f) signs its copy, so Pumpkin loads it as verified; an unsigned build is on the [latest GitHub release](https://github.com/Xathr/Multiversion/releases/latest), or build it with `build.sh`.
2. Start the server and answer `y` when Pumpkin asks to approve the plugin's permissions. The
   plugin prints the lines to change in `pumpkin.toml`, for example:

   ```
   [Multiversion] SETUP NEEDED (one time): stop the server, open pumpkin.toml and change these 4 lines:
   [Multiversion]     [networking.java]             address = "127.0.0.1:25566"
   [Multiversion]     [networking.proxy]            enabled = true
   [Multiversion]     [networking.proxy.velocity]   enabled = true
   [Multiversion]     [networking.proxy.velocity]   secret = "..."
   ```

   The same list, with your own secret filled in, is saved as
   `plugins/data/multiversion/pumpkin-settings.txt`.
3. Stop the server, open `pumpkin.toml` (in the server folder) in a text editor and change those
   lines. Each one is already in the file, under the heading shown in `[brackets]`. Save it.
4. Start the server. The plugin checks Pumpkin's settings and prints
   `setup check passed`, or lists only the lines that are still wrong.

That is the whole setup, and it is the same on Linux and Windows. Players keep connecting to
the port they always used: the plugin reads it from Pumpkin and takes it over. Keep the local port
Pumpkin moves to (25566 in the example) closed in the firewall. `pumpkin-settings.txt` names both
ports for your server.

Why the edit is yours to make: Pumpkin lets a plugin write only inside its own data folder, so the
plugin cannot change `pumpkin.toml` itself. The first line moves Pumpkin to a local port so the
plugin can take over the port players use; the other three make Pumpkin accept the signed player identity the
plugin forwards.

Two optional settings are listed in `pumpkin-settings.txt`: turning off Pumpkin's compression on
its local link to the plugin (saves CPU), and pre-approving the plugin's permissions so Pumpkin
stops asking.

`online_mode` in `pumpkin.toml` can stay `true`: with forwarding enabled, Pumpkin trusts the
plugin's signed profile instead of asking Mojang itself.

### Permissions

The plugin asks Pumpkin for `network.tcp` (listen + connect to Pumpkin), `http.outbound` (Mojang
session server, and the update check), `fs.read.data` and `fs.write.data` (its config and downloaded updates). Pumpkin asks on the console when the plugin first loads;
`pumpkin-settings.txt` shows the two lines that pre-approve them.

## Updates

When the server starts, the plugin asks the [Pumpkin Market](https://market.pumpkinmc.org/plugin/s7e5Nz2f)
for its latest version. If a newer one is out it says so in the console, and tells operators in
game a few seconds after they join.

| Command | Does |
|---|---|
| `/multiversion update` | Shows what the last check found |
| `/multiversion update check` | Asks the Market again |
| `/multiversion update download` | Saves the Market's signed `Multiversion.wasm` to `plugins/data/multiversion/update/Multiversion.wasm` |

The commands need operator level 3 or the `multiversion:update` permission. `check` and `download`
run between packets, so players never wait on the Market; the result is logged to the console.

Before saving a download, the plugin checks the Market's signature on it, the way Pumpkin does when
it loads a plugin, and that the file is the announced Multiversion version. A file that fails is not
saved. Pumpkin does not let a plugin write to `plugins/`, so the last step is yours: stop the server
and copy the file over `plugins/Multiversion.wasm`. With `[updates] download = true` the download
happens by itself at startup.

Set `[updates] check = false` to turn the check off. The requests are plain GETs of public Market
data, with the running plugin version; nothing about your server or players is sent.

## Security

The plugin is the server's front door, so it limits what a connection can cost before and after login:

- frames over 64 KiB are refused before login, and frames over 8 MiB after;
- a connection that has not finished logging in within `login_timeout_secs` is dropped;
- one address may have `max_logins_per_ip` connections still logging in, and open
  `max_connections_per_ip_per_10s` new connections per 10 seconds (server-list pings count);
- a connection that stops reading while more than 48 MiB waits to be sent to it is dropped;
- NBT data is limited in depth and in number of tags, and lists cannot claim more elements than the
  packet holds;
- a failed encryption handshake gets one answer whatever went wrong;
- names and versions reported by Bedrock clients are stripped of control characters before they are
  logged;
- the session check with Mojang times out instead of waiting for ever.

`cargo test` includes a test that throws hundreds of thousands of malformed packets at every
version's translators and fails on any panic, hang or oversized reply.

## Who is on which version

`/multiversion status` (operators and the console) lists the players online by game version:

```
[Multiversion] players online: 4, versions in use: 3
[Multiversion] 1.21.11 (1) Alex
[Multiversion] 1.21.4 (1) Steve
[Multiversion] 1.18.2 (2) Ann, Bo
```

## Proxies

Multiversion is for a Pumpkin server players connect to directly. It does not work behind a
proxy (Velocity, Vine, BungeeCord): it logs players in itself and does not take a player's
identity from a proxy.

## Bedrock players in the console

Bedrock players connect to Pumpkin directly on its Bedrock port, not through this plugin, but the
plugin still logs them like Java players, with their Bedrock version and device:

```
[Multiversion] Steve [203.0.113.7:51234] (Bedrock 1.26.60, Android) uuid 0000... joined (native Bedrock connection)
```

## Configuration (`plugins/data/multiversion/config.toml`)

Console messages are coloured (player names, versions, joins in green, disconnects in yellow, errors
in red). Set `console_colors = false` at the top of the config for plain text. The web panel's
console always shows plain text.


```toml
console_colors = true              # false = plain console text
language = "auto"                  # a locale with a file in lang/ ("de_de"), or "auto": see Languages below

[listen]
address = "0.0.0.0:25565"          # public port players use: the port Pumpkin was on

[backend]
address = "127.0.0.1:25566"        # Pumpkin's networking.java.address
forwarding_secret = "..."          # = networking.proxy.velocity.secret
pumpkin_compression = false        # true keeps Pumpkin compressing its local link to the plugin
                                   # (costs CPU; players' connections are compressed either way)

[auth]
online_mode = true                 # verify players with Mojang
session_server = "https://sessionserver.mojang.com"
prevent_proxy_connections = false  # pass the client IP to Mojang

[status]
version_name = ""                  # server-list text; empty = the allowed range, e.g. "1.16-26.4"

[versions]
allow = ["*"]                      # default: every version the plugin can translate
deny = []                          # refused even if allowed above
# Entries: a version "1.21.4", a family "1.21.*", or a range "1.21.5-26.4" (either end optional).
# Patch releases that share a protocol count as one: 1.19.2 = 1.19.1, 1.20.1 = 1.20, 1.20.4 = 1.20.3, 1.20.6 = 1.20.5,
# 1.21.1 = 1.21, 1.21.3 = 1.21.2, 1.21.8 = 1.21.7, 1.21.10 = 1.21.9. Example: allow = ["1.21.*", "26.4"], deny = ["1.21"].

[limits]
compression_threshold = 256        # packets to players above this size are compressed; -1 = off
max_connections = 200
login_timeout_secs = 30
max_logins_per_ip = 5              # connections one address may have still logging in; 0 = no limit
max_connections_per_ip_per_10s = 40  # new connections one address may open per 10 s; 0 = no limit

[updates]
check = true                       # ask the Pumpkin Market for the latest version at startup
notify_ops = true                  # tell operators in game when a newer version is out
download = false                   # download a newer, Market-signed Multiversion.wasm at startup

[logging]                          # what goes in the console
joins = true
leaves = true
bedrock = true                     # Bedrock players' join/leave lines
errors = true
debug = false                      # every connection step; turn on when someone can't join
```

When the plugin starts it adds any setting your file does not list, at its default, and leaves
what is already there (comments included) as it is. Restart after editing.

Clients on versions without a translator see the server as incompatible in the server list and get
the kick message if they try anyway.

## What's translated for 26.2 clients

Done, following the vanilla 26.3→26.2 protocol changes:

- packet id remapping for play, configuration and serverbound packets (26.3 added
  `add_transient_block`, `post_effects`, `swing_animation`, `punch`, `spectator_action`);
- chunks (block state ids in indirect and direct palettes, 16→15 bit repacking), block updates,
  multi-block updates, block events, level events, light data (bit sets), block entities (pot
  sherds);
- registry data (removed registries dropped, trim materials, environment attributes, enchantment
  effects), tags (block/item/entity ids, renamed tag), commands (argument type ids and new parsers);
- items and every data component (ids inside remapped; 13 new components dropped or converted;
  swing animation split/merge; pot decorations; trims; instruments), in inventories, equipment,
  merchant offers, recipes and the recipe book, advancements, creative slots and hashed clicks;
- entities: types (cushion → falling block), spawn data, entity metadata (items, block states,
  particles, removed dye-colour type), movement packets (multi-step deltas → single delta),
  position sync, login/respawn game modes, arm swings/animations;
- particles (new leaf particles, speed/randomization change), sounds, explosions, maps,
  sign editor, chat filter masks, brewing stand data, player actions and teleport acks.

Known gaps: text components inside NBT (hover "show item") are not rewritten; 26.3-only blocks
and items show as their nearest 26.2 equivalent (poplar as birch, wool stairs as other stairs);
cushions appear as carpet blocks; new enchantment effect definitions are not shown.

## Languages

Every message, for players and for the console, is in a language file, one per language, in
`plugins/data/multiversion/lang/`. The plugin writes the ones it comes with there on first
start: English, German, Spanish, French, Italian, Japanese, Korean, Dutch, Polish, Portuguese
(Brazil), Russian, Turkish and Chinese (simplified).

- **To add a language**, copy `en_us.json` to a file named after the Minecraft locale, such as
  `sv_se.json`, translate the texts and restart. Nothing else needs changing.
- **To reword a message**, edit it in the file. A file only has to hold the texts it changes:
  anything it leaves out comes from the built-in text, then from English.
- A broken file is reported in the console and skipped; the others still load.
- `README.txt` in the same folder lists the colour codes and, for every message, the
  placeholders it can use. It is written again on every start, so it always matches the plugin.

### Colours

Put a code in front of the text it should colour. It works in the console, in chat and on the
kick screen:

| Code | Meaning |
|---|---|
| `&0` to `&f` | the game's sixteen colours (`&c` red, `&a` green, `&e` yellow, `&7` grey, ...) |
| `&#rrggbb` | any colour, for example `&#ff8800` |
| `&l` `&o` `&n` `&m` `&k` | bold, italic, underlined, struck through, scrambled |
| `&r` | back to normal |
| `&&` | a plain `&` |

A colour ends the bold, italic and so on before it, as in the game: write `&c&l` for bold red.
`§` works in place of `&`. With `console_colors = false` the codes are left out of the console.
Players on versions before 1.16 see white where a `&#rrggbb` colour is used.

```json
"kick.server_starting": "&6The server is starting up. &7Please try again in a moment."
```

### More than one line

Give a text as a list of lines, each in quotes:

```json
"kick.unsupported_version": [
  "&c&lWrong version!",
  "&7This server supports &a{versions}&7.",
  "&7You are on &e{client}&7."
]
```

or write `\n` where a new line starts: `"&cFirst line\n&7Second line"`. Every line starts in the
plain colour again, so give each line its own colour code. It works on the kick screen, in chat
and in the console, where each line gets the `[Multiversion]` tag.

### Placeholders

A `{placeholder}` is replaced when the message is shown. Each message has its own (listed in
`README.txt`), and these work in every message:

| Placeholder | Stands for |
|---|---|
| `{versions}` | the game versions that may join, like `1.16-26.4` |
| `{server_version}` | the game version of the server itself |
| `{plugin_version}` | the version of this plugin |

These messages also have their own (each is filled in only in its own message):

<details><summary>Every message with placeholders of its own</summary>

| Message | Its own placeholders |
|---|---|
| `command.status_summary` | `{players}` `{versions}` |
| `console.accepting` | `{address}` |
| `console.backend_connect_failed` | `{error}` |
| `console.backend_framing_error` | `{error}` |
| `console.backend_not_local` | `{address}` |
| `console.backend_packet_error` | `{player}` `{error}` |
| `console.backend_refused` | `{player}` `{reason}` |
| `console.join_native` | `{auth}` |
| `console.join_translated` | `{server}` `{auth}` |
| `console.language_file_problem` | `{problem}` |
| `console.language_missing` | `{language}` `{file}` |
| `console.languages_detail` | `{count}` `{language}` |
| `console.listener` | `{reason}` |
| `console.moved_messages` | `{count}` `{file}` |
| `console.session_check_failed` | `{player}` `{error}` |
| `console.setup_needed_many` | `{count}` |
| `console.setup_passed_detail` | `{address}` |
| `console.setup_unclear` | `{reason}` |
| `kick.protocol_error` | `{error}` |
| `kick.unsupported_version` | `{versions}` `{client}` |
| `update.click_to_run` | `{command}` |
| `update.console.available` | `{latest}` |
| `update.console.available_detail` | `{current}` |
| `update.console.current` | `{current}` |
| `update.console.current_detail` | `{latest}` |
| `update.console.download_failed` | `{error}` |
| `update.console.downloaded_next` | `{path}` |
| `update.console.failed` | `{error}` |
| `update.out` | `{latest}` |
| `update.runs` | `{current}` |
| `version.protocol` | `{number}` |

</details>
- **After a plugin update** the files the plugin wrote are brought up to date: new texts are
  added, and a text you never changed takes the plugin's new wording. A text you reworded is
  kept as you wrote it.

Which language a player gets:

| Message | Language |
|---|---|
| The update notice operators see in game, and replies to `/multiversion update` | The player's own game language (`es_mx` reads `es_es.json` if there is no `es_mx.json`), English if there is no file for it |
| Kick messages while joining | `language` in `config.toml`, because a client has not said what language it uses yet |
| The console (startup lines, joins, leaves, errors, setup help) | `language` in `config.toml`; English with `auto` |

With `language = "auto"` (the default) kick messages are in English, except the two the game has
its own words for (an invalid session, and Mojang's login servers being down): those are sent as
the game's own message, so every player reads them in their own language.

`config.toml` holds no messages. If yours is from an older version and has a `[messages]` section
or `kick_unsupported_message`, the plugin removes them on the next start and writes any text you
had reworded into the language file, so nothing you changed is lost. Only the `debug` lines stay
in English. The translations that come with the plugin have not
been checked by native speakers; corrections are welcome.

## Performance monitoring

With [perfmon](https://github.com/Xathr/Perfmon) installed, `/perf plugins` shows this plugin's memory, how busy its proxy is and its open connections. Multiversion reports those numbers itself; nothing needs setting up. Its work runs beside the server tick, so perfmon shows it as CPU used, not as tick time.

## Build from source

```bash
./build.sh          # needs Rust; adds the wasm32-wasip3 target itself (.\build.ps1 on Windows)
cargo test --release   # native unit tests
```

### Layout

```
src/lib.rs            plugin entry (metadata, on_load, scheduled proxy task)
src/config.rs         config.toml
src/i18n.rs           language files: the built-in ones (lang/*.json) and the ones in the data folder
src/net/reactor.rs    TCP sockets over WASI 0.3, run in slices, as a queue of events
src/proto/            varint/strings, NBT, framing (zlib, AES-CFB8), version table
src/crypto.rs         RSA key pair, server hash, HMAC
src/auth.rs           Mojang hasJoined over WASI HTTP
src/update.rs         Pumpkin Market update check: versions, signature check (pure, unit-tested)
src/updater.rs        the update check and download as steps the reactor drives
src/http.rs           non-blocking HTTP GET over WASI HTTP
src/ratelimit.rs      new connections per address
src/conn.rs           per-connection state machine (handshake → status/login → play relay)
src/proxy.rs          reactor handler: sockets ↔ connections, timeouts
src/translate/        Translator trait + chain; one module per version step (v26_2/ = 26.3 ↔ 26.2, ...)
tools/gen_mappings.py regenerates the src/translate/data_*.rs id tables
tools/pack_names.py  packs their name lists into one shared pool (run after gen_mappings.py)
tools/shrink_wasm.py makes a built plugin about a tenth smaller with binaryen's wasm-opt (releases use it)
```

### Adding the next version step

1. Get per-version registry mapping files (`mappings/mapping-<version>.json` id lists and
   `mappings/diff/mapping-<new>to<old>.json` fallbacks) and run
   `tools/gen_mappings.py <dir> <new> <old> src/translate/data_<old>.rs`.
   Then run `tools/pack_names.py src/translate`, which stores the new name lists compactly.
2. Create `src/translate/v<old>/` after the pattern of the existing steps, covering every packet,
   registry and data component that changed between the two versions.
3. Register it in `translate::make_step` and add the version to `proto::version::KNOWN`.

## Speed

To see where translation time goes, record the packets a 26.4 client receives and replay them
through every version's translators:

```bash
MULTIVERSION_REPLAY=stream.bin cargo test --release replay -- --ignored --nocapture
```

(the file format is described in `src/translate/replay_bench.rs`). Translating a whole join and
40 seconds of busy play (about 40,000 packets) takes roughly 90 to 300 ms, depending on how many
version steps the client is from 26.4.
In online mode most of the plugin's time goes on the connection encryption, which is why the
plugin has its own AES (`src/proto/aes.rs`).

## Testing

`cargo test` covers codecs, framing, crypto vectors and translator pieces. The full path was
exercised against a debug build of Pumpkin 0.3.0 with scripted clients: the server-list ping, an
offline login, and an online-mode login against a stand-in session server for every version from
1.16 to 26.4 (RSA and AES for 26.3 and older, the key exchange for 26.4). Each reaches the game
and receives play packets without a translation error. A recorded stream of about 40,000 of
Pumpkin's packets also goes through every version's translators without error
(`MULTIVERSION_REPLAY`, see Speed), as do its registry packets (`MULTIVERSION_REGISTRIES`).
Scripted clients read packets without drawing anything, so what a player sees is only confirmed
by real clients; please report anything that looks wrong.

## Sources

- Registry id tables (`src/translate/data_*.rs`) are generated from the per-version mapping
  files of the [ViaVersion Mappings](https://github.com/ViaVersion/Mappings) project.
- The version steps follow the same changes [ViaBackwards](https://github.com/ViaVersion/ViaBackwards)
  makes between each pair of versions, written again in Rust; both projects are GPL-3.0, as this
  one is.
- Packet layouts were checked against [minecraft-data](https://github.com/PrismarineJS/minecraft-data).

## Licence

GPL-3.0. See [LICENSE](LICENSE).
