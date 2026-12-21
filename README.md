<div align="center">

# Align

**Run your own Minecraft servers from one desktop app**

English | [繁體中文](README.zh-TW.md)

</div>

> Last modified: 2026-12-22 | Base commit: `9cc7a05`

Align manages Paper, Folia and Velocity servers on hosts you own. Each host runs a small agent
in Docker that starts its servers. The Align desktop app connects to every agent over SSH.

- Start, stop and restart servers, and watch their console and logs live
- Edit config files, `server.properties`, plugins and worlds, with automatic backups
- Download Paper, Folia and Velocity from PaperMC, and Java from Adoptium, when needed
- Move existing server folders in without copying them
- No ports or settings are managed for you: each server keeps its own configuration

> **Status: prototype.** Not tested in production yet.

## Install

On each host (Linux with Docker):

```sh
git clone <this repository> align
cd align/deploy
sudo ./setup.sh
sudo ./align-import.sh /path/to/existing/server lobby   # optional, per server
```

Then add the host in the desktop app under Settings > Connections.

Details: [docs/DEPLOY.md](docs/DEPLOY.md). Developers: [docs/PROJECT-DEV.md](docs/PROJECT-DEV.md).

## License

AGPL-3.0. See [LICENSE](LICENSE).
