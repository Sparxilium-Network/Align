#!/usr/bin/env bash
# Move an existing server folder into Align and register it.
#
#   sudo ./align-import.sh [--allow-copy] [--jar FILE] [--memory 4G] [--java 21] <folder> <name>
#
# The folder is MOVED (renamed) to <data>/instances/<name>/, which is instant even for
# hundreds of GB, then handed to the container user (uid 10001). Across filesystems a rename
# is impossible; then nothing happens unless --allow-copy is given, which copies (showing the
# size and free space first), and only removes the original after the copy was checked, written
# to disk and registered.
# With several server jars in the folder it asks which one to use, before anything is moved.
# The server must be stopped. Nothing inside the folder is changed except ownership.
set -euo pipefail

SERVICE_UID=10001
SETTINGS=/etc/align/align.env
SCRIPT=$(readlink -f "$0")
cd "$(dirname "$SCRIPT")"
[ "$(id -u)" -eq 0 ] || exec sudo -- bash "$SCRIPT" "$@"

. ./folder-access.sh

fail() { printf '\033[31mERROR\033[0m %s\n' "$*" >&2; exit 1; }
info() { printf '  %s\n' "$*"; }

ALLOW_COPY=0; ADOPT=(); JAR=
while [ $# -gt 0 ]; do
  case $1 in
    --allow-copy) ALLOW_COPY=1 ;;
    --jar) [ -n "${2:-}" ] || fail "$1 needs a value"; JAR=$2; shift ;;
    --memory|--java) [ $# -ge 2 ] || fail "$1 needs a value"; ADOPT+=("$1" "$2"); shift ;;
    -h|--help) sed -n '2,13p' "$SCRIPT" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) fail "unknown option $1" ;;
    *) break ;;
  esac
  shift
done
[ $# -eq 2 ] || fail "usage: sudo ./align-import.sh [--allow-copy] [--jar FILE] [--memory 4G] [--java 21] <folder> <name>"
SRC=$(readlink -f -- "$1") || fail "$1 does not exist"
NAME=$2

printf '%s' "$NAME" | grep -qE '^[a-z0-9][a-z0-9_-]{0,31}$' ||
  fail "name: 1-32 chars of a-z, 0-9, '_' or '-', starting with a letter or digit"
[ -d "$SRC" ] && [ ! -L "$1" ] || fail "$1 is not a folder"
[ -f "$SETTINGS" ] || fail "$SETTINGS does not exist; run setup.sh first"
DATA=$(sed -n "s/^ALIGN_DATA_HOST=//p" "$SETTINGS" | tail -n1 | tr -d '\r')
DATA=$(readlink -m -- "${DATA:-/srv/align}")
[ -d "$DATA" ] || fail "$DATA does not exist; run setup.sh first"
DEST_PARENT="$DATA/instances"
install -d -o "$SERVICE_UID" -g "$SERVICE_UID" -m 755 "$DEST_PARENT"
DEST="$DEST_PARENT/$NAME"
[ ! -e "$DEST" ] || fail "$DEST already exists"
[ ! -e "$DATA/meta/$NAME.json" ] || fail "an instance named '$NAME' is already registered"
case "$SRC/" in "$DATA"/*) fail "$SRC is already inside $DATA" ;; esac
case "$DATA/" in "$SRC"/*) fail "$DATA is inside $SRC" ;; esac
[ "$SRC" != / ] || fail "refusing /"

# in_use DIR: prints "PID (command)" of a process whose working directory or an open file is in DIR.
# Compared by device and inode, not by path: a server in another container shows other paths,
# and one started from elsewhere has another working directory. A running server always holds its
# jar, log and session.lock open.
in_use() {
  local open hit pid
  open=$(printf '%s\0' /proc/[0-9]*/cwd /proc/[0-9]*/fd/* | xargs -0 stat -L -c '%d:%i %n' 2>/dev/null || true)
  hit=$(awk 'NR == FNR {n[$1] = $2; next} $1 in n {print n[$1]; exit}' <(printf '%s\n' "$open") <(find "$1" -printf '%D:%i\n'))
  [ -n "$hit" ] || return 1
  pid=${hit#/proc/}; pid=${pid%%/*}
  printf '%s (%s)' "$pid" "$(tr '\0' ' ' 2>/dev/null <"/proc/$pid/cmdline" | cut -c1-80)"
}

# listing DIR: checksum over type, size, time, link target and path of everything in DIR
listing() {
  (cd "$1" && find . -type d -printf '0 d %P\0' -o -printf '%T@ %y %s %l %P\0') |
    sed -z 's/\.[0-9]*//' | sort -z | sha256sum
}

if user=$(in_use "$SRC"); then
  fail "process $user uses $SRC; stop the server first"
fi

