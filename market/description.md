# Multiversion — every player from 1.16 to 26.4 on one Pumpkin server

**Multiversion** lets players on **Minecraft Java 1.16 through 26.4** join your Pumpkin server. Your friends no longer have to update, downgrade or install anything. It runs entirely inside the server as a WebAssembly plugin: **no proxy, no Java, no second process, no extra port.**

> **Note:** this plugin is an independent project. It has nothing to do with [Pumpkin-MC/pumpkin-java-multiversion](https://github.com/Pumpkin-MC/pumpkin-java-multiversion) and shares no code with it.

![Supported versions](https://raw.githubusercontent.com/Xathr/Multiversion/main/market/screenshot-versions.png)

## Supported versions

| Client | Status |
|---|---|
| 26.4 | native |
| 26.3 | translated |
| 26.2, 26.1 | translated |
| 1.21.11, 1.21.9–1.21.10, 1.21.7–1.21.8 | translated |
| 1.21.6, 1.21.5, 1.21.4 | translated |
| 1.21.2–1.21.3, 1.21–1.21.1 | translated |
| 1.20.5–1.20.6, 1.20.3–1.20.4 | translated |
| 1.20.2, 1.20–1.20.1 | translated |
| 1.19.4, 1.19.3 | translated |
| 1.19.1–1.19.2, 1.19 | translated, chat unsigned |
| 1.18.2, 1.18–1.18.1 | translated, chat unsigned |
| 1.17.1, 1.17 | translated, chat unsigned |
| 1.16.4–1.16.5, 1.16.3, 1.16.2 | translated, chat unsigned, the world from Y 0 to 255 |
| 1.16.1, 1.16 | translated, as 1.16.5, with their own biomes |

## Features

- 🔁 **Full protocol translation**: chunks, blocks, items with all their data, entities, inventories, recipes, chat, sounds, particles and commands are converted packet by packet, version step by version step
- 🔐 **Real online mode**: players are verified with Mojang, and their real UUID, skin and IP reach Pumpkin through signed Velocity-style forwarding
- 🎛️ **You choose who joins**: allow every version, a family like `1.21.*`, or a range like `1.21.5-26.4`, and deny specific ones
- 🧾 **Clear console logs**: every join and leave shows the player's version and address, including Bedrock players' version and device
- 🧱 **Sensible stand-ins**: blocks, items and mobs an older client doesn't have appear as their closest match
- 🖥️ **Clear startup banner**: the supported versions, ports and login mode at a glance, and every console line tagged `[Multiversion]`
- 🛡️ **Built-in protection**: oversized packets before login are refused, idle logins time out, one address can only hold a few connections that are still logging in and open a limited number per 10 seconds, malformed data is refused before it can use up memory, items nested absurdly deep are refused, a connection gets one server-list reply, and a connection that is closing cannot be held open
- 📊 **Who is on which version**: `/multiversion status` lists the players online by game version, in the console or in game
- 🔔 **Update check**: tells the console and operators when a newer version is on the Market, and `/multiversion update download` fetches the signed file after checking its signature
- ⚡ **Light on the CPU and memory**: chunks are translated about four times faster than in 0.5.0 and everything about a tenth faster again in 0.6.1, the recipe book is converted once per game version instead of once per player, packets a version step does not change are handed on without being copied, its own fast connection encryption (about 3.6 times quicker than before), server-list pings answered from a one-second cache, compression memory only for connections that need it, and Pumpkin's link to the plugin can skip compression
- 🌍 **13 languages, and yours**: every message, in game and in the console, comes from a language file (English, German, Spanish, French, Italian, Japanese, Korean, Dutch, Polish, Portuguese, Russian, Turkish, Chinese). Add a language by dropping a file in the `lang` folder, with no code or config change. Messages take the game's colour codes (`&c`, `&l`, `&#ff8800`), can run over several lines, and take placeholders such as `{versions}`; a guide in the folder lists them all
- 📈 **Works with perfmon**: with the [perfmon](https://market.pumpkinmc.org/plugin/ID0WVaaw) plugin installed, `/perf plugins` shows this plugin's memory, CPU use and open connections, with nothing to set up
- 🪶 **Self-contained**: one `.wasm` file (about 3.2 MB) and one config file

![Console](https://raw.githubusercontent.com/Xathr/Multiversion/main/market/screenshot-console.png)

![Who is on which version](https://raw.githubusercontent.com/Xathr/Multiversion/main/market/screenshot-status.png)

## Setup

1. Put `Multiversion.wasm` in your server's `plugins/` folder and start the server.
2. The plugin finds the port Pumpkin is on (the one your players use), then the console lists the four lines to change in `pumpkin.toml`, each with the heading it sits under. The same list is saved as `plugins/data/multiversion/pumpkin-settings.txt`.
3. Stop the server, change those lines in `pumpkin.toml`, and start it again. The console prints `setup check passed`, or lists only the lines that are still wrong.

It is the same on Linux and Windows. Players keep connecting to the port they always used; keep the local port Pumpkin moves to closed in your firewall. `pumpkin-settings.txt` names both ports for your server. Plugins can only write their own folder, which is why the `pumpkin.toml` edit is yours to make.

## Why Pumpkin moves to a second, local port

Players still connect to your normal port, whichever it is, and nothing new has to be opened in your firewall. The plugin finds the port Pumpkin was on and listens there, translates, and passes the traffic to Pumpkin on a port only the server itself can reach (25566, or the next free one if that is taken).

It works this way because the Pumpkin release this plugin is built for turns an older client away before any plugin sees its packets, so the plugin has to take the connections itself. Pumpkin is adding a way for plugins to translate packets inside the server, the way ViaVersion does on Paper. It is not part of a released plugin API yet. When it is, Multiversion can use it and the second port can go.

## Configuration

`plugins/data/multiversion/config.toml`:

```toml
language = "auto"             # console and kick messages: "auto" (English) or e.g. "de_de"

[backend]
pumpkin_compression = false   # true keeps Pumpkin compressing its local link (costs CPU)

[versions]
allow = ["*"]   # or e.g. ["1.21.*", "26.4"]
deny = []       # e.g. ["1.21"]

[limits]
max_logins_per_ip = 5         # connections one address may have still logging in; 0 = no limit
max_connections_per_ip_per_10s = 40   # new connections one address may open per 10 s; 0 = no limit

[updates]
check = true                  # ask the Pumpkin Market for the latest version at startup
notify_ops = true             # tell operators in game when a newer version is out
download = false              # download a newer, signed Multiversion.wasm at startup
```

![Version filter](https://raw.githubusercontent.com/Xathr/Multiversion/main/market/screenshot-config.png)

You can also change the public and backend ports, online mode, the server-list version text, compression and connection limits. Every message can be reworded in the files under `plugins/data/multiversion/lang/`.

## Permissions it asks for

| Permission | Why |
|---|---|
| `network.tcp` | Listen on the public port and connect to Pumpkin on localhost |
| `http.outbound` | Verify players with Mojang's session server, and ask the Pumpkin Market for the latest version |
| `fs.read.data` | Read its config |
| `fs.write.data` | Write its default config, the settings snippet and downloaded updates |

## Good to know

- Content newer than a player's version appears as the closest older equivalent. For example, copper golems show as frogs on 1.21.8 and older, and happy ghasts show as ghasts on 1.21.5.
- 1.21.5 and older clients can't show dialog screens or locator-bar waypoints, so those are skipped for them.
- 1.20.5 and 1.20.6 players see 1.21's new music discs as older discs (with their real names), new paintings as an older painting of the same size, and don't see enchantments their version doesn't know. Their items keep everything when they go back to the server.
- 1.20.3 and 1.20.4 players see items the classic way (names, lore, enchantments, potions and the rest as item NBT); what their version can't show, such as new attributes, item rarity or food settings, is kept and restored when the item goes back to the server. Armadillos, bogged and the mace appear as cows, strays and a netherite axe, with their real names.
- 1.20.2 and older players see 1.20.3's new blocks and mobs as similar older ones (breezes as blazes, the new tuff and copper blocks as their nearest match); crafter screens don't open for them.
- 1.20 and 1.20.1 have no configuration step, so the plugin goes through it for them. Server resource packs are offered right after they join.
- 1.19.3 and older have no display entities: those players see a text display as a floating name, an item display as the item itself and a block display as a floating block (blocks drawn in a special way, such as chests and signs, stay unseen). They see sniffers as ravagers and camels as donkeys, each with its real name.
- 1.16 to 1.16.5 cannot show a world taller than 256 blocks: those players see everything from Y 0 to Y 255 and nothing below or above it, so caves under Y 0 are empty space to them. What 1.17 added shows as something older: deepslate as blackstone, copper as brick or iron, axolotls as tropical fish, goats as sheep, glow squid as squid, a spyglass as a stick.
- 1.16 and 1.16.1 only know their own biomes and three kinds of world. A newer biome is shown as the one most like it (a meadow as plains, a cherry grove as a flower forest), and a custom kind of world as the overworld, Nether or End it looks like. Piglin brutes appear as piglins.
- 1.17.x players see the same world as 1.18 players; the one disc they lack ("otherside") shows as another disc.
- 1.18.x players see what 1.19 added as something older: mud as coarse dirt, mangrove wood as other wood, sculk as dark blocks, frogs as rabbits, wardens as iron golems, allays as vexes, each with its real name.
- 1.19, 1.19.1 and 1.19.2 sign chat in a way newer versions cannot check, and 1.18 and older do not sign chat at all. Their messages are sent unsigned, other players' chat reaches them as plain server messages, and they cannot chat on a server that enforces secure chat.
- Built for Pumpkin 0.3.0 (Minecraft 26.4).

## Sources

- Registry id tables are generated from the [ViaVersion Mappings](https://github.com/ViaVersion/Mappings) project.
- The version steps follow the changes [ViaBackwards](https://github.com/ViaVersion/ViaBackwards) and [ViaVersion](https://github.com/ViaVersion/ViaVersion) make between each pair of versions, written again in Rust.
- Packet layouts were checked against [minecraft-data](https://github.com/PrismarineJS/minecraft-data).

Open source under GPL-3.0, as ViaVersion and ViaBackwards are. Please report any disconnect message on GitHub so it can be fixed.
