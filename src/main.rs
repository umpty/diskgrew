#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    diskgrew::cli::main()
}
