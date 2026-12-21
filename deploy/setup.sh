#!/usr/bin/env bash
# Align agent setup, run in this directory:
#   sudo ./setup.sh            first install, or change settings (current values are defaults)
#   sudo ./setup.sh upgrade    after git pull: keep settings, rebuild and restart
#
# It asks for: the data folder, the SSH address for the GUI, the GUI admin key(s), and the
# Minecraft EULA. Then it writes .env, prepares the folders and starts the container.
set -euo pipefail

SERVICE_UID=10001
SCRIPT=$(readlink -f "$0")
cd "$(dirname "$SCRIPT")"

if [ "$(id -u)" -ne 0 ]; then
  echo "setup.sh needs root (folder ownership, /etc/align); re-running with sudo..."
  exec sudo -- bash "$SCRIPT" "$@"
fi

bold() { printf '\n\033[1m%s\033[0m\n' "$*"; }
ok()   { printf '  \033[32mOK\033[0m  %s\n' "$*"; }
warn() { printf '  \033[33m!!\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mERROR\033[0m  %s\n' "$*" >&2; exit 1; }

# get KEY: value of KEY in .env (empty if missing)
get() { [ -f .env ] && sed -n "s/^$1=//p" .env | tail -n1 || true; }
# put KEY VALUE: set KEY in .env
put() {
  local k=$1 v=$2
  if grep -q "^$k=" .env; then
    sed -i "s|^$k=.*|$k=$(printf '%s' "$v" | sed 's/[|&\\]/\\&/g')|" .env
  else
    printf '%s=%s\n' "$k" "$v" >>.env
  fi
}
# ask PROMPT DEFAULT: read a line, default on empty
ask() {
  local a
  read -r -p "  $1 [$2]: " a </dev/tty || true
  printf '%s' "${a:-$2}"
}

MODE=${1:-}
case $MODE in "" | upgrade) ;; *) echo "Usage: sudo ./setup.sh [upgrade]" >&2; exit 2 ;; esac

bold "1. Docker"
command -v docker >/dev/null || fail "docker is not installed (https://docs.docker.com/engine/install/)."
docker compose version >/dev/null 2>&1 || fail "the docker compose plugin is missing."
systemctl enable --now docker >/dev/null 2>&1 || true
ok "$(docker --version)"

[ -f .env ] || { cp .env.example .env; ok "created .env from .env.example"; }
chmod 600 .env

if [ "$MODE" != upgrade ]; then
  bold "2. Data folder"
  echo "  Every instance, jar, backup and Java runtime lives here. Existing servers can be moved"
  echo "  in without copying only when they are on the same filesystem (disk / partition)."
  DATA=$(ask "data folder" "$(get ALIGN_DATA_HOST)")
  case $DATA in /*) ;; *) fail "use an absolute path" ;; esac
  put ALIGN_DATA_HOST "$DATA"

  bold "3. GUI address (SSH)"
  echo "  The container uses the host network: this is an address of this host. Host addresses:"
  ip -brief -4 addr show 2>/dev/null | awk '$1!="lo"{print "    "$1"  "$3}' || true
  LISTEN=$(ask "listen address:port" "$(get ALIGN_SSH_LISTEN)")
  case $LISTEN in *:[0-9]*) ;; *) fail "use address:port, e.g. 192.168.1.10:3320" ;; esac
  put ALIGN_SSH_LISTEN "$LISTEN"

  bold "4. Minecraft EULA"
  if [ "$(get ALIGN_EULA_ACCEPTED)" = true ]; then
    ok "already accepted ($(get ALIGN_EULA_ACCEPTED_AT))"
  else
    echo "  New instances need eula=true. Read https://aka.ms/MinecraftEULA ."
    a=$(ask "Do you agree to the Minecraft EULA for servers created by Align? (yes/no)" "no")
    if [ "$a" = yes ]; then
      put ALIGN_EULA_ACCEPTED true
      put ALIGN_EULA_ACCEPTED_AT "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
      ok "accepted"
    else
      warn "not accepted: Align can run imported servers, but cannot create new ones"
    fi
  fi
fi

DATA=$(get ALIGN_DATA_HOST); DATA=${DATA:-/srv/align}
CONF=$(get ALIGN_CONFIG_HOST); CONF=${CONF:-/etc/align}

bold "5. Folders"
install -d -o root -g root -m 755 "$CONF"
touch "$CONF/admin_keys"
chown root:root "$CONF/admin_keys"; chmod 644 "$CONF/admin_keys"
install -d -m 750 "$DATA"
chown "$SERVICE_UID:$SERVICE_UID" "$DATA"
ok "$DATA (uid $SERVICE_UID), $CONF/admin_keys (root, read-only in the container)"

if [ "$MODE" != upgrade ]; then
  bold "6. GUI admin keys ($CONF/admin_keys)"
  n=$(grep -cE '^(ssh-ed25519|ecdsa-sha2-nistp(384|521)) ' "$CONF/admin_keys" || true)
  echo "  $n key(s) now. Paste a public key line (ssh-ed25519 / ecdsa P-384 / P-521) to add one,"
  echo "  or press Enter to keep the list. The GUI shows its key under Settings > Connections."
  while :; do
    read -r -p "  key: " line </dev/tty || line=
    [ -z "$line" ] && break
    if ! printf '%s\n' "$line" | grep -qE '^(ssh-ed25519|ecdsa-sha2-nistp(384|521)) [A-Za-z0-9+/=]+( .*)?$'; then
      warn "not a supported public key line; skipped"; continue
    fi
    tmp=$(mktemp); printf '%s\n' "$line" >"$tmp"
    if command -v ssh-keygen >/dev/null && ! ssh-keygen -lf "$tmp" >/dev/null 2>&1; then
      rm -f "$tmp"; warn "ssh-keygen cannot read this key; skipped"; continue
    fi
    rm -f "$tmp"
    if grep -qF "$(printf '%s' "$line" | awk '{print $2}')" "$CONF/admin_keys"; then
      ok "already listed"
    else
      printf '%s\n' "$line" >>"$CONF/admin_keys"; ok "added"
    fi
  done
fi

bold "7. Build and start"
docker compose up -d --build --remove-orphans
for _ in $(seq 1 30); do
  if docker logs align 2>&1 | grep -qE 'SSH \(GUI\) listening|SSH port stays closed'; then break; fi
  sleep 1
done
docker image prune -f --filter label=io.align.app=align-agent >/dev/null 2>&1 || true
docker logs --tail 5 align 2>&1 | sed 's/^/    /'
FP=$(docker exec align align-agent fingerprint 2>/dev/null || true)
[ -n "$FP" ] && ok "SSH host key fingerprint (compare in the GUI): $FP"
ok "done. Import an existing server with: sudo ./align-import.sh <folder> <name>"