# Links that leave the folder break inside the container (it only sees the data folder). A world
# linked from another disk would look missing, and the server would generate a new one.
OUTSIDE=()
while IFS= read -r -d '' l; do
  t=$(readlink -m -- "$l")
  # an absolute link breaks too, even when it points inside: the folder's path changes
  case "$(readlink -- "$l")" in /*) OUTSIDE+=("$l -> $t"); continue ;; esac
  case "$t/" in "$SRC"/*) ;; *) OUTSIDE+=("$l -> $t") ;; esac
done < <(find "$SRC" -type l -print0)
if [ ${#OUTSIDE[@]} -gt 0 ]; then
  info "These links are absolute or leave the folder, and will NOT work in the container:"
  printf '    %q\n' "${OUTSIDE[@]:0:20}"
  [ ${#OUTSIDE[@]} -le 20 ] || info "  ... and $((${#OUTSIDE[@]} - 20)) more"
  info "A linked world would look missing and be generated again. Move the real data in first."
  read -r -p "  Import anyway? (yes/no) [no]: " a </dev/tty || a=
  [ "$a" = yes ] || fail "cancelled; nothing was changed"
fi

docker inspect -f '{{.State.Running}}' align 2>/dev/null | grep -q true || fail "the align container is not running"

SAME_FS=0
[ "$(stat -c %d "$SRC")" != "$(stat -c %d "$DEST_PARENT")" ] || SAME_FS=1
[ "$SAME_FS" = 1 ] || [ "$ALLOW_COPY" = 1 ] || fail "$SRC is on another filesystem than $DATA: it can only be copied.
  Nothing was changed. Either move ALIGN_DATA_HOST to that disk (setup.sh), or re-run with
  --allow-copy to copy it (the original is removed only after a complete copy)."

# server_jar FILE: 0 and KIND ("velocity 4.3.1") when it is a server jar. The agent decides, by the
# same rules as when it registers the server; it reads the jar from standard input.
server_jar() {
  local rc=0
  KIND=$(docker exec -i align align-agent server-jar <"$1" 2>/dev/null) || rc=$?
  case $rc in
    0) return 0 ;;
    3) return 1 ;;
    2) fail "the running agent is older than this script. Run 'sudo ./setup.sh upgrade' first. Nothing was changed." ;;
    *) fail "the agent could not check $1 (exit code $rc). Nothing was changed." ;;
  esac
}

# started_by JAR: the start script in the folder that names it
started_by() {
  local f re
  re=$(printf '%s' "$1" | sed 's/[][\\.*^$+?(){}|]/\\&/g')
  for f in "$SRC"/*.sh; do
    [ -f "$f" ] || continue
    if grep -vE '^[[:space:]]*#' "$f" | grep -E "(^|[^[:alnum:]._-])$re([^[:alnum:]._-]|\$)" >/dev/null; then
      basename -- "$f"
      return
    fi
  done
}

# choose_jar: set JAR to one of JARS
choose_jar() {
  local a i
  if ! { [ -t 0 ] && [ -t 1 ]; }; then
    printf '    %s\n' "${LABELS[@]}" >&2
    fail "several server jars in $SRC. Nothing was changed. Name one with --jar FILE"
  fi
  if command -v gum >/dev/null; then
    a=$(gum choose --header "Which jar starts this server?" "${LABELS[@]}") || fail "cancelled; nothing was changed"
    JAR=${JARS[${a%%)*} - 1]}
    return
  fi
  echo "  Which jar starts this server?"
  printf '    %s\n' "${LABELS[@]}"
  while :; do
    read -r -p "  1-${#JARS[@]}, q to quit: " a </dev/tty || a=q
    case $a in [Qq]) fail "cancelled; nothing was changed" ;; esac
    for i in "${!JARS[@]}"; do
      [ "$a" != "$((i + 1))" ] || { JAR=${JARS[i]}; return; }
    done
  done
}

# Find the jar while the folder is still in its place.
if [ -n "$JAR" ]; then
  case "$(readlink -m -- "$SRC/$JAR")" in "$SRC"/*) ;; *) fail "--jar must name a file inside $SRC" ;; esac
  [ -f "$SRC/$JAR" ] || fail "$SRC/$JAR does not exist"
  server_jar "$SRC/$JAR" || fail "$JAR is not a Paper, Folia or Velocity jar. Nothing was changed."
else
  JARS=(); LABELS=(); named=(); others=()
  while IFS= read -r -d '' f; do
    server_jar "$f" || continue
    j=${f##*/}; by=$(started_by "$j")
    # one line each: file, tab, what the menu says about it
    if [ -n "$by" ]; then named+=("$j"$'\t'"$KIND, used by $by"); else others+=("$j"$'\t'"$KIND"); fi
  done < <(find "$SRC" -maxdepth 1 -xtype f -name '*.jar' -print0 | sort -z)
  # The one the start script uses comes first, so Enter takes it.
  for l in ${named[@]+"${named[@]}"} ${others[@]+"${others[@]}"}; do
    JARS+=("${l%$'\t'*}")
    LABELS+=("${#JARS[@]}) $(printf '%s   (%s)' "${l%$'\t'*}" "${l##*$'\t'}" | tr -d '[:cntrl:]')")
  done
  case ${#JARS[@]} in
    0) fail "no Paper, Folia or Velocity jar in $SRC. Nothing was changed. Name it with --jar FILE" ;;
    1) JAR=${JARS[0]} ;;
    *) choose_jar ;;
  esac
