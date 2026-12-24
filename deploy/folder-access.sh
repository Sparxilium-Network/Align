# Host accounts that may open the server folders. Sourced by setup.sh and align-import.sh, which
# set SERVICE_UID.
#
# The files stay with uid 10001; the accounts get POSIX ACLs on instances/ and backups/. ssh/,
# audit/, meta/ and the transfer folders are closed to them (mode 700).
#
# One "name r" or "name rw" per line. Not in align.env: a change there would recreate the
# container and stop the servers.
ACCESS_FILE=/etc/align/folder_access

# access_entries: "NAME UID PERM" of every listed account that still exists
access_entries() {
  local name perm uid
  [ -f "$ACCESS_FILE" ] || return 0
  while read -r name perm; do
    case $perm in r | rw) ;; *) continue ;; esac
    uid=$(id -u -- "$name" 2>/dev/null) || continue
    [ "$uid" -ge 1000 ] && [ "$uid" != "$SERVICE_UID" ] || continue
    printf '%s %s %s\n' "$name" "$uid" "$perm"
  done <"$ACCESS_FILE"
}

ensure_acl() {
  command -v setfacl >/dev/null && return 0
  if command -v apt-get >/dev/null; then
    echo "  installing acl (setfacl) with apt ..."
    DEBIAN_FRONTEND=noninteractive apt-get -qq install -y acl >/dev/null 2>&1 || true
  fi
  command -v setfacl >/dev/null
}

# apply_access DATA DIR...: give the listed accounts access to the folders DIR (relative to DATA)
# and everything in them, and take it from all others.
apply_access() {
  local data=$1 name uid perm acl top="" x=""
  local -a all=(-b) as=(setpriv "--reuid=$SERVICE_UID" "--regid=$SERVICE_UID" --clear-groups)
  shift
  while read -r name uid perm; do
    if [ "$perm" = rw ]; then acl=rwX; else acl=rX; fi
    all+=(-m "u:$uid:$acl,d:u:$uid:$acl")
    top+="${top:+,}u:$uid:rx"; x+="${x:+,}u:$uid:x"
  done < <(access_entries)
  # What an account creates must stay writable for the servers.
  [ -z "$top" ] || all+=(-m "d:u:$SERVICE_UID:rwX")
  (
    cd "$data" || exit 1
    # Files the accounts put there belong to them until now.
    chown -hR "$SERVICE_UID:$SERVICE_UID" -- "$@" || exit 1
    # As the owner, not as root: an account with write access could otherwise swap in a link
    # during the run and get access to a file of the system.
    "${as[@]}" setfacl -R -P "${all[@]}" -- "$@" || exit 1
    "${as[@]}" setfacl -b -- . || exit 1
    [ -z "$top" ] || {
      # Only the way through, and no renaming or deleting of whole servers.
      "${as[@]}" setfacl -m "$x" -- . && "${as[@]}" setfacl -m "$top" -- instances backups
    }
  )
}

# check_access DATA: warn about accounts that a folder above DATA keeps out
check_access() {
  local name uid perm
  while read -r name uid perm; do
    setpriv "--reuid=$uid" "--regid=$(id -g -- "$name")" --init-groups test -x "$1/instances" ||
      warn "$name still cannot open $1/instances: a folder above it is closed to that account"
  done < <(access_entries)
}
