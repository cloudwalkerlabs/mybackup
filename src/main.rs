//! `backup-manager` executable. See `cli.rs` for commands and settings precedence.

mod cli;
mod engine_tools;

fn main() -> std::process::ExitCode {
    cli::main()
}