fi
info "server jar: $JAR"
ADOPT+=("--jar=$JAR")

COPIED=0
if [ "$SAME_FS" = 1 ]; then
  info "same filesystem: moving $SRC -> $DEST (rename, no copy)"
  # rename(2) directly: fails with EXDEV instead of silently copying (bind mounts, subvolumes).
  if ! perl -e 'rename($ARGV[0], $ARGV[1]) or die "$!\n"' "$SRC" "$DEST"; then
    fail "rename failed (different mount or subvolume?). Nothing was changed."
  fi
  info "handing the folder to uid $SERVICE_UID"
  chown -hR "$SERVICE_UID:$SERVICE_UID" "$DEST" || fail "chown failed. The folder is now at $DEST and not registered.
  Move it back with:  mv $DEST $SRC   (then check its owner)"
else
  # Small files take whole blocks, sparse files fewer: count both ways, plus 5 %.
  need=$( { du -sb "$SRC"; du -s -B1 "$SRC"; } | awk '$1 > m {m = $1} END {printf "%.0f", m * 1.05}')
  free=$(df -B1 --output=avail "$DEST_PARENT" | tail -n1 | tr -d ' ')
  info "copy needed: $(numfmt --to=iec "$need") to copy, $(numfmt --to=iec "$free") free on $DATA"
  [ "$need" -lt "$free" ] || fail "not enough free space"
  read -r -p "  Copy, then delete $SRC? (yes/no) [no]: " a </dev/tty || a=
  [ "$a" = yes ] || fail "cancelled; nothing was changed"
  BEFORE=$(listing "$SRC")
  # A new folder each time, removed when anything below fails: a rerun never meets old leftovers.
  STAGE=$(mktemp -d "$DEST_PARENT/.import-$NAME.XXXXXX")
  trap '[ -z "$STAGE" ] || rm -rf -- "$STAGE"' EXIT
  trap 'exit 130' INT TERM HUP
  cp -a -- "$SRC/." "$STAGE/" || fail "the copy failed and was removed; $SRC is unchanged"
  [ "$(listing "$STAGE")" = "$BEFORE" ] && [ "$(listing "$SRC")" = "$BEFORE" ] ||
    fail "$SRC changed while it was copied, or the copy is incomplete. The copy was removed; $SRC was not touched."
  info "writing the copy to disk"
  sync -f "$STAGE" || fail "sync failed; the copy was removed and $SRC was not touched"
  info "handing the copy to uid $SERVICE_UID"
  chown -hR "$SERVICE_UID:$SERVICE_UID" "$STAGE" || fail "chown failed; the copy was removed and $SRC was not touched"
  mv -T -- "$STAGE" "$DEST"
  STAGE=$DEST   # still removed if registering fails
  COPIED=1
fi

if ! docker exec align align-agent adopt "$NAME" "${ADOPT[@]}"; then
  echo
  [ "$COPIED" = 0 ] || fail "registering failed; the copy was removed and $SRC was not touched"
  echo "Registering failed; the folder is at $DEST (owned by uid $SERVICE_UID)."
  echo "Fix the problem and run:  docker exec align align-agent adopt $NAME [--jar FILE]"
  echo "or move it back:          mv $DEST $SRC && chown -R <user>: $SRC"
  exit 1
fi

if [ -n "$(access_entries)" ]; then
  # A moved folder does not take over the access set on instances/.
  ensure_acl && apply_access "$DATA" "instances/$NAME" ||
    info "the host accounts did not get access to it; run: sudo ./setup.sh access"
fi

if [ "$COPIED" = 1 ]; then
  STAGE=
  if user=$(in_use "$SRC"); then
    fail "'$NAME' is imported, but $SRC was NOT deleted: process $user started using it. Check which copy is current."
  fi
  [ "$(listing "$SRC")" = "$BEFORE" ] ||
    fail "'$NAME' is imported, but $SRC was NOT deleted: it changed after the copy. Check which copy is current."
  info "deleting the original $SRC"
  rm -rf -- "$SRC" || fail "'$NAME' is imported, but parts of $SRC could not be deleted; remove them by hand"
fi
