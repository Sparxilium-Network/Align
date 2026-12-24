# Align developer guide

> Last modified: 2026-12-24 | Base commit: `f4ad0d6`

[繁體中文](zh-tw/PROJECT-DEV.md)

Entry point for developers. Deployment is in [DEPLOY.md](DEPLOY.md).

## Layout

| Folder | What |
|---|---|
| `agent/` | `align-agent`, Rust. Runs in Docker on each host and is the parent process of every Minecraft server there. |
| `gui/` | `align-gui`, Rust + Slint desktop app. Connects to any number of agents. |
| `deploy/` | `docker-compose.yml`, `setup.sh`, `align-import.sh`, `folder-access.sh` (used by both scripts), `.env.example` |
| `docs/` | Public documentation (English; `docs/zh-tw/` has the Traditional Chinese copies) |

The agent and the GUI are separate crates without a shared workspace. Both started as copies
of ABMPT-MCP and ABMPT-GUI.

## How it works

```
GUI ──SSH (align-rpc / align-upload / align-download)──> agent (Docker, host network)
                                                           ├─ java -jar … (server A)
                                                           └─ java -jar … (server B)
```

- **One agent per host, all servers as children.** The agent knows when a server finished
  booting (`Done (` in its output), stops it with `stop` on stdin and kills it after a timeout,
  and writes console commands to stdin. Restarting the agent stops its servers.
- **One boot at a time.** Other starts wait in a queue. An operation holds its instance's lock,
  but `instance_stop` can cancel a boot, also a waiting one. Paper drops a `stop` it reads before
  the world is loaded, so the agent sends it again when the boot finishes. `force=true` kills the process at
  once, without saving.
- **SSH only.** Public-key login (Ed25519, ECDSA P-384/P-521). Key exchange is
  `mlkem768x25519-sha256` only. Shell, exec, pty and forwarding are refused. Tools are MCP
  JSON-RPC (rmcp) over the `align-rpc` subsystem. Jars go up over `align-upload`; staged files
  come down over `align-download`. Up to 8 connections can be logged in. Those that have not
  logged in are limited separately (20 seconds; 4 per address, 32 in all; the oldest gives way).
- **Admin keys are read-only.** `ALIGN_ADMIN_KEYS` points into a root-owned host folder
  mounted read-only. The agent and every plugin run as uid 10001 and cannot add a key. The
  agent's own SSH host key is in `/data/ssh`: a plugin that reads it could impersonate the
  agent to a GUI on the same network path, but could not log in.
- **Hands off the server settings.** Creating an instance writes `eula.txt`, the MOTD and the
  optional port, nothing later. No port allocation, no managed `server.properties` keys,
  no RCON. `properties_set` validates values but owns no key. The port shown in the GUI is read
  from the server's own config, and the player count comes from a Server List Ping to it.
- **Changing an instance.** `instance_jars` lists the stored core jars and the jars in the instance
  folder; `instance_update` switches to any of them and sets memory, Java, JVM options and
  autostart. All but autostart need a stopped server. The agent does not check whether a jar suits
  the world, plugins or config; the GUI warns (`worker/settings.rs`). JVM options go after Align's
  own; `-Xmx` and options that start something else than the core jar are refused.
- **Plugins come through the GUI.** The GUI, not the agent, talks to Modrinth and Hangar
  (HTTPS only). It downloads a jar to a temporary folder, checks size, every published checksum
  and the archive, and uploads it like a jar picked by hand. All files are fetched and uploaded
  before the first one is deployed. Where a jar came from is kept on the GUI's computer in
  `plugin-sources.json` next to the settings, by the file's SHA-512. Identifying a plugin sends
  only that checksum to Modrinth.
- **Test versions.** Updates are normal releases only, unless the user allows beta and alpha versions
  for a project in the plugin's details. The choice applies to that project on every instance and
  is kept in `plugin-tests.json` next to the settings. A check names the plugins that have only
  test versions. Dependencies always take a normal release when there is one.
