<img src=".github/logo.svg" width="72" height="72" alt="">

# diskgrew

Shows what grew on a disk since last week, also on the first run.

Not released yet.

## Install and update

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- diskgrew
```

Windows:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/umpty/install/main/install.ps1))) -Name diskgrew
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/diskgrew` and `brew upgrade`.

## Usage

```sh
diskgrew
```

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)
