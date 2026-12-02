use std::process::ExitCode;

use trzsz::{TszArgs, exit_code, tsz_main};

fn main() -> ExitCode {
    let mut args = TszArgs::parse_args();
    if args.version {
        println!("{}", args.version_line());
        return ExitCode::SUCCESS;
    }
    args.base.normalize();
    // See `bin/trz.rs`: no `std::process::exit`, so the terminal guards run.
    exit_code(tsz_main(args))
}
