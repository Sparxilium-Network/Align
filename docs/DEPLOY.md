# Deploying the Align agent

> Last modified: 2026-12-24 | Base commit: `26e5a1e`

[繁體中文](zh-tw/DEPLOY.md)

One agent runs on each host that runs Minecraft servers. It is a Docker container that starts
every server of that host as its own child process, and the Align GUI connects to it over SSH.
The agent never assigns ports and never rewrites server settings: a server listens where its
own `server.properties` or `velocity.toml` says, exactly as when you started it from a shell.
Only when you create a new server does it write a few starting values: `eula.txt`, the MOTD and,
if you enter one, the port.

## Requirements

- Linux with Docker Engine and the Compose plugin. On Ubuntu:
  `sudo apt-get install -y docker.io docker-compose-v2`
- About 2 GB free for the image build, plus the servers' own space.

## Install

```sh
git clone https://github.com/Sparxilium-Network/Align.git align
cd align/deploy
sudo ./setup.sh
```

`setup.sh` asks for:

| Question | Default | Notes |
|---|---|---|
| Data folder | `/srv/align` | Every instance, jar, backup and Java runtime. Put it on the disk that holds your existing servers, so they can be moved in without copying. It must be new, empty, or an existing Align data folder: its owner and mode change, so system folders, home folders and folders with other content are refused. Changing it later moves nothing: Align then starts empty, with a new SSH host key. |
| GUI address | `0.0.0.0:3320` | SSH listen address. The container uses the host network, so prefer the LAN or VPN address of the host. |
| Minecraft EULA | no | Needed only to create new servers. Imported servers keep their own `eula.txt`. |
| Admin keys | – | Tick keys with the arrow keys and Space. Listed: keys already allowed, and the keys in this host's `authorized_keys` files (never ticked for you). You can also paste a public key: the content of the `.pub` file next to the private key the GUI uses. Ed25519, ECDSA P-384 or P-521. |

