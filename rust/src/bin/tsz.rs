use trzsz::{TszArgs, tsz_main};

fn main() {
    let mut args = TszArgs::parse_args();
    if args.version {
        println!("{}", args.version_line());
        std::process::exit(0);
    }
    args.base.normalize();
    std::process::exit(tsz_main(args));
}