- **Other Minecraft versions.** Only files made for the server's version are offered, unless the
  user ticks *Other versions* in the search. Such a file is marked in the search, the cart and the
  review, and needs a confirmation. An optional dependency without a fitting file can still be
  ticked, with the same warning; a required one is never taken this way. Files for another platform
  are never offered.
- **The plugin cart.** Versions picked for an instance are planned and installed in one go. Each
  instance has its own cart, kept in memory until the GUI closes. The cart is a dialog of its own:
  it shows each plugin's description and page, what it needs, and its optional dependencies, which
  are installed only when ticked. Picked plugins share
  dependencies, and a picked version wins over the newest one. A plugin that cannot be planned is
  left out and named in the review; a required dependency without a version for this server is
  listed there and needs a confirmation; what was installed leaves the cart, the rest stays. Adding a
  plugin whose name is already there from the other site asks first: replace it, or add both
  anyway. If two jars then turn out to hold the same plugin, the install stops before any change.
- **Uploading jars by hand.** Several jars can be picked at once. All are uploaded and compared
  with the installed plugins (by the name inside the jar) before anything changes; one that is not
  a plugin, or two jars of the same plugin, stops the upload. If any would replace an installed
  jar, the GUI lists the files to delete and their replacements and waits for an answer. The agent
  keeps every replaced jar as a backup.
- **Plugin snapshots.** A snapshot is one ZIP in `backups/<instance>/snapshots/` with the jars and
  text config files of all or chosen plugins. Databases and other binary files are not included.
  Restoring needs a stopped server, unpacks and checks everything first, and snapshots the
  current state before it changes anything. It replaces the jars and config files in the snapshot;
  other plugins and files stay as they are.
- **Import by rename.** `align-import.sh` runs on the host as root, checks the server is not
  running, finds the server jar, and renames the folder into `/srv/align/instances/<name>` with `rename(2)` (so it
  fails with EXDEV instead of copying across filesystems). The container cannot see the folder
  before the move, so the script sends each jar to `align-agent server-jar` on standard input;
  with several server jars it asks which one to use. Then it runs
  `align-agent adopt <name>` in the container, which writes `meta/<name>.json`. The running
  agent picks up new meta files whenever it lists instances.

## Agent modules (`agent/src`)

| Module | Role |
|---|---|
| `main.rs` | `serve`, `adopt`, `server-jar`, `fingerprint` subcommands; shutdown stops every server |
| `config.rs` | `ALIGN_*` settings and the data folder layout |
| `instance/mod.rs` | Instance registry, create/adopt/update/delete, start/stop, console |
| `instance/process.rs` | Child process, output capture, ready and exit detection |
| `instance/{files,properties,plugins,world,download,stats}.rs` | File tools, typed server.properties, plugin deploy/rollback and enable/disable (`.jar.disabled`), world reset, staged downloads, /proc usage |
| `instance/pending.rs` | What changed since a running instance started and waits for a restart |
| `instance/snapshots.rs` | Plugin snapshots: jars and text config files in one ZIP each; restoring them |
| `remote/{ssh,mcp}.rs` | SSH server, admin keys, the three subsystems; tool definitions (`AlignRpc`) and the audit wrapper |
| `remote/{upload,audit}.rs` | Upload and download staging; audit log |
| `jars/{fill,java,store}.rs` | PaperMC downloads; Adoptium Java downloads (SHA-256 and GPG checked); core jar store |
| `jars/jarinfo.rs` | What a plugin or core jar says about itself |
| `text/{props,logs}.rs` | `server.properties` editing; log parsing |
| `text/{redact,mask}.rs` | Output scrubbing hook; masking of secrets in config files, from ABMPT, switched off in Align (every caller is an admin) |
| `fsguard.rs`, `slp.rs`, `util.rs` | Keeps file paths inside the instance folder; Server List Ping (player count); helpers, among them the HTTPS client for downloads |

## GUI modules (`gui`)

