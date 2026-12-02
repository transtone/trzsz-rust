use std::process::ExitCode;

use trzsz::{TrzArgs, exit_code, trz_main};

fn main() -> ExitCode {
    let mut args = TrzArgs::parse_args();
    if args.version {
        println!("{}", args.version_line());
        return ExitCode::SUCCESS;
    }
    args.base.normalize();
    // Returning instead of `std::process::exit` keeps every guard alive: the
    // terminal hand-back is a `Drop` impl, and skipping it leaves the pty in raw
    // mode for whoever runs next in the pane.
    exit_code(trz_main(args))
}
