#!/usr/bin/env bash
# Align agent setup, run in this directory:
#   sudo ./setup.sh            first install; later it asks which of these to do:
#   sudo ./setup.sh upgrade    after git pull: keep settings, rebuild and restart
#   sudo ./setup.sh settings   change settings (current values are defaults), rebuild and restart
#   sudo ./setup.sh access     choose the host accounts that may open the server folders; also
#                              repairs the owner of files they put there. Restarts nothing.
#
# It asks for: the data folder, the SSH address for the GUI, the GUI admin key(s), the
# Minecraft EULA, and the host accounts that may open the server folders. Then it writes the settings, prepares the folders and starts the container.
# The settings are in /etc/align, not here: this folder can be deleted and cloned again.
set -euo pipefail

SERVICE_UID=10001
SETTINGS=/etc/align/align.env
SCRIPT=$(readlink -f "$0")
cd "$(dirname "$SCRIPT")"
. ./folder-access.sh

if [ "$(id -u)" -ne 0 ]; then
  echo "setup.sh needs root (folder ownership, /etc/align); re-running with sudo..."
  exec sudo -- bash "$SCRIPT" "$@"
fi

bold() { printf '\n\033[1m%s\033[0m\n' "$*"; }
ok()   { printf '  \033[32mOK\033[0m  %s\n' "$*"; }
warn() { printf '  \033[33m!!\033[0m  %s\n' "$*"; }
fail() { printf '  \033[31mERROR\033[0m  %s\n' "$*" >&2; exit 1; }

# get KEY: value of KEY in the settings (empty if missing)
get() { sed -n "s/^$1=//p" "$SETTINGS" | tail -n1; }
# put KEY VALUE: set KEY in the settings
put() {
  local k=$1 v=$2
  if grep -q "^$k=" "$SETTINGS"; then
    sed -i "s|^$k=.*|$k=$(printf '%s' "$v" | sed 's/[|&\\]/\\&/g')|" "$SETTINGS"
  else
    printf '%s=%s\n' "$k" "$v" >>"$SETTINGS"
  fi
}
compose() { docker compose --env-file "$SETTINGS" "$@"; }

# container_settings: the settings the existing container was created with (KEY=value lines),
# leaving out what comes with its image
container_settings() {
  local env='{{range .Config.Env}}{{println .}}{{end}}' image
  image=$(docker inspect -f '{{.Image}}' align 2>/dev/null) || return 0
  docker inspect -f "$env" align | grep '^ALIGN_' |
    grep -vxFf <(docker image inspect -f "$env" "$image" 2>/dev/null | grep '^ALIGN_') || true
}

# load_settings: find the settings of an earlier setup, or start from the example. An upgrade
# never falls back to the example: a wrong data folder would look as if every server were gone.
load_settings() {
  local old line
  install -d -o root -g root -m 755 "$(dirname "$SETTINGS")"
  if [ -f "$SETTINGS" ]; then
    [ ! -f .env ] || warn "$PWD/.env is not used any more ($SETTINGS is); you can delete it"
  elif [ -f .env ]; then
    mv -- .env "$SETTINGS"
    ok "moved the settings from $PWD/.env to $SETTINGS"
  else
    old=$(container_settings)
    if grep -q '^ALIGN_DATA_HOST=/' <<<"$old"; then
      # In place only when complete: a later run must not take a half-filled file for the settings.
      cp .env.example "$SETTINGS.new"
      while IFS= read -r line; do SETTINGS=$SETTINGS.new put "${line%%=*}" "${line#*=}"; done <<<"$old"
      mv -- "$SETTINGS.new" "$SETTINGS"
      ok "took the settings over from the existing container into $SETTINGS"
    elif [ "$MODE" = upgrade ] || [ "$MODE" = access ]; then
      fail "no settings found in $SETTINGS; run: sudo ./setup.sh"
    else
      cp .env.example "$SETTINGS"
      ok "created $SETTINGS"
    fi
  fi
  # A template checked out with Windows line breaks would put them into every value.
  sed -i 's/\r$//' "$SETTINGS"
  chown root:root "$SETTINGS"; chmod 600 "$SETTINGS"
}
# ask PROMPT DEFAULT: read a line, default on empty
ask() {
  local a
  read -r -p "  $1 [$2]: " a </dev/tty || true
  printf '%s' "${a:-$2}"
}

