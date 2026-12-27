#!/usr/bin/env bash
# Tries the program on real file systems, in disk images that are mounted without
# showing them. Needs macOS and jq. With --root it examines the whole disk of the
# machine instead, which is meant for a machine without data of anybody.
set -euo pipefail

program=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
work=$(cd "$(mktemp -d)" && pwd -P)
disk=$work/disk
export XDG_STATE_HOME=$work/state

finish() {
  hdiutil detach "$disk" -force > /dev/null 2>&1 || true
  rm -r "$work"
}
trap finish EXIT

fail() {
  echo "disks: $kind: $1" >&2
  exit 1
}

is() {
  [ "$2" = "$3" ] || fail "$1 is $2 and not $3"
}

near() {
  local off=$(($2 - $3))
  [ "${off#-}" -le "$4" ] || fail "$1 is $2 and not about $3"
}

ask() {
  "$program" --json --no-save "$@" 2> "$work/errors" || fail "exit code $?: $(cat "$work/errors")"
}

mkdir "$disk"
kinds="APFS HFS+ ExFAT"
[ "${2:-}" != --root ] || kinds=
for kind in $kinds; do
  hdiutil create -quiet -size 300m -fs "$kind" -volname diskgrew "$work/image.dmg"
  hdiutil attach -quiet -nobrowse -noautofsck -mountpoint "$disk" "$work/image.dmg"
  mkdir "$disk/log"
  head -c 20000000 /dev/urandom > "$disk/log/large"
  for number in $(seq 200); do head -c $((number * 37)) /dev/urandom > "$disk/log/$number"; done
  [ "$kind" = ExFAT ] || ln "$disk/log/large" "$disk/name"
  sync
  answer=$(ask --since 1h "$disk/log")
  is "the sum" $(($(jq .new.bytes <<< "$answer") / 1024)) "$(du -skx "$disk/log" | cut -f1)"
  is "the whole disk" "$(ask "$disk" | jq .disk.whole)" true
  "$program" --quiet "$disk"
  head -c 50000000 /dev/urandom > "$disk/gone"
  tail -f "$disk/gone" > /dev/null 2>&1 &
  holder=$!
  sleep 2
  rm "$disk/gone"
  sync
  answer=$(ask --since last "$disk")
  if [ "$kind" = ExFAT ]; then
    # Its driver goes on saying that the file has a name, so nobody can tell who
    # holds it. The space is in no file then, and not missing.
    is "the number of deleted files" "$(jq '[.account.open[] | select(.process == '"$holder"')] | length' <<< "$answer")" 0
    near "what is in no file" $(($(jq .account.rest <<< "$answer") - $(jq .account.rest_then <<< "$answer"))) 50000000 5000000
  else
    is "the program of the deleted file" "$(jq -c '.account.open | map(select(.process == '"$holder"') | .program)' <<< "$answer")" '["tail"]'
    near "the deleted file" "$(jq .account.deleted <<< "$answer")" 50000000 1000000
    near "the rest" "$(jq .account.rest <<< "$answer")" "$(jq .account.rest_then <<< "$answer")" 5000000
  fi
  kill "$holder"
  wait "$holder" 2> /dev/null || true
  hdiutil detach -quiet "$disk"
  rm "$work/image.dmg"
  rm -r "$XDG_STATE_HOME"
  echo "$kind: fine"
done

if [ "${2:-}" != --root ]; then
  kind="a share that does not answer"
  # within <seconds> <command>
  within() {
    perl -e '$SIG{ALRM} = "DEFAULT"; alarm shift; exec @ARGV or die' "$@"
  }
  python3 "$(dirname "$0")/share.py" 8099 &
  server=$!
  mkdir "$work/shares" "$work/shares/share"
  until curl -s -o /dev/null http://127.0.0.1:8099/; do sleep 0.2; done
  mount_webdav -S http://127.0.0.1:8099/ "$work/shares/share"
  sleep 600 3< "$work/shares/share/file" &
  holder=$!
  hdiutil create -quiet -size 100m -fs APFS -volname diskgrew "$work/image.dmg"
  hdiutil attach -quiet -nobrowse -noautofsck -mountpoint "$disk" "$work/image.dmg"
  agent=$(pgrep -n webdavfs_agent)
  kill -STOP "$agent"
  # timed <seconds> <command>, which prints whether it ended by itself.
  timed() {
    within "$@" > "$work/answer" 2>&1 && echo yes || echo no
  }
  # shellcheck disable=SC2012
  answers=$(timed 5 ls "$work/shares/share/")
  echo "a list of open files comes to an end: $(timed 10 lsof -p "$holder")"
  whole=$(timed 20 "$program" --no-save "$disk")
  asked=$(grep -c "not asked while a network share is mounted" "$work/answer" || true)
  below=$(timed 20 "$program" --no-save "$work/shares")
  kill -CONT "$agent"
  kill "$holder"
  umount "$work/shares/share"
  kill "$server"
  hdiutil detach -quiet "$disk" -force
  rm "$work/image.dmg"
  is "whether the share answers" "$answers" no
  is "whether there is an answer next to it" "$below" yes
  grep -q "Other disks, not counted: $work/shares/share" "$work/answer" || fail "the share is not named"
  is "whether there is an answer about a whole disk" "$whole" yes
  is "whether it says what was not asked" "$asked" 1
  echo "$kind: fine"

  kind="another disk in its place"
  for name in one two; do
    hdiutil create -quiet -size 20m -fs MS-DOS -volname SAME "$work/$name.dmg"
  done
  hdiutil attach -quiet -nobrowse -noautofsck -mountpoint "$disk" "$work/one.dmg"
  "$program" --quiet "$disk" 2> "$work/errors" && known=yes || known=no
  hdiutil detach -quiet "$disk"
  hdiutil attach -quiet -nobrowse -noautofsck -mountpoint "$disk" "$work/two.dmg"
  "$program" --no-save --since last "$disk" > /dev/null 2>&1 && fail "two disks are compared"
  hdiutil detach -quiet "$disk"
  hdiutil attach -quiet -nobrowse -noautofsck -mountpoint "$disk" "$work/one.dmg"
  "$program" --no-save --since last "$disk" > /dev/null 2>&1 && again=yes || again=no
  is "whether the first is known again" "$again" "$known"
  echo "$kind: fine, known by its identifier: $known"
  exit 0
fi
kind="the whole disk"
code=0
time "$program" --json --since 1d / > "$work/answer" 2> "$work/errors" || code=$?
jq '{code: '"$code"', disk, shared, account: (.account | del(.open)), unreadable: (.unreadable | length), other: [.other_disks[].path], new: [.new.rows[] | {path, bytes}]}' "$work/answer"
cat "$work/errors"
is "the path" "$(jq -r .path "$work/answer")" /
is "the whole disk" "$(jq .disk.whole "$work/answer")" true
near "what df says" "$(($(jq .disk.used "$work/answer") / 1024))" "$(df -k /System/Volumes/Data | awk 'END { print $3 }')" 2000000
"$program" --since last / || true
