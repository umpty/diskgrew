#!/usr/bin/env bash
# Tries the program where its surroundings are difficult: other volumes, mounts
# that do not answer, disks that take the place of another, wrong clocks. Needs
# root on Linux, jq, bindfs, rsync, python3 and the tools for ext4, btrfs and FAT.
# Every case is tried, and the exit code is 1 when one is wrong.
# shellcheck disable=SC2317
set -uo pipefail

program=$(realpath "$1")
work=$(mktemp -d)
a=$work/a
b=$work/b
export XDG_STATE_HOME=$work/state
holder=
named=
wrong=0

clean() {
  [ -z "$holder" ] || { kill -CONT "$holder"; kill "$holder"; } 2> /dev/null
  holder=
  for place in "$a/share" "$a/below" "$a/p" "$a/p/q" "$a/home" "$b" "$a"; do
    while mountpoint -q "$place" 2> /dev/null; do umount "$place" 2> /dev/null || umount -l "$place"; done
  done
  losetup --associated "$work/loop" --output NAME --noheadings 2> /dev/null | xargs -r losetup --detach
  [ -z "$named" ] || rm -r /dev/disk
  named=
  rm -rf "$work"
  mkdir -p "$a" "$b"
}
trap 'clean; rm -r "$work"' EXIT

random() {
  head -c "$2" /dev/urandom > "$1"
}

disk() {
  truncate -s 600M "$work/$1"
  shift
  "$@" > /dev/null 2>&1 || echo "cannot make a disk: $*"
}

ask() {
  timeout 60 "$program" --json --no-save "$@" 2> "$work/errors"
}

# is <what> <the answer> <what it has to be>
is() {
  [ "$2" = "$3" ] || { echo "  $1 is $2 and not $3"; return 1; }
}

least() {
  [ "$2" -ge "$3" ] 2> /dev/null || { echo "  $1 is $2 and not at least $3"; return 1; }
}

an_old_date_after_a_change() {
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$a"
  for name in copied synced; do random "$a/$name" 1000; touch -d 2020-01-01 "$a/$name"; done
  random "$work/new" 50000000
  touch -d 2021-01-01 "$work/new"
  sleep 1.1
  local since
  since=$(date -u +%FT%T.%NZ)
  sleep 1.1
  cp -p "$work/new" "$a/copied"
  rsync -t --inplace "$work/new" "$a/synced"
  sync -f "$a"
  least "what may have grown" "$(ask --since "$since" "$a" | jq '.changed.bytes + (.unclear.bytes // 0)')" 100000000
}

another_volume_of_btrfs() {
  disk one mkfs.btrfs "$work/one"
  mount -o loop "$work/one" "$b"
  btrfs subvolume create "$b/root" > /dev/null
  btrfs subvolume create "$b/home" > /dev/null
  mkdir "$b/root/home"
  umount "$b"
  mount -o loop,subvol=root "$work/one" "$a"
  mount -o loop,subvol=home "$work/one" "$a/home"
  "$program" --quiet "$a" || return 1
  random "$a/home/file" 50000000
  sync -f "$a"
  local answer
  answer=$(ask --since last "$a")
  is "the list of other disks" "$(jq -c .other_disks <<< "$answer")" "[]" &&
    is "the rest of the disk" "$(jq -c '[.same_disk[].path]' <<< "$answer")" "[\"$a/home\"]" &&
    is "the whole disk" "$(jq .disk.whole <<< "$answer")" false &&
    least "what is in no file" "$(jq '.account.rest - .account.rest_then' <<< "$answer")" 45000000 &&
    "$program" --no-save "$a" | grep -q "in no file that was seen: other places on this disk"
}

a_mount_that_does_not_answer() {
  mkdir -p "$a/share" "$work/back"
  echo x > "$work/back/file"
  bindfs -f -o attr_timeout=0,entry_timeout=0 "$work/back" "$a/share" &
  holder=$!
  until mountpoint -q "$a/share"; do sleep 0.1; done
  # A deleted file on it is open too.
  sleep 600 3< "$a/share/file" &
  local reader=$!
  until [ "$(cat "/proc/$reader/comm")" = sleep ]; do sleep 0.1; done
  rm "$a/share/file"
  kill -STOP "$holder"
  timeout 20 "$program" --no-save "$a" > "$work/answer"
  local code=$?
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$b"
  timeout 20 "$program" --no-save "$b" > "$work/whole"
  local whole=$?
  kill -CONT "$holder"
  kill "$reader"
  is "the exit code" "$code" 0 && grep -q "not counted: $a/share" "$work/answer" && is "that of a whole disk" "$whole" 0
}