| Folder access | nobody | Host accounts that may open the server folders without root. See [below](#opening-the-server-folders-on-the-host). |

The lists are drawn by [gum](https://github.com/charmbracelet/gum), installed with apt when the
system's repositories have it. Otherwise, or with `sudo ALIGN_SETUP_PLAIN=1 ./setup.sh`, the same
steps use plain text prompts. To remove a key, run `sudo ./setup.sh settings` and untick it.

It writes `/etc/align/align.env` and `/etc/align/admin_keys` (owned by root, mounted read-only into
the container), gives the data folder to uid 10001, builds the image and starts the container. At
the end it prints the SSH host key fingerprint: compare it with the one the GUI shows on the
first connection.

Options in front of a key, such as `from=` or `command=`, are not supported. setup.sh marks such
keys in the list, leaves the options out and warns: every admin key has full control.

On a host that is already set up, `sudo ./setup.sh` first asks whether to only upgrade (keeps every
setting, rebuilds, restarts), to change settings, or to change the folder access.
`sudo ./setup.sh upgrade`, `settings` and `access` skip the question. Run the upgrade after `git pull`.
Restarting or upgrading the agent stops every server it runs. Only servers with autostart on
start again by themselves; start the others from the GUI.

If a server hangs while starting or stopping, the GUI offers **Force stop**. It ends the process
at once without saving the world.

A normal stop waits `ALIGN_STOP_TIMEOUT_SECS` (90 by default) before it ends the process. A server
that is still booting may get that time twice: to finish booting, then to save. If you set more than
110 seconds, also raise `stop_grace_period` in `docker-compose.yml` above twice the value, or
Docker may end the servers before they have saved.

No setting is kept in the source folder: you can delete it, clone it again and run
`sudo ./setup.sh upgrade`. Settings that an older version kept in `deploy/.env` are moved to
`/etc/align/align.env`; when that file is gone, they are read from the existing container. If you
call Docker Compose yourself, add `--env-file /etc/align/align.env`.

## Moving existing servers in

Stop the server first. The script refuses while any process still uses the folder, also one in
another container. Then:

```sh
sudo ./align-import.sh /home/mc/lobby lobby
```

- The folder is **moved** (renamed) to `<data>/instances/lobby/`. A rename takes the same time
  for 1 MB or 300 GB; nothing is copied.
- A rename only works inside one filesystem. When the folder is on another disk, partition,
  btrfs subvolume or ZFS dataset, the script stops and changes nothing. Either set the data
  folder to that disk (`sudo ./setup.sh`; only when Align has no servers yet), or run it again
  with `--allow-copy`: it shows the size and free space, asks, and copies. The original is deleted only after the copy was
  compared (names, sizes, times), written to disk and registered, and only if the original did
  not change meanwhile. If anything fails before that, the copy is removed and the original stays.
- The server's jar (Paper, Folia or Velocity) is found in the folder before anything is moved. With
  several of them a menu asks which one to use; the one named in the folder's start script comes
  first. Cancelling leaves the folder where it is. `--jar paper.jar` names it without asking, which
  is needed when the script does not run in a terminal. `--memory 4G` sets the heap (default 2G); `--java 21` picks a Java
  version (default: the one the jar's Minecraft version needs, downloaded from Adoptium if
  missing).
- Symbolic links that are absolute or leave the folder (for example a world on another disk) do
  not work inside the container. The script lists them and asks before it moves anything.
- Ownership changes to uid 10001. Nothing inside the folder is edited.

## Opening the server folders on the host

The data folder is closed to every account but root, because config files and backups often hold
passwords. The GUI edits files without this access. To let an account in, for example for SFTP:

```sh
sudo ./setup.sh access
```

Tick the accounts and choose for each *read only* or *read and write*. This restarts nothing. Untick
an account to take the access back.

- It covers `<data>/instances/` and `<data>/backups/`, also servers created or imported later. The
  SSH host key, the audit log and the instance settings stay closed.
- An account that can write can replace a jar, and so run any program as the servers' account. Its
  changes are neither backed up nor in the audit log.
- Files that a server writes for itself only (mode 600) stay unreadable, and files copied in with
  `cp` may be read-only for the server. Run the command again to repair both.
- The disk must support POSIX ACLs. ext4, XFS and btrfs do; ZFS needs `acltype=posixacl`.

## Network

- The servers bind host ports directly. Your firewall rules apply as before.
- Backends behind a proxy usually use `online-mode=false`. Bind them to a private address
  (`server-ip`) or firewall their ports so only the proxy can reach them.
- Expose the GUI port (3320) only to the networks your admins use.
- RCON is not needed: the console goes through the server's standard input. If you enable it
  anyway, firewall its port.

## Velocity

Align does not link a proxy to its backends; you set that up in the config files (the GUI's
config tab can edit all of them):

1. Create or import the proxy, and start it once: it writes `forwarding.secret`.
2. In the proxy's `velocity.toml`: set `player-info-forwarding-mode = "modern"`, and list the
   backends under `[servers]` as `name = "address:port"`. Remove the example entries, also the
   ones under `[forced-hosts]`.
3. On every Paper or Folia backend: set `online-mode=false` in `server.properties`, and in
   `config/paper-global.yml` under `proxies.velocity` set `enabled: true`, `online-mode: true`
   (the same as the proxy's `online-mode`) and `secret` to the content of `forwarding.secret`.
4. Restart the backends and the proxy.

A backend set up this way refuses players who connect to it directly. Still firewall its port.
Treat the secret like a password: whoever has it can join a backend under any name.

## Leaving Align

Every instance is a normal server folder: `<data>/instances/<name>/` with its jar (imported
servers) or with the jar in `<data>/jars/` (servers created by Align). To run one without Align,
stop the container, move the folder out, `chown` it to your user, and start it with
`java -Xmx2G -jar <jar> --nogui` as before.

## Files

On the host (`<data>` is the data folder, `/srv/align` by default):

| Path | Content |
|---|---|
| `/etc/align/align.env` | Settings written by setup.sh: data folder, GUI address, EULA, limits (readable by root only) |
| `/etc/align/admin_keys` | GUI admin keys (root, read-only in the container) |
| `/etc/align/folder_access` | Host accounts that may open the server folders (readable by root only) |
| `<data>/instances/<name>/` | Server folders |
| `<data>/meta/<name>.json` | Per-instance settings (jar, memory, Java, autostart) |
| `<data>/jars/` | Core jars downloaded from PaperMC or uploaded |
| `<data>/java/` | Java runtimes downloaded from Adoptium |
| `<data>/backups/` | Backups made before file edits, plugin changes and deletions in plugin folders, and the plugin snapshots. Config files in them may contain passwords. **Resetting a world makes no backup**, and deleting an instance also deletes its backups. Old backups are never removed automatically: check the size now and then. |
| `<data>/uploads/`, `<data>/downloads/` | Files in transit between the GUI and the agent |
| `<data>/ssh/host_ed25519` | The agent's SSH host key |
| `<data>/audit/audit.jsonl` | What each admin changed |

A plugin's own settings are in `<data>/instances/<name>/plugins/<plugin>/`. Most plugins create
that folder when the server first starts with them.

On the computer that runs the GUI, in `.config/align-gui/` in your home folder:

| File | Content |
|---|---|
| `config.json` | Sources, trusted host keys and preferences. It holds the path of the private key, not the key. |
| `plugin-sources.json` | Which site each installed plugin came from. Copy it when you change computers, or updates have to be identified again. |
| `cache/images/` | Pictures of plugins; can be deleted |