# ---- GUI admin keys ----------------------------------------------------------
# kblobs/klines/kdescs: the listed keys (blob, full line, label); ksel: blob -> 1 when allowed
KEY_RE='(ssh-ed25519|ecdsa-sha2-nistp(256|384|521)|ssh-rsa|ssh-dss|sk-[a-z0-9@.-]+) [A-Za-z0-9+/]+=*( .*)?$'
# kopts: blob -> 1 when the line has options (from=, command=, ...), which Align does not support
kblobs=() klines=() kdescs=() kskipped=()
declare -A ksel=() kopts=()
TUI=

# ensure_gum: gum (https://github.com/charmbracelet/gum) draws the key list. Installed from the
# system's own APT repositories when missing; without it the prompts are plain text.
ensure_gum() {
  [ -z "${ALIGN_SETUP_PLAIN:-}" ] && [ -t 0 ] && [ -t 1 ] || return 1
  command -v gum >/dev/null && return 0
  if command -v apt-get >/dev/null; then
    echo "  installing gum (draws the key list) with apt ..."
    DEBIAN_FRONTEND=noninteractive apt-get -qq install -y gum >/dev/null 2>&1 || true
  fi
  command -v gum >/dev/null
}

cancelled() { fail "Setup cancelled; the admin keys were not changed."; }

admin_key_count() {
  grep -cE '^([^#].*[[:blank:]])?(ssh-ed25519|ecdsa-sha2-nistp(384|521)) ' "$CONF/admin_keys" 2>/dev/null || true
}

# host_login_users: regular accounts that can log in (UID_MIN..UID_MAX, a real shell)
host_login_users() {
  local min max
  min=$(awk '$1 == "UID_MIN" {print $2}' /etc/login.defs 2>/dev/null); min=${min:-1000}
  max=$(awk '$1 == "UID_MAX" {print $2}' /etc/login.defs 2>/dev/null); max=${max:-60000}
  getent passwd | awk -F: -v min="$min" -v max="$max" \
    '$3 >= min && $3 <= max && $7 !~ /(nologin|false|sync)$/ {print $1}' | sort -u
}

# find_key LINE: "TYPE BLOB COMMENT" out of an authorized_keys line, without options in front.
# Splits at white space like the agent does.
find_key() {
  printf '%s' "$1" | tr -d '\r' | tr -s '[:blank:]' ' ' | grep -oE "(^| )$KEY_RE" | sed 's/^ //' || true
}

# add_key SOURCE KEYLINE [allow]: list a key once; "allow" ticks it, also when already listed.
# Returns 1 when the key type is not supported or ssh-keygen cannot read it.
add_key() {
  local type blob comment fp i
  type=${2%% *}; blob=${2#* }; blob=${blob%% *}
  comment=${2#"$type $blob"}; comment=$(printf '%s' "${comment# }" | tr -d '[:cntrl:]')
  case $type in
    ssh-ed25519 | ecdsa-sha2-nistp384 | ecdsa-sha2-nistp521) ;;
    *) kskipped+=("$1: $type ${comment:-(no comment)}"); return 1 ;;
  esac
  if command -v ssh-keygen >/dev/null; then
    fp=$(printf '%s %s\n' "$type" "$blob" | ssh-keygen -lf - 2>/dev/null | awk '{print $2}') || fp=
    [ -n "$fp" ] || { kskipped+=("$1: unreadable $type key ${comment:-(no comment)}"); return 1; }
  else
    fp="...${blob: -16}"
  fi
  [ "${3:-}" = allow ] && ksel[$blob]=1
  for i in "${kblobs[@]}"; do [ "$i" = "$blob" ] && return 0; done
  kblobs+=("$blob"); klines+=("$type $blob${comment:+ $comment}")
  # The number keeps labels unique. gum splits --selected at commas, so commas become U+201A.
  kdescs+=("${#kblobs[@]}. [$1] ${type#ecdsa-sha2-} ${comment//,/‚} $fp${kopts[$blob]:+ (has options)}")
}

