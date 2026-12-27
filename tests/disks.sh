#!/usr/bin/env bash
# Tries the program on real file systems, in files that are mounted. Needs root on
# Linux, jq and the tools that make ext4, XFS and btrfs. With --root it also
# examines the whole disk of the machine and a container on it, which is meant for
# a machine without data of anybody.
set -euo pipefail

program=$(realpath "$1")
work=$(mktemp -d)
disk=$work/disk
holder=
container=
export XDG_STATE_HOME=$work/state

finish() {
  [ -z "$container" ] || docker rm --force "$container" > /dev/null
  [ -z "$holder" ] || kill "$holder" 2> /dev/null || true
  for place in "$disk/window-file" "$disk/again" "$disk/other" "$disk/window" "$disk" "$work/small"; do
    ! mountpoint -q "$place" || umount "$place"
  done
  rm -r "$work"
}
trap finish EXIT

fail() {
  echo "disks: $kind: $1" >&2
  exit 1
}

# is <what> <the answer> <what it has to be>
is() {
  [ "$2" = "$3" ] || fail "$1 is $2 and not $3"
}

# near <what> <the answer> <what it has to be> <how far off it may be>
near() {
  local off=$(($2 - $3))
  [ "${off#-}" -le "$4" ] || fail "$1 is $2 and not about $3"
}

# until_is <what it has to answer> <command>
until_is() {
  local answer=
  for _ in $(seq 300); do
    answer=$("${@:2}" 2> /dev/null || true)
    [ "$answer" != "$1" ] || return 0
    sleep 0.1
  done
  fail "${*:2} is $answer and not $1"
}

random() {
  head -c "$2" /dev/urandom > "$1"
}

ask() {
  "$program" --json --no-save "$@" "$disk" 2> "$work/errors" || fail "exit code $?: $(cat "$work/errors")"
}

mkdir "$disk" "$work/small"
for kind in ext4 xfs btrfs; do
  image=$work/$kind
  truncate -s 600M "$image"
  "mkfs.$kind" "$image" > /dev/null 2>&1 || fail "cannot be made"
  mount -o loop "$image" "$disk"

  mkdir -p "$disk/log" "$disk/again" "$disk/other" "$disk/window"
  random "$disk/log/large" 20000000
  random "$disk/log/alone" 3000000
  for number in $(seq 200); do random "$disk/log/$number" $((number * 37)); done
  ln "$disk/log/large" "$disk/name"
  ln "$disk/log/100" "$disk/small-name"
  truncate -s 10G "$disk/sparse"
  sync -f "$disk"
  answer=$(ask --since 1h)
  is "the sum" "$(jq .new.bytes <<< "$answer")" "$(du -sx --block-size=1 "$disk" | cut -f1)"
  is "the number of files" "$(jq .new.files <<< "$answer")" 203
  is "the whole disk" "$(jq .disk.whole <<< "$answer")" true
  is "the free space" "$(jq .disk.free <<< "$answer")" "$(df --block-size=1 --output=avail "$disk" | tail -1 | tr -d ' ')"

  mount --bind "$disk/log" "$disk/again"
  touch "$disk/window-file"
  mount --bind "$disk/log/alone" "$disk/window-file"
  mount -t tmpfs none "$disk/window"
  truncate -s 20M "$work/other"
  mkfs.ext4 -q -F "$work/other"
  mount -o loop "$work/other" "$disk/other"
  random "$disk/other/file" 2000000
  random "$disk/window/file" 2000000
  mounted=$(ask --since 1h)
  near "the sum with mounts" "$(jq .new.bytes <<< "$mounted")" "$(jq .new.bytes <<< "$answer")" 12288
  is "the list of other disks" "$(jq -c '[.other_disks[].path]' <<< "$mounted")" "[\"$disk/other\"]"
  is "the list of places on this disk" "$(jq -c '[.same_disk[].path]' <<< "$mounted")" "[\"$disk/again\",\"$disk/window-file\"]"
  umount "$disk/again" "$disk/other" "$disk/window" "$disk/window-file"

  if [ "$kind" != ext4 ]; then
    before=$(ask --since 1h | jq .account.rest)
    cp --reflink=always "$disk/log/large" "$disk/copy"
    sync -f "$disk"
    after=$(ask --since 1h | jq .account.rest)
    near "what files share" $((before - after)) 20000000 2000000
  fi

  "$program" --quiet "$disk"
  random "$disk/gone" 50000000
  sleep 600 3< "$disk/gone" &
  holder=$!
  until_is sleep cat "/proc/$holder/comm"
  rm "$disk/gone"
  sync -f "$disk"
  answer=$(ask --since last)
  is "the growth" "$(jq .grew.bytes <<< "$answer")" 0
  near "the deleted file" "$(jq .account.deleted <<< "$answer")" 50000000 200000
  is "its program" "$(jq -c '.account.open[0] | [.program, .process]' <<< "$answer")" "[\"sleep\",$holder]"
  near "what is in no file" "$(jq .account.rest <<< "$answer")" "$(jq .account.rest_then <<< "$answer")" 5000000
  kill "$holder"
  wait "$holder" 2> /dev/null || true
  holder=

  if [ "$kind" = btrfs ]; then
    btrfs subvolume create "$disk/volume" > /dev/null
    random "$disk/volume/file" 3000000
    btrfs subvolume snapshot -r "$disk" "$disk/picture" > /dev/null
    answer=$(ask --since last)
    is "the list of volumes" "$(jq -c '[.same_disk[].path]' <<< "$answer")" "[\"$disk/picture\",\"$disk/volume\"]"
  fi
  rm -r "$XDG_STATE_HOME"
  umount "$disk"
  rm "$image"
  echo "$kind: fine"
