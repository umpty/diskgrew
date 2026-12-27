# Brief

| Field | Value |
|---|---|
| Size | tool |
| Blueprint | [cli.md](https://github.com/umpty/handbook/blob/main/blueprints/cli.md) |
| Stack | rust |
| Owner | ssl |

## Problem

A disk is full today and was not last week. `du` and its many successors tell what is large, which is mostly what was always there. What grew can only be seen next to an older state, and nobody recorded one: people look for a tool on the day the disk is full.

## Users

People who are at home in a terminal and have a disk that fills up: administrators of a server, developers with containers and caches, owners of a Mac with a small disk. They know `df` and `du`.

## Prior art

The tools that were used were built from source on 2026-12-27 and run on one small tree in a Debian container. The tree had an old file that got one byte more, a second hard link to an old file, a sparse file of 5 GB that takes nothing, a renamed directory, a new file of 40 MB and a file of 60 MB that was deleted while a program had it open.

| Tool | Used or read | Gets right | Gets wrong | We take |
|---|---|---|---|---|
| duTime 0.5.15 | Used | Scheduled scans, events for large files, sizes on the disk with an option, names what it could not read | The first run says that there is nothing to compare. The hard link showed as growth of 30 MB and a loss of 30 MB, the renamed directory as growth and loss, and the sparse file as 5 GB unless `--allocated` is given. Nothing about the deleted file. Linux only, meant to run as a service | Large files one by one, the rest per directory |
| diskdrift 0.7.1 | Used | Small records, a drill down | Two snapshots are needed. It counted 5.0 GB for the sparse file, 30 MB for the hard link, and the renamed directory twice. Nothing about the deleted file or the free space | A record per directory |
| gdu 5, ncdu 2 | Used | Fast scans, an export | Show what is large. A comparison takes a second tool and an export from last week | |
| `find -newerBt` | Used | Knows the time of birth on many systems | Debian's refused to on the file system of a container. Lists files, does not add them up, and misses what an archive unpacked with old dates on a Mac | The idea |
| diskwatch, watchdirs | Read | Snapshots and the difference with `df`; watchdirs names deleted files that are still open | Each needs a service or an index from before | The comparison with `df` |

## What makes this one worth using

1. The first run already answers. The time of birth of a file, which most file systems record, tells what is new since last week. On APFS, where programs give new files an old time of birth, the order of the inode numbers tells it. The answer is marked as an estimate, and a file that only changed is counted apart, as "at most".
2. The numbers are those of the disk. Sizes are what files take, a file with several names counts once, and other disks and what could not be read are named. For a whole disk the sum is held against what `df` says is used: deleted files that are still open are named with their program, also in a container, and what is in no file at all has a line of its own.

## Stack

Rust: one binary for people without a toolchain, millions of files on all cores, and little memory on a machine that is in trouble ([stack.md](https://github.com/umpty/handbook/blob/main/stack.md), step 3). Go was ruled out because the calls that matter here (`statx`, `getattrlistbulk`) are outside its standard library.

## Scope

- `diskgrew [path]` shows what grew since a moment, by default a week ago: from the times of the files when nothing was recorded, and compared with a snapshot when there is one.
- Each run saves a snapshot and removes the ones that are no longer needed. `diskgrew list` lists them.
- For a whole disk: what is used, divided over files, deleted files that are open, and the rest.
- Text for people, JSON for programs.

## Non goals

- Deleting or moving anything.
- A service, a schedule of its own, messages, a screen.
- What is large but did not grow.
- Windows, see Deviations.

## Updates

One command installs and updates it on Linux and macOS, with the umpty installer or Homebrew.

Snapshots are stored per user in the state directory of the platform. Each file starts with the version of its format. A version that is newer than the program is left alone and named. When the format changes, the program keeps reading the older ones, because a snapshot cannot be made again. A file of every version is kept with the tests.

## Budgets

| Budget | Target | Measured by |
|---|---|---|
| Start, 99th percentile of 200 runs of `--version` | under 50 ms | `cargo bench` |
| 1,000,000 files, warm cache, on a worker of GitHub with 4 processors | under 5 s | `cargo bench` |
| Resident memory on 1,000,000 files | under 200 MB | `cargo bench` |

`cargo bench` makes 200,000 files. The workflow `disks` asks for 1,000,000 with `BUDGET_FILES`. On 2026-12-27 it measured 1.2 ms, 0.8 s and 23 MB on Linux, and on macOS 10 ms, 1.1 s and 7 MB for 200,000 files.

## Entry points

| Input | Defended against |
|---|---|
| Arguments | Parsed into types before anything is read |
| Directory entries | Symbolic links are never followed below the path. No file is opened. A directory is opened relative to the examined one and checked against the device and inode that were seen, so one that is swapped is left out. Mounts are not entered. Content in the cloud is not downloaded |
| File names | Any bytes. Escaped in text for people, exact in JSON |
| File times | They are set by programs. Each source is only used for what it proves, see Choices |
| Snapshots | Only the owner can read them (mode 0600 in a directory with 0700), because they hold names of files. The header has a checksum and the compression has one for the whole. Every number is checked against its range, lengths are limited, and nothing is reserved before it is read. A damaged one is named by every run whose path it can be of, by the sum in its file name, and not used. The exit code is then 3 |
| `HOME`, `XDG_STATE_HOME` | Relative paths are ignored. Root does not write in a directory of somebody else, which `sudo` can leave in place |
| Other processes | On Linux their links in `/proc`, on macOS the calls of `libproc`. Nothing is opened. A name of a program is escaped. A process that ends in between is skipped, and one of another user is named as not seen |
| The list of mounts | Written by the kernel, read as bytes. A line that makes no sense is skipped |

## Choices

- **What is new.** On Linux the time of birth is set by the kernel, except on file systems that let programs or a server set it (NTFS, NFS, SMB, FUSE): there a file that changed in any way counts as "at most". On macOS a program that sets an old date moves the time of birth back with it, as `tar` and `cp -p` do. APFS numbers its inodes in the order of birth and uses no number twice, and the time of the last status change cannot be set. So every inode up to the highest one that did not change since then is old, and a file above the lowest one with a recent birth is new. What falls between the two counts as changed, "at most".
- **A file that seems to have only a new name, owner or permissions** has a sum of its own, "at most". `cp -p` and `rsync -t --inplace` write into a file and set the old time back, which leaves the same traces.
- **Which disk.** The root of every disk has the same inode, so a snapshot also holds an identifier: of ext4 the one the kernel tells, of other disks the name in `/dev/disk/by-uuid` (for btrfs that of the device it was mounted from), on macOS that of the volume. Without one the time of birth of the root has to be known and equal. Without both, no snapshot is saved, and the exit code is 3.
- **Mounts are known from the list of the kernel** before anything is asked about them, because `stat` on a share that does not answer never returns. Only a mount that lies directly on the scanned one counts, so one that is hidden below another does not.
- **A time that is yet to come** proves that a clock was wrong. Such a file never counts as new, and is named.
- **Deleted files in a container** are on the disk below the layers of the container. A file counts when its process writes to it, because only then is it surely not one of the image, which stays whatever the container deletes.
- **Deleted files on exFAT and FAT under macOS** are not found, because the system goes on saying that they have a name. What they take is then in the line for what is in no file.
- **Every mount below the path is left out**, also a second mount of the same disk, so nothing counts twice.
- **`/` on macOS** is the volume with the files of the users. The volume of the system is sealed and cannot grow.
- **Rows.** The largest place is divided as long as one part explains nearly all of it, or a few parts most of it. Everything that has no row is in the sum of the other places, so the rows always add up to the total.

- **What a snapshot holds.** Every directory, with the sum of its small files, and each file from 1 MB by itself. So a small file that moves alone shows as growth of one directory and loss of another.
- **Moves.** Files and directories are recognised by inode and birth, so what only moved does not count, and neither does a copy of a tree that is made of hard links.
- **Which snapshot.** The closest one to the moment that is asked for, when it is off by at most a quarter of the time since then. The answer always names the moment that was really used. Otherwise an estimate for the asked moment is worth more than an exact answer to another question, and the snapshot that there is, is named.
- **What is kept.** The last three of a path, the last one of each of 30 days, and at most 1 GB in total. A snapshot is not saved when it would take more than a tenth of the free space.
- **A snapshot that could not be saved** gives exit code 3. The answer was given, but a schedule that fills no snapshots has to be noticed.

## Deviations

- **No Windows build.** The size that a file takes and whether it has several names are only certain on Windows after every file is opened, which is slow, and NTFS lets programs set the time of birth. A claim that was not proved on a system is not made there. macOS and Linux are what the prior art leaves open too: diskdrift has a Windows application.
- **Exit code 3** when a part could not be read. The answer is there and it is not complete, which a script has to be able to tell from both success and failure.

## Done

- On the tree of the prior art the first run names the new file only, and the old file as "at most".
- The sum of a tree of new files is that of `du` on ext4, XFS, btrfs, APFS and HFS+ (`tests/disks.sh`, `tests/disks-macos.sh`).
- The sum of all differences is the real one, for random changes (`src/compare/tests.rs`).
- Sixteen cases with difficult surroundings give the right answer (`tests/surroundings.sh`): dates that are put back, volumes of btrfs, compression, a share that does not answer, a disk below a snapshot, disks in the place of another, hidden mounts, deleted files in memory or in a loop device, a birth in the future.
- A snapshot never fills a disk: on one of 5 MB the answer comes, nothing is saved and nothing is left behind.
- 1,000,000 files stay within the budget.
- Every option, exit code and JSON field is documented and tested.