| File | Role |
|---|---|
| `src/main.rs`, `src/config.rs` | Startup; settings file |
| `src/msg.rs`, `src/state.rs` | Commands and events between window and worker; the worker's state, one part per tab |
| `src/worker/` | The worker loop and polling (`mod.rs`; every source is read in the background, so none waits for another); commands and their results, one file per tab or dialog |
| `src/market/` | Modrinth and Hangar clients, install plans with dependencies, checked downloads, pictures, export. Blocking; taken over from Smart Plugin Assistant |
| `src/ui/{callbacks,push,cart}.rs` | What the buttons and fields of each tab do; copies the state into the window; the rows of the cart |
| `src/ui/{view,settings_ui,window}.rs` | Agent data to window rows; the settings page; moving, resizing and closing the frameless window |
| `src/text/i18n.rs` | Texts from `locales/*.json` (same keys in both) |
| `src/text/{highlight,ansi}.rs` | Colors of the config editor and of the console |
| `src/pending.rs` | Marks changes the running server has not taken over yet, in the list, tabs and rows |
| `src/ssh.rs` | SSH client: host key pinning, keys, the three subsystems |
| `src/capture.rs` | Screenshots of a running window (`capture` feature only) |
| `ui/app.slint` | The main window: every property and callback Rust uses, and how the parts below are connected |
| `ui/theme.slint`, `ui/types.slint` | Colors, radii and sizes of both skins, dark and light, and other globals; rows the window gets from Rust |
| `ui/{instance_list,instance_header,settings}.slint` | The list on the left; name, state and buttons of the selected instance; the settings page |
| `ui/tabs/` | One file per tab of the selected instance |
| `ui/dialogs/` | One file per dialog; `market.slint` has finding plugins, the install review and the export; `cart.slint` the cart; `instance_settings.slint` jar, memory, Java and JVM options |
| `ui/controls/` | Buttons, fields, dropdowns, tabs (`widgets.slint`), line icons, title bar, scroll bar, log, config editor, resize grips |
| `assets/` | Icon and font, see [gui/assets/README.md](../gui/assets/README.md) |

**Skins.** `Theme.skin` is 0 (minimal lines) or 1 (soft and rounded); each has a dark and a
light set. Take controls and `Palette` from `controls/widgets.slint`, not from `std-widgets.slint`, and
colors from `Theme`, never as literals. `ListView` and `ScrollView` still come from the
standard widgets. Check a new screen in all four combinations.

## Version

`agent/src/version.txt` holds the version of the agent and the GUI, four numbers such as
`0.1.0.0`. Every commit that changes code raises the last number by one; commits that only
change documents do not. The versions in the `Cargo.toml` files are not used for this, because
Cargo allows three numbers only. The GUI shows its own version on the About page and the
agent's when it connects; they differ when the agent has not been rebuilt since.

## Dependencies

- **`russh`** is built without its default features. Turn on only what `preferred()` offers and
  the key types Align accepts; the agent and the GUI must offer the same algorithms.
- **HTTPS in the agent** goes through `util::http_client()`, which trusts Mozilla's root
  certificates built into the program, not those of the container.
- Run `cargo audit` in both crates before and after an update. After a major update of `russh`,
  also connect an old GUI to the new agent and a new GUI to an old agent.

## Build and test

Cargo writes build output where `.cargo/config.toml` says (not tracked by git; a local
setting). Without it, output goes to each crate's `target/`.

```sh
cd agent && cargo test && cargo clippy --all-targets
cd gui   && cargo test && cargo clippy --all-targets
```

The agent's SSH tests start a real SSH server on 127.0.0.1 and talk to it as the GUI does.
To review the look, build with `--features capture` and set `ALIGN_GUI_CAPTURE=<folder>`; the
GUI saves screenshots there and quits. `ALIGN_GUI_CAPTURE_INPUT` runs a list of clicks, typed
text and shots (see `input_steps` in `capture.rs`), `ALIGN_GUI_CAPTURE_MS` is the time between
steps, and `ALIGN_GUI_CONFIG` picks another settings file.

The Docker image is built by `deploy/setup.sh` (`docker compose --env-file /etc/align/align.env up -d --build`).