a_disk_below_a_snapshot() {
  disk one mkfs.ext4 -q -F "$work/one"
  disk two mkfs.ext4 -q -F "$work/two"
  mount -o loop "$work/one" "$a"
  mkdir "$a/below"
  mount -o loop "$work/two" "$a/below"
  "$program" --quiet "$a" || return 1
  local since
  since=$(date -u +%FT%T.%NZ)
  sleep 5
  random "$a/below/file" 30000000
  sync -f "$a/below"
  local answer
  answer=$(ask --since "$since" "$a/below") || { echo "  exit code $?"; return 1; }
  is "the basis" "$(jq -r .basis <<< "$answer")" file_times && least "the growth" "$(jq .new.bytes <<< "$answer")" 30000000
}

# named <directory>
# The names of disks appear a moment after them, when something makes them. In a
# container nothing does, so the one of a disk is made here when it is asked for.
named() {
  if command -v udevadm > /dev/null && [ -d /run/udev ]; then
    udevadm settle --timeout 20
  elif [ $# = 1 ]; then
    [ -n "$named" ] || [ ! -e /dev/disk ] || { echo "  /dev/disk is there, and nothing keeps it"; return 1; }
    named=yes
    local device
    device=$(findmnt --noheadings --output SOURCE "$1")
    rm -rf /dev/disk/by-uuid
    mkdir -p /dev/disk/by-uuid
    ln -s "$device" "/dev/disk/by-uuid/$(blkid -c /dev/null -s UUID -o value "$device")"
  fi
}

# another_disk <command that makes a disk>
another_disk() {
  disk one "$@" "$work/one"
  disk two "$@" "$work/two"
  mount -o loop "$work/one" "$a"
  named
  random "$a/A" 20000000
  "$program" --quiet "$a" 2> "$work/said"
  local code=$?
  umount "$a"
  mount -o loop "$work/two" "$a"
  named
  random "$a/B" 1000
  ask --since last "$a" > "$work/answer" && { echo "  two disks are compared"; return 1; }
  umount "$a"
  mount -o loop "$work/one" "$a"
  named
  # One that has an identifier is known again.
  if [ "$code" = 0 ]; then
    is "the basis" "$(ask --since last "$a" | jq -r .basis)" snapshot
  else
    is "the exit code" "$code" 3 && grep -q "no snapshot was saved: this disk has no identifier" "$work/said"
  fi
}

another_disk_of_fat() { another_disk mkfs.vfat; }
another_disk_without_births() { another_disk mkfs.ext4 -q -F -I 128 -O ^metadata_csum; }

a_disk_that_compresses() {
  disk one mkfs.btrfs "$work/one"
  mount -o loop,compress-force=zstd "$work/one" "$a"
  yes "the same line again and again" | head -c 50000000 > "$a/log"
  sync -f "$a"
  is "whether it compresses" "$(ask "$a" | jq .disk.compresses)" true &&
    "$program" --no-save "$a" | grep -q "because files are compressed or share what they take" &&
    "$program" --no-save "$a" | grep -q "This disk compresses files"
}

a_mount_that_is_hidden() {
  mkdir -p "$a/p/q"
  mount -t tmpfs none "$a/p/q"
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$b"
  mkdir "$b/q"
  random "$b/q/file" 20000000
  umount "$b"
  mount -o loop "$work/one" "$a/p"
  least "the sum" "$(ask "$a/p" | jq .new.bytes)" 20000000
}

deleted_and_only_mapped() {
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$a"
  random "$a/mapped" 30000000
  # The module for memory keeps the file open, so this asks the system itself.
  python3 -c '
import ctypes, os, sys, time
system = ctypes.CDLL(None, use_errno=True)
system.mmap.restype = ctypes.c_void_p
system.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t] + [ctypes.c_int] * 3 + [ctypes.c_long]
file = os.open(sys.argv[1], os.O_RDWR)
memory = system.mmap(None, 1 << 20, 1, 1, file, 0)
assert memory not in (None, ctypes.c_void_p(-1).value)
os.close(file)
os.unlink(sys.argv[1])
open(sys.argv[2], "w").close()
time.sleep(600)' "$a/mapped" "$work/ready" &
  holder=$!
  until [ -e "$work/ready" ]; do sleep 0.1; done
  least "the deleted file" "$(ask "$a" | jq .account.deleted)" 30000000
}

deleted_and_held_by_a_loop_device() {
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$a"
  random "$a/image" 30000128
  local loop
  loop=$(losetup --find --show "$a/image")
  rm "$a/image"
  local answer
  answer=$(ask "$a" | jq -c '.account.unknown | map(.path)')
  losetup --detach "$loop"
  case "$answer" in
    *"$a/image"*) ;;
    *) echo "  the unknown files are $answer"; return 1 ;;
  esac
}

