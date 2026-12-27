# Contributing

This project follows the [umpty handbook](https://github.com/umpty/handbook). Read `process.md` there before the first change.

```sh
make check
```

runs the lint, tests and audit of CI. `make fmt` formats. A change is ready when `make check` passes.

## Requirements

- Rust through [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`
- make
- `make setup` installs the remaining tools

## Tests on real disks

`tests/disks.sh` makes ext4, XFS and btrfs in files, mounts them and compares the answers with `du`, `df` and `/proc`. `tests/surroundings.sh` tries what goes wrong around the program: other volumes, shares that do not answer, disks that take the place of another, wrong clocks. Both need root on Linux: in a container with `--privileged`, or on a machine that is made for it. `tests/disks-macos.sh` does the same with disk images on macOS. The workflow `disks` runs both and measures the budgets, on macOS only when it is started by hand.

## Deviations

- There is no Windows build, see [docs/brief.md](docs/brief.md#deviations).
- `src/system/calls.rs` holds the only unsafe code: calls of macOS that no library wraps. Its tests run under AddressSanitizer in the workflow `disks`, when it is started by hand for macOS, and not in `make test`: that would take a second toolchain and a scarce worker for every change.
