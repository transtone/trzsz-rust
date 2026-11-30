use trzsz::cli::{TRZSZ_HELP, parse_trzsz_args};
use trzsz::trzsz_main;

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let args = parse_trzsz_args(&argv);
    if args.help {
        print!("{TRZSZ_HELP}");
        std::process::exit(0);
    }
    if args.version {
        println!("{}", args.version_line());
        std::process::exit(0);
    }
    std::process::exit(trzsz_main(args));
}