# note_options LINE KEY: remember that LINE restricts KEY with options
note_options() {
  local blob=${2#* }
  case $1 in "${2%% *}"*) ;; *) kopts[${blob%% *}]=1 ;; esac
}

# collect_keys: keys already allowed (ticked), then keys found in authorized_keys (not ticked)
collect_keys() {
  local u home f raw key
  while IFS= read -r raw || [ -n "$raw" ]; do
    case $raw in '' | '#'*) continue ;; esac
    key=$(find_key "$raw")
    [ -n "$key" ] || continue
    note_options "$raw" "$key"
    add_key allowed "$key" allow || true
  done <"$CONF/admin_keys"
  for u in root $(host_login_users); do
    home=$(getent passwd "$u" | cut -d: -f6)
    f=$home/.ssh/authorized_keys
    [ -r "$f" ] || continue
    while IFS= read -r raw || [ -n "$raw" ]; do
      case $raw in '' | '#'*) continue ;; esac
      key=$(find_key "$raw")
      [ -n "$key" ] || continue
      note_options "$raw" "$key"
      add_key "$u" "$key" || true
    done <"$f"
  done
}

# pick_keys: tick the allowed keys (gum: arrows, Space, Enter; plain: numbers toggle)
pick_keys() {
  local i answer line tok
  if [ -n "$TUI" ]; then
    local -a pre=() sel=()
    for i in "${!kblobs[@]}"; do [ -n "${ksel[${kblobs[$i]}]:-}" ] && pre+=("${kdescs[$i]}"); done
    [ ${#pre[@]} -gt 0 ] && sel=(--selected "$(IFS=,; printf '%s' "${pre[*]}")")
    answer=$(gum choose --no-limit --header "Admin keys (Space = tick, Enter = done)" \
      "${sel[@]}" "${kdescs[@]}") || cancelled
    ksel=()
    while IFS= read -r line; do
      for i in "${!kdescs[@]}"; do
        if [ "${kdescs[$i]}" = "$line" ]; then ksel[${kblobs[$i]}]=1; echo "    $line"; fi
      done
    done <<<"$answer"
    return 0
  fi
  while :; do
    for i in "${!kblobs[@]}"; do
      printf '    [%s] %s\n' "$([ -n "${ksel[${kblobs[$i]}]:-}" ] && echo x || echo ' ')" "${kdescs[$i]}"
    done
    read -r -p "  Numbers to toggle (Enter = done): " line || line=
    [ -z "$line" ] && return 0
    for tok in ${line//[!0-9]/ }; do
      i=$((10#$tok - 1))
      [ "$i" -ge 0 ] && [ "$i" -lt ${#kblobs[@]} ] || { warn "no key number $tok"; continue; }
      if [ -n "${ksel[${kblobs[$i]}]:-}" ]; then unset "ksel[${kblobs[$i]}]"; else ksel[${kblobs[$i]}]=1; fi
    done
  done
}

# confirm_paste: exit status 0 to paste a key; the default is yes while no key is allowed
confirm_paste() {
  local a rc=0 def=false hint="y/N"
  [ ${#ksel[@]} -eq 0 ] && { def=true; hint="Y/n"; }
  if [ -n "$TUI" ]; then
    gum confirm --default="$def" "Paste another public key (content of a .pub file)?" || rc=$?
    [ "$rc" -le 1 ] || cancelled
    return "$rc"
  fi
  read -r -p "  Paste another public key (content of a .pub file)? [$hint] " a || a=n
  case $a in [Yy]*) return 0 ;; '') [ "$def" = true ] ;; *) return 1 ;; esac
}

paste_key() {
  local line key
  if [ -n "$TUI" ]; then
    line=$(gum input --char-limit 0 --width 100 --header "Public key (one line)" \
      --placeholder "ssh-ed25519 AAAA... name@pc") || cancelled
  else
    read -r -p "  key: " line || line=
  fi
  key=$(printf '%s' "$line" | grep -oE "^$KEY_RE" || true)
  if [ -z "$key" ]; then warn "not a public key line; nothing added"
  elif add_key pasted "$key" allow; then ok "added: ${key%% *} $(printf '%s' "$key" | cut -d' ' -f3- | tr -d '[:cntrl:]')"
  else warn "not added: use a readable Ed25519, ECDSA P-384 or P-521 key"; fi
}

write_admin_keys() {
  local i tmp=$CONF/admin_keys.tmp
  {
    echo "# Admin keys for the Align GUI. Written by setup.sh; run it again to change them."
    for i in "${!kblobs[@]}"; do
      [ -z "${ksel[${kblobs[$i]}]:-}" ] || printf '%s\n' "${klines[$i]}"
    done
  } >"$tmp"
  for i in "${!kblobs[@]}"; do
    [ -z "${ksel[${kblobs[$i]}]:-}" ] || [ -z "${kopts[${kblobs[$i]}]:-}" ] ||
      warn "options such as from= or command= are not supported and were left out; this key has full control: ${kdescs[$i]}"
  done
  chown root:root "$tmp"; chmod 644 "$tmp"
  mv "$tmp" "$CONF/admin_keys"
}

# ---- Host accounts that may open the server folders ---------------------------
# choose_access: tick accounts and what each may do; writes ACCESS_FILE
choose_access() {
  local u i n line tok answer first=() sel=() names=() labels=() pre=()
  local -A may=()
  while read -r u _ line; do may[$u]=$line; done < <(access_entries)
  for u in $(host_login_users); do
    [ "$(id -u "$u")" != "$SERVICE_UID" ] || continue
    names+=("$u"); labels+=("${#names[@]}. $u")
    [ -z "${may[$u]:-}" ] || pre+=("${labels[-1]}")
  done
  if [ ${#names[@]} -eq 0 ]; then echo "  This host has no login accounts besides root."; return 0; fi
  echo "  Nobody but root needs this: the GUI edits files too, and keeps backups."
  echo "  Read only: worlds, plugins, logs, backups and config files, which often hold passwords."
  echo "  Read and write: also change them. Whoever can replace a jar can run any program as the"
  echo "  servers' account. Such changes are neither backed up nor in the audit log."
  if [ -n "$TUI" ]; then
    [ ${#pre[@]} -eq 0 ] || sel=(--selected "$(IFS=,; printf '%s' "${pre[*]}")")
    answer=$(gum choose --no-limit --header "Accounts that may open the server folders (Space = tick, Enter = done)" \
      ${sel[@]+"${sel[@]}"} "${labels[@]}") || fail "cancelled; the folder access was not changed"
    for i in "${!names[@]}"; do
      u=${names[$i]}
      if ! grep -qxF -- "${labels[$i]}" <<<"$answer"; then unset "may[$u]"; continue; fi
      if [ "${may[$u]:-r}" = rw ]; then first=(--selected "Read and write"); else first=(--selected "Read only"); fi
      line=$(gum choose --header "$u may" "${first[@]}" "Read only" "Read and write") ||
        fail "cancelled; the folder access was not changed"
      if [ "$line" = "Read and write" ]; then may[$u]=rw; else may[$u]=r; fi
    done
  else
    while :; do
      for i in "${!names[@]}"; do printf '    [%-2s] %s\n' "${may[${names[$i]}]:-}" "${labels[$i]}"; done
      read -r -p "  Numbers to change: none -> r (read) -> rw (read and write) (Enter = done): " line || line=
      [ -n "$line" ] || break
      for tok in ${line//[!0-9]/ }; do
        n=$((10#$tok - 1))
        [ "$n" -ge 0 ] && [ "$n" -lt ${#names[@]} ] || { warn "no account number $tok"; continue; }
        u=${names[$n]}
        case ${may[$u]:-} in '') may[$u]=r ;; r) may[$u]=rw ;; *) unset "may[$u]" ;; esac
      done
    done
  fi
  # An empty list stays as a file: apply_access then takes the access back.
  if [ ${#may[@]} -eq 0 ] && [ ! -f "$ACCESS_FILE" ]; then echo "  Nobody but root."; return 0; fi
  {
    echo "# Host accounts that may open the server folders. Written by setup.sh; change them with:"
    echo "# sudo ./setup.sh access"
    for u in "${!may[@]}"; do printf '%s %s\n' "$u" "${may[$u]}"; done | sort
  } >"$ACCESS_FILE.tmp"
  chown root:root "$ACCESS_FILE.tmp"; chmod 600 "$ACCESS_FILE.tmp"
  mv -- "$ACCESS_FILE.tmp" "$ACCESS_FILE"
}

# set_access: bring the folders in line with ACCESS_FILE
set_access() {
  local name uid perm n=0
  [ -f "$ACCESS_FILE" ] || return 0
  ensure_acl || { warn "setfacl is missing (package acl): the folder access was not changed"; return 1; }
  echo "  setting the access to instances/ and backups/ (large worlds take a while) ..."
  if ! apply_access "$DATA" instances backups; then
    warn "the access could not be set completely. Does the disk support ACLs? Then run: sudo ./setup.sh access"
    return 1
  fi
  while read -r name uid perm; do
    n=$((n + 1))
    if [ "$perm" = rw ]; then ok "$name may read and write"; else ok "$name may read"; fi
  done < <(access_entries)
  [ "$n" -gt 0 ] || ok "only root and the agent"
  check_access "$DATA"
}

# check_data_folder DIR: the folder gets mode 750 and uid 10001, so only accept one that is
# Align's already, or new, or empty. Taking over a home or system folder locks people out.
check_data_folder() {
  local d=$1 h
  case $d in
    / | /home | /media | /mnt | /opt | /srv | /tmp | /var | /var/lib | \
    /bin | /bin/* | /boot | /boot/* | /dev | /dev/* | /etc | /etc/* | /lib | /lib/* | /lib64 | /lib64/* | \
    /proc | /proc/* | /root | /run | /run/* | /sbin | /sbin/* | /sys | /sys/* | /usr | /usr/*)
      fail "$d is a system folder; use a folder of its own, e.g. /srv/align" ;;
  esac
  [ -e "$d" ] || return 0
  [ -d "$d" ] || fail "$d is not a folder"
  [ -d "$d/instances" ] && [ -d "$d/meta" ] && return 0
  while IFS=: read -r _ _ _ _ _ h _; do
    [ "$h" != "$d" ] || fail "$d is a home folder; use a folder of its own, e.g. $d/align"
  done < <(getent passwd)
  [ -z "$(find "$d" -mindepth 1 -maxdepth 1 ! -name lost+found -print -quit)" ] ||
    fail "$d is not empty and not an Align data folder; use a new folder, e.g. $d/align"
}

# choose_mode: ask what to do on a host that is already set up; Enter upgrades
choose_mode() {
  local a up="Upgrade only: keep every setting" change="Change settings"
  local access="Choose who may open the server folders"
  bold "Align is already set up on this host. What do you want to do?"
  echo "  The first two rebuild the agent. If it restarts, the servers it runs stop; only those"
  echo "  with autostart on start again. The third restarts nothing."
  if [ -z "${ALIGN_SETUP_PLAIN:-}" ] && [ -t 0 ] && [ -t 1 ] && command -v gum >/dev/null; then
    a=$(gum choose --header "" "$up" "$change" "$access") || fail "cancelled; nothing was changed"
    case $a in "$change") MODE=settings ;; "$access") MODE=access ;; *) MODE=upgrade ;; esac
    return
  fi
  echo "    1) $up"
  echo "    2) $change"
  echo "    3) $access"
  while :; do
    a=
    read -r -p "  1, 2 or 3, q to quit [1]: " a </dev/tty || fail "no answer; run: sudo ./setup.sh upgrade | settings | access"
    case $a in
      "" | 1) MODE=upgrade; return ;;
      2) MODE=settings; return ;;
      3) MODE=access; return ;;
      [Qq]) fail "cancelled; nothing was changed" ;;
    esac
  done
}

MODE=${1:-}
case $MODE in "" | upgrade | settings | access) ;; *) echo "Usage: sudo ./setup.sh [upgrade | settings | access]" >&2; exit 2 ;; esac
# The container tells: settings alone may be left from a first install that was cancelled halfway.
if [ -z "$MODE" ] && docker inspect align >/dev/null 2>&1; then
  choose_mode
fi

if [ "$MODE" = access ]; then
  load_settings
  DATA=$(get ALIGN_DATA_HOST); DATA=$(readlink -m -- "${DATA:-/srv/align}")
  check_data_folder "$DATA"
  [ -d "$DATA/instances" ] && [ -d "$DATA/backups" ] || fail "$DATA has no server folders yet; run: sudo ./setup.sh"
  bold "Host accounts that may open the server folders"
  if ensure_gum; then TUI=1; else TUI=; warn "Using plain text prompts."; fi
  choose_access
  set_access || exit 1
  exit 0
fi

bold "1. Docker"
command -v docker >/dev/null || fail "docker is not installed (https://docs.docker.com/engine/install/)."
docker compose version >/dev/null 2>&1 || fail "the docker compose plugin is missing."
systemctl enable --now docker >/dev/null 2>&1 || true
ok "$(docker --version)"

load_settings

if [ "$MODE" != upgrade ]; then
  bold "2. Data folder"
  echo "  Every instance, jar, backup and Java runtime lives here. Existing servers can be moved"
  echo "  in without copying only when they are on the same filesystem (disk / partition)."
  DATA=$(ask "data folder" "$(get ALIGN_DATA_HOST)")
  case $DATA in /*) ;; *) fail "use an absolute path" ;; esac
  DATA=$(readlink -m -- "$DATA")
  check_data_folder "$DATA"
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
check_data_folder "$(readlink -m -- "$DATA")"

bold "5. Folders"
install -d -o root -g root -m 755 "$CONF"
touch "$CONF/admin_keys"
chown root:root "$CONF/admin_keys"; chmod 644 "$CONF/admin_keys"
install -d -m 750 "$DATA"
chown "$SERVICE_UID:$SERVICE_UID" "$DATA"
ok "$DATA (uid $SERVICE_UID), $CONF/admin_keys (root, read-only in the container)"

if [ "$MODE" != upgrade ]; then
  bold "6. GUI admin keys ($CONF/admin_keys)"
  KEYS_BEFORE=$(admin_key_count)
  collect_keys
  if [ ${#kskipped[@]} -gt 0 ]; then
    echo "  Not listed (only Ed25519, ECDSA P-384 and P-521 work):"
    printf '    %s\n' "${kskipped[@]}"
  fi
  if ensure_gum; then TUI=1; else TUI=; warn "Using plain text prompts."; fi
  if [ ${#kblobs[@]} -eq 0 ]; then
    echo "  No key is allowed yet, and none was found in this host's authorized_keys files."
  else
    echo "  Whoever holds a ticked key has full control of the servers through the GUI."
    echo "  Listed: keys already allowed, and keys in this host's authorized_keys files."
    pick_keys
  fi
  while confirm_paste; do paste_key; done
  write_admin_keys
  n=$(admin_key_count)
  if [ "$n" -gt 0 ]; then ok "$n admin key(s) allowed"
  else warn "no admin key: the SSH port stays closed and the GUI cannot connect"; fi
fi

if [ "$MODE" != upgrade ]; then
  bold "7. Host accounts that may open the server folders"
  choose_access
fi

bold "8. Build and start"
OLD_ID=$(docker inspect -f '{{.Id}} {{.State.Running}}' align 2>/dev/null || true)
compose up -d --build --remove-orphans
# An agent that started without any key keeps its SSH port closed until it is restarted.
if [ "${KEYS_BEFORE:-}" = 0 ] && [ "$(admin_key_count)" -gt 0 ] \
  && [ "$OLD_ID" = "$(docker inspect -f '{{.Id}} {{.State.Running}}' align)" ]; then
  compose restart
fi
for _ in $(seq 1 30); do
  if docker logs align 2>&1 | grep -qE 'SSH \(GUI\) listening|SSH port stays closed'; then break; fi
  sleep 1
done
docker image prune -f --filter label=io.align.app=align-agent >/dev/null 2>&1 || true
docker logs --tail 5 align 2>&1 | sed 's/^/    /'
FP=$(docker exec align align-agent fingerprint 2>/dev/null || true)
[ -n "$FP" ] && ok "SSH host key fingerprint (compare in the GUI): $FP"
# The agent has created the folders by now.
if [ "$MODE" != upgrade ] && [ -d "$DATA/instances" ] && [ -d "$DATA/backups" ]; then set_access || true; fi
ok "done. Import an existing server with: sudo ./align-import.sh <folder> <name>"