done

kind="a full disk"
truncate -s 5M "$work/tiny"
mkfs.ext4 -q -F "$work/tiny"
mount -o loop "$work/tiny" "$work/small"
export XDG_STATE_HOME=$work/small
for number in $(seq 3000); do mkdir "$disk/$number"; done
"$program" --quiet "$disk"
for full in "$(($(df --block-size=1 --output=avail "$work/small" | tail -1) - 100000))" 9000000; do
  random "$work/small/fill" "$full" 2> /dev/null || true
  code=0
  "$program" --since last "$disk" > "$work/answer" 2> "$work/errors" || code=$?
  is "the exit code" "$code" 3
  grep -q '^Grew, ' "$work/answer" || fail "there is no answer"
  grep -q 'the snapshot was not saved: only .* is free, and a snapshot takes ' "$work/errors" || fail "nothing is said: $(cat "$work/errors")"
  is "the number of snapshots" "$(find "$work/small/diskgrew" -type f | wc -l)" 1
done
echo "$kind: fine"

kind="a directory of somebody else"
export XDG_STATE_HOME=$work/others
mkdir -p "$XDG_STATE_HOME/diskgrew"
chown 12345 "$XDG_STATE_HOME/diskgrew"
code=0
"$program" --quiet "$disk" 2> "$work/errors" || code=$?
is "the exit code" "$code" 3
grep -q 'belongs to another user' "$work/errors" || fail "nothing is said: $(cat "$work/errors")"
is "the number of snapshots" "$(find "$XDG_STATE_HOME" -type f | wc -l)" 0
echo "$kind: fine"

[ "${2:-}" = --root ] || exit 0
umount "$work/small"
export XDG_STATE_HOME=$work/state
kind="the whole disk"
docker rm --force diskgrew-image > /dev/null 2>&1 || true
docker run --name diskgrew-image debian:stable-slim sh -c 'head -c 20000000 /dev/urandom > /of-image'
docker commit diskgrew-image diskgrew-image > /dev/null
docker rm diskgrew-image > /dev/null
container=$(docker run --detach diskgrew-image sh -c 'head -c 30000000 /dev/urandom > /large; exec 3>> /large 4< /of-image; rm /large /of-image; exec sleep 600')
until_is sleep docker exec "$container" cat /proc/1/comm
sync -f /
time "$program" --rows 15 /
answer=$("$program" --json --since last --no-save / || true)
jq '{disk, unreadable, other_disks, account: (.account | del(.open))}' <<< "$answer"
near "the deleted file in a container" "$(jq '[.account.open[] | select(.program == "sleep") | .bytes] | add' <<< "$answer")" 30000000 200000
is "the path" "$(jq -r .path <<< "$answer")" /
near "the sum" "$(jq .account.files <<< "$answer")" "$(du -sx --block-size=1 / 2> /dev/null | cut -f1)" 50000000
echo "$kind: fine"
