# Server commands

Type these in the in-game chat. They start with `!`. Nobody else sees what you type: only you get the reply, privately.

## Everyone

| Command | What it does |
|---|---|
| `!help` | Lists every command you're allowed to use on this server. |
| `!help <command>` | Shows how to use one command, for example `!help backup restore`. |
| `!motd` | Shows the server's message of the day. |
| `!players` | Lists who is online on this server. |
| `!vote restart` | Starts a vote to restart the server. If it passes, there is a 30-second countdown in chat, the world is saved, and the server restarts. |
| `!vote day` | Starts a vote to make it daytime. |
| `!vote yes` / `!vote no` | Answers the vote that is running. |
| `!backup list` | Lists the backups of your grids (ships and stations). |
| `!backup restore <id>` | Brings back one of your backed-up grids, near you. Use an `<id>` from `!backup list`. Each backup can be restored once, and you can restore one backup every 10 minutes. |
| `!kits list` | Lists the kits you can claim now. The Heimdall panel shows every kit, with prices and when seasonal kits open. |
| `!kits claim <kit>` | Claims a kit. If it has a price, the credits come from your own account; the items go into your inventory. You need room for them, and you need to be alive in the world. |

Some commands have a short cooldown, for example 3 seconds for `!vote`. If you're too quick, the server tells you how long to wait.

## Good to know

- **Chat reaches every server.** On this cluster, global chat is shared: a message you send on one server also shows on the others, with the server's name in front of yours, like `[alpha] Ada`.
- **Votes need enough people online.** The server owner sets how many votes are needed and how long a vote runs.
- **Server plugins can add commands.** They appear at the bottom of `!help` under "Plugin commands", each with the rank it needs.
- **Muted?** Moderators can mute a player's global chat on every server, for a set time or until they lift it. While you're muted, your messages aren't sent and you get a private notice instead. Commands still work.
- **Bans cover the whole cluster.** A banned player is disconnected when they join any of its servers.
- **Kits are all or nothing.** You're charged only if every item fits and is delivered. If the server goes down right after a claim, before it saves, the claim is undone when it comes back: no credits taken and no items, and you can claim again. Some kits are once only, some come back after a wait, and seasonal kits show as "coming soon" a few days early.
- **Sharing a medbay with another faction** (if the server owner has turned it on). As the block's owner, put `[Heimdall.Respawn] allow=TAG` in the medical room's or survival kit's Custom Data, with faction tags separated by commas (three at most, unless the server owner allows more). Only your own save counts. Sharing stops by itself if the block changes owner, you leave your faction, or someone else edits the Custom Data; save the line again to share again. After each respawn there is a short wait before the same player can use it again.

Questions about a ban or mute? Ask the server staff on this Discord.
