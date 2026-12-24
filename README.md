<div align="center">

<img src="gui/assets/icons/align-256.png" alt="Align" width="128" height="128">

# Align

**Run your own Minecraft servers from one desktop app**

English | [繁體中文](README.zh-TW.md)

</div>

> Last modified: 2026-12-24 | Base commit: `f4ad0d6`

Align manages Paper, Folia and Velocity servers on hosts you own. Each host runs a small agent
in Docker that starts its servers. The Align desktop app connects to every agent over SSH.

- Start, stop and restart servers, and watch their console and logs live;
  force-stop one that hangs
- Switch a server to another version or jar, and set its memory, Java version and JVM options
- Edit config files and `server.properties` and manage plugins, with automatic backups
- Find plugins on Modrinth and Hangar, collect them in a cart and install them together with their
  dependencies; update them, turn them on and off, and export them as a ZIP or a download script
- Take snapshots of all or chosen plugins with their config files, and restore them
- See which changes a running server has not taken over yet: marked in the list, tabs and rows
- Reset a world, whole or by dimension (deleted for good, without a backup). Resetting single
  dimensions keeps the seed and player data
- Download Paper, Folia and Velocity from PaperMC, and Java from Adoptium, when needed
- Move existing server folders in without copying them
- No ports or settings are managed for you: each server keeps its own configuration

> **Status: prototype.** Not tested in production yet.

## Install

On each host (Linux with Docker):

```sh
git clone https://github.com/Sparxilium-Network/Align.git align
cd align/deploy
sudo ./setup.sh
sudo ./align-import.sh /path/to/existing/server lobby   # optional, per server
```

Then add the host in the desktop app under Settings > Sources.

Details: [docs/DEPLOY.md](docs/DEPLOY.md). Developers: [docs/PROJECT-DEV.md](docs/PROJECT-DEV.md).

## License

AGPL-3.0. See [LICENSE](LICENSE).