a_birth_in_the_future() {
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$a"
  random "$a/file" 5000000
  umount "$a"
  debugfs -w -R "set_inode_field /file crtime 20350101000000" "$work/one" 2> /dev/null
  mount -o loop "$work/one" "$a"
  local answer
  answer=$(ask --since "$(date -u +%FT%T.%NZ)" "$a")
  is "the number of files from the future" "$(jq .ahead.files <<< "$answer")" 1 &&
    is "the number of new files" "$(jq .new.files <<< "$answer")" 0 &&
    is "that of changed files" "$(jq .changed.files <<< "$answer")" 1
}

deleted_by_a_service_with_its_own_mounts() {
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$a"
  random "$a/log" 30000000
  # Opened outside, as the log of a service is, and then the mounts are parted.
  unshare --mount --propagation private sleep 600 3< "$a/log" &
  holder=$!
  until [ "$(cat "/proc/$holder/comm")" = sleep ]; do sleep 0.1; done
  rm "$a/log"
  local answer
  answer=$(ask "$a")
  least "the deleted file" "$(jq .account.deleted <<< "$answer")" 30000000 &&
    is "its process" "$(jq '.account.open[0].process' <<< "$answer")" "$holder"
}

deleted_on_a_mount_that_nobody_lists() {
  disk one mkfs.ext4 -q -F "$work/one"
  mount -o loop "$work/one" "$a"
  random "$a/log" 30000000
  mount --bind "$a" "$b"
  sleep 600 3< "$b/log" &
  holder=$!
  until [ "$(cat "/proc/$holder/comm")" = sleep ]; do sleep 0.1; done
  umount -l "$b"
  rm "$a/log"
  is "whether every process was asked" "$(ask "$a" | jq .account.all_processes)" false
}

a_volume_of_btrfs_that_is_not_mounted() {
  disk one mkfs.btrfs "$work/one"
  mount -o loop "$work/one" "$b"
  btrfs subvolume create "$b/root" > /dev/null
  btrfs subvolume create "$b/home" > /dev/null
  random "$b/home/file" 50000000
  umount "$b"
  mount -o loop,subvol=root "$work/one" "$a"
  "$program" --no-save "$a" | grep -q "in no file that was seen: other places on this disk" ||
    { echo "  the other volume is not mentioned"; return 1; }
}

another_btrfs_disk_of_the_same_moment() {
  disk one mkfs.btrfs "$work/one"
  cp "$work/one" "$work/two"
  btrfstune -f -u "$work/two" > /dev/null 2>&1 || { echo "  btrfstune failed"; return 1; }
  mount -o loop "$work/one" "$a"
  named "$a"
  random "$a/A" 20000000
  "$program" --quiet "$a" || return 1
  umount "$a"
  mount -o loop "$work/two" "$a"
  named "$a"
  ask --since last "$a" > "$work/answer" && { echo "  two disks are compared"; return 1; }
  umount "$a"
  mount -o loop "$work/one" "$a"
  named "$a"
  is "the basis" "$(ask --since last "$a" | jq -r .basis)" snapshot
}

a_disk_that_was_not_mounted_then() {
  disk one mkfs.ext4 -q -F "$work/one"
  disk two mkfs.ext4 -q -F "$work/two"
  mount -o loop "$work/one" "$a"
  mkdir "$a/below"
  "$program" --quiet "$a" || return 1
  mount -o loop "$work/two" "$a/below"
  local answer
  answer=$(ask --since last "$a")
  is "the exit code" "$?" 0 && is "the mounts" "$(jq -c '[.mounted[].path]' <<< "$answer")" "[\"$a/below\"]"
}

clean
for try in an_old_date_after_a_change another_volume_of_btrfs a_mount_that_does_not_answer \
  a_disk_below_a_snapshot another_disk_of_fat another_disk_without_births a_disk_that_compresses \
  a_mount_that_is_hidden deleted_and_only_mapped deleted_and_held_by_a_loop_device \
  a_birth_in_the_future deleted_by_a_service_with_its_own_mounts \
  deleted_on_a_mount_that_nobody_lists a_volume_of_btrfs_that_is_not_mounted \
  another_btrfs_disk_of_the_same_moment a_disk_that_was_not_mounted_then; do
  if "$try"; then
    echo "$try: fine"
  else
    echo "$try: WRONG"
    wrong=1
  fi
  clean > /dev/null 2>&1
done
exit "$wrong"
