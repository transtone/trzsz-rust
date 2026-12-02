use std::process::ExitCode;

use trzsz::cli::{TRZSZ_HELP, parse_trzsz_args};
use trzsz::{exit_code, trzsz_main};

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let args = parse_trzsz_args(&argv);
    if args.help {
        print!("{TRZSZ_HELP}");
        return ExitCode::SUCCESS;
    }
    if args.version {
        println!("{}", args.version_line());
        return ExitCode::SUCCESS;
    }
    // See `bin/trz.rs`: no `std::process::exit`, so the terminal guards run.
    exit_code(trzsz_main(args))
}
