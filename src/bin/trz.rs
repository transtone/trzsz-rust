use trzsz::{TrzArgs, trz_main};

fn main() {
    let mut args = TrzArgs::parse_args();
    if args.version {
        println!("{}", args.version_line());
        std::process::exit(0);
    }
    args.base.normalize();
    std::process::exit(trz_main(args));
}
