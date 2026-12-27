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

```
/  11.0 GB free of 500.1 GB
Since 2026-12-20 17:02, estimated from the times of the files. A file that was replaced
counts as new, and what was deleted is not known.

New files, 51.2 GB
  +38.2 GB  1,204 files  /var/lib/docker/overlay2
  +12.4 GB      3 files  /home/anna/.cache/models
   +0.6 GB    310 files  in other places

Changed files, grew by at most 6.1 GB
  6.1 GB  41 files  /var/log/journal
```

Each run saves a snapshot, a few megabytes for a million files. A later run compares with the one from that time, and is exact:

```
/  11.0 GB free of 500.1 GB, 40.1 GB less than then
Since 2026-12-20 17:02, compared with the snapshot of that moment.

Grew, 52.1 GB
  +38.2 GB  12.0 GB -> 50.2 GB  /var/lib/docker/overlay2
  +12.4 GB                 new  /home/anna/.cache/models
   +1.5 GB                      in other places

Shrank, 12.0 GB
  -12.0 GB  gone  /home/anna/old

Moved, and not counted
  30.0 GB  /srv/a -> /srv/archive/a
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
- An estimate knows new files from the time of birth that the file system records. A file that only changed is counted apart, because nobody can tell by how much it grew.
- For a whole disk, the last part of the answer explains what is used: what is in files, what is in deleted files that a program still has open, and what is in no file, such as snapshots of the file system. Growth that is in no file is named instead of missing.
- Copies on APFS, btrfs and XFS can share what they take, and each counts in full. On APFS the answer says how much of the new files is shared. On the others it only shows in the last part, as less than nothing.
- A directory that could not be read, then or now, counts for nothing and is named. The exit code is then 3.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
