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

It only reads. As a normal user, `diskgrew` leaves out what you may not read, and says so. More examples:

```sh
diskgrew ~
diskgrew --since 2d /srv
diskgrew --since "2026-12-20 17:30" --rows 30 /var
diskgrew --json /srv
```

`diskgrew --help` describes every option, the JSON output and the exit codes. `diskgrew completions <shell>` prints a completion script and `diskgrew man` the manual page.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
