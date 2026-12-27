<img src=".github/logo.svg" width="72" height="72" alt="">

# diskgrew

Shows what grew on a disk since last week, also on the first run.

Not released yet.

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- diskgrew
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/diskgrew` and `brew upgrade`.

## Usage

```sh
sudo "$(command -v diskgrew)"
```

This examines `/` and compares with a week ago. On a disk that is mounted on `/srv`, with a moment of its own, the first run looks like this:

```
$ diskgrew --since "2026-12-27 13:57" /srv
/srv  20.5 GB free of 491.3 GB
Since 2026-12-27 13:57, estimated from the times of the files. A file that was replaced
counts as new, and what was deleted is not known.

New files, 52.6 GB
   +39.1 GB  1,204 files  /srv/docker/overlay2
   +12.8 GB      3 files  /srv/home/anna/.cache/models
  +589.2 MB    310 files  /srv/www

Changed files, grew by at most 6.2 GB
  6.2 GB  41 files  /srv/log/journal

Deleted, and still in use by a program, 9.6 GB
  9.6 GB  sleep, process 51148

Used, 470.7 GB
  461.1 GB  in files
    9.6 GB  in deleted files that are in use
    2.1 MB  in no file: snapshots, the file system itself, or not readable
diskgrew: saved a snapshot of 26.2 kB
```

Each run saves a snapshot. A later run compares with the one from around the moment that is asked about, and is exact:

```
$ diskgrew --since last /srv
/srv  14.0 GB free of 491.3 GB, 6.5 GB less than then
Since 2026-12-27 13:57, compared with the snapshot of that moment.

Grew, 29.0 GB
  +22.5 GB                 new  /srv/log/slow.log
   +6.5 GB  357.5 MB -> 6.8 GB  /srv/docker/overlay2/b1
   +4.0 kB                      in other places

Shrank, 12.8 GB
  -12.8 GB  gone  /srv/home/anna/video/tour.mov
   -4.0 kB        in other places

Moved, and not counted
  386.5 GB  /srv/backup
            to /srv/archive/backup

Used, 477.2 GB, +6.5 GB
  477.2 GB  +16.1 GB  in files
       0 B   -9.6 GB  in deleted files that are in use
    2.1 MB      +0 B  in no file: snapshots, the file system itself, or not readable
diskgrew: saved a snapshot of 28.3 kB
```

Nothing else on the disk is changed. As a normal user, `diskgrew` leaves out what you may not read, and says so. More examples:

```sh
diskgrew ~
diskgrew --since 2d /srv
diskgrew --since "2026-12-20 17:30" --rows 30 /var
diskgrew --since last --json /srv
diskgrew list
```

To have a snapshot of every day, add a line like this to the crontab of root, with the full path of the program:

```
0 6 * * * /usr/local/bin/diskgrew --quiet /
```

`diskgrew --help` describes every option, the JSON output, which snapshots are kept, and the exit codes. `diskgrew completions <shell>` prints a completion script and `diskgrew man` the manual page.

### What the numbers mean

- Sizes are what files take on the disk, not how long they are. Units are powers of 1000.
- A file with several names counts once. Other disks below the path are not entered, and named.
- An estimate knows new files from the time of birth that the file system records. A file that only changed is counted apart, because nobody can tell by how much it grew. So is a file that seems to have only a new name, owner or permissions: `cp -p` and `rsync -t` put an old date back after they wrote, and nothing tells the two apart.
- An estimate of a directory does not know what was moved into it from elsewhere on the disk. It says so. A comparison with a snapshot does.
- For a whole disk, the last part of the answer explains what is used: what is in files, what is in deleted files that a program still has open or in memory, and what is in no file that was seen. That can be snapshots, the file system itself, what could not be read, files below a mount that hides them, and on macOS deleted files that are only in memory. Growth there is named instead of missing.
- On btrfs the used space is that of all volumes together, and only the one you name is read. The others that are mounted are named. Run `diskgrew` on each of them, or on the mounted top of the disk.
- btrfs tells the size of files from before their compression. The answer says so when the disk is mounted that way.
- Copies on APFS, btrfs and XFS can share what they take, and each counts in full. On APFS the answer says how much of the new and changed files is shared. On the others it only shows in the last part, as less than nothing.
- A snapshot is only used when it is certainly of the same disk, by the identifier of the disk or the time of birth of its root. On a disk with neither, such as a FAT disk on a system without udev, no snapshot is saved.
- A disk that is mounted below the path is never asked for anything, so a network share that does not answer holds nothing up. On macOS that means that deleted files in use are not looked for while a share is mounted, and the answer says so.
- A directory that could not be read, then or now, counts for nothing and is named. The exit code is then 3. On macOS that happens with mail, photos and more until the terminal has Full Disk Access in the settings of the system, also with `sudo`.

### Speed

On a worker of GitHub with 4 processors, 1,000,000 files in 50,000 directories take 0.8 seconds when the system has them in memory, with 23 MB of memory. The snapshot is 0.8 MB. On a macOS worker 200,000 files take 1.1 seconds. When nothing is in memory the disk decides: the 64 GB of files of that worker took a minute and a half the first time, and the 218 GB of a macOS worker just under a minute.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
