//! Command line arguments, mirroring the Go `baseArgs` / `trzArgs` / `tszArgs` / `trzszArgs`.

use std::fmt;
use std::str::FromStr;

use clap::{Args, Parser};

use crate::version::version_line;

/// `-c` compress type, mirrors Go `compressType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Compress {
    #[default]
    Auto,
    Yes,
    No,
}

impl FromStr for Compress {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "auto" => Ok(Compress::Auto),
            "yes" => Ok(Compress::Yes),
            "no" => Ok(Compress::No),
            _ => Err(format!("invalid compress type {}", s.trim().to_lowercase())),
        }
    }
}

/// `-B` buffer size, mirrors Go `bufferSize` parsing (`trzsz/comm.go:127-160`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufSize(pub i64);

impl BufSize {
    pub const MIN: i64 = 1024;
    pub const MAX: i64 = 1024 * 1024 * 1024;
    pub const DEFAULT: i64 = 10 * 1024 * 1024;
}

impl Default for BufSize {
    fn default() -> Self {
        BufSize(Self::DEFAULT)
    }
}

impl FromStr for BufSize {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Go: `(?i)^(\d+)(b|k|m|g|kb|mb|gb)?$`
        let digits_len = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let (digits, suffix) = s.split_at(digits_len);
        if digits.is_empty() {
            return Err(format!("invalid size {s}"));
        }
        let multiplier: i64 = match suffix.to_lowercase().as_str() {
            "" | "b" => 1,
            "k" | "kb" => 1024,
            "m" | "mb" => 1024 * 1024,
            "g" | "gb" => 1024 * 1024 * 1024,
            _ => return Err(format!("invalid size {s}")),
        };
        let value = digits
            .parse::<i64>()
            .map_err(|_| format!("invalid size {s}"))?;
        let Some(size) = value.checked_mul(multiplier) else {
            return Err("greater than 1G".to_string());
        };
        if size < Self::MIN {
            return Err("less than 1K".to_string());
        }
        if size > Self::MAX {
            return Err("greater than 1G".to_string());
        }
        Ok(BufSize(size))
    }
}

impl fmt::Display for BufSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Shared flags of `trz` and `tsz`, mirrors Go `baseArgs` (`trzsz/comm.go:112-123`).
#[derive(Args, Debug, Clone, Default)]
pub struct BaseArgs {
    /// quiet (hide progress bar)
    #[arg(short = 'q')]
    pub quiet: bool,

    /// yes, overwrite existing file(s)
    #[arg(short = 'y')]
    pub overwrite: bool,

    /// binary transfer mode, faster for binary files
    #[arg(short = 'b')]
    pub binary: bool,

    /// escape all known control characters
    #[arg(short = 'e')]
    pub escape: bool,

    /// transfer directories and files
    #[arg(short = 'd')]
    pub directory: bool,

    /// transfer directories and files, same as -d
    #[arg(short = 'r')]
    pub recursive: bool,

    /// fork to transfer in background (implies -q)
    #[arg(short = 'f')]
    pub fork: bool,

    /// max buffer chunk size (1K<=N<=1G). (default: 10M)
    #[arg(short = 'B', value_name = "N", default_value = "10M")]
    pub bufsize: BufSize,

    /// timeout ( N seconds ) for each buffer chunk.
    /// N <= 0 means never timeout. (default: 20)
    #[arg(
        short = 't',
        value_name = "N",
        default_value_t = 20,
        allow_hyphen_values = true
    )]
    pub timeout: i32,

    /// compress type (default: auto)
    #[arg(short = 'c', value_name = "yes/no/auto", default_value = "auto")]
    pub compress: Compress,
}

impl BaseArgs {
    /// `-r` implies `-d`.
    pub fn normalize(&mut self) {
        if self.recursive {
            self.directory = true;
        }
    }
}

/// `trz` arguments, mirrors Go `trzArgs` (`trzsz/trz.go:46-49`).
#[derive(Parser, Debug, Clone)]
#[command(
    name = "trz",
    about = "Receive file(s), similar to rz and compatible with tmux."
)]
pub struct TrzArgs {
    #[command(flatten)]
    pub base: BaseArgs,

    /// show version number and exit
    #[arg(short = 'v', long = "version")]
    pub version: bool,

    /// absolute path of a file or directory on the client
    /// to upload (can be specified multiple times)
    #[arg(short = 'F', long = "file", value_name = "FILE")]
    pub files: Vec<String>,

    /// path to save file(s). (default: current directory)
    #[arg(value_name = "path", default_value = ".")]
    pub path: String,
}

impl TrzArgs {
    /// Parse `std::env::args()`; `-v/--version` is handled by the caller.
    pub fn parse_args() -> Self {
        <Self as Parser>::parse()
    }

    pub fn version_line(&self) -> String {
        version_line("trz")
    }
}

/// `tsz` arguments, mirrors Go `tszArgs` (`trzsz/tsz.go:36-38`).
#[derive(Parser, Debug, Clone)]
#[command(
    name = "tsz",
    about = "Send file(s), similar to sz and compatible with tmux."
)]
pub struct TszArgs {
    #[command(flatten)]
    pub base: BaseArgs,

    /// show version number and exit
    #[arg(short = 'v', long = "version")]
    pub version: bool,

    /// file(s) to be sent
    #[arg(value_name = "files", required_unless_present = "version", num_args = 1..)]
    pub files: Vec<String>,
}

impl TszArgs {
    /// Parse `std::env::args()`; `-v/--version` is handled by the caller.
    pub fn parse_args() -> Self {
        <Self as Parser>::parse()
    }

    pub fn version_line(&self) -> String {
        version_line("tsz")
    }
}

/// Exact usage text of Go `printHelp()` (`trzsz/trzsz.go:53-66`).
pub const TRZSZ_HELP: &str = "\
usage: trzsz [-h] [-v] [-r] [-t] [-d] [-z] command line

Wrapping command line to support trzsz ( trz / tsz ).

positional arguments:
  command line       the original command line

optional arguments:
  -h, --help         show this help message and exit
  -v, --version      show version number and exit
  -r, --relay        run as a trzsz relay server
  -t, --tracelog     eanble trace log for debugging
  -d, --dragfile     enable drag file(s) to upload
  -z, --zmodem       enable zmodem lrzsz (rz / sz)
  -o, --osc52        enable clipboard integration
";

/// `trzsz` arguments, mirrors Go `trzszArgs` (`trzsz/trzsz.go:42-50`).
#[derive(Debug, Clone, Default)]
pub struct TrzszArgs {
    pub help: bool,
    pub version: bool,
    pub relay: bool,
    pub tracelog: bool,
    pub dragfile: bool,
    pub zmodem: bool,
    pub osc52: bool,
    pub name: String,
    pub args: Vec<String>,
}

impl TrzszArgs {
    pub fn version_line(&self) -> String {
        version_line("trzsz")
    }
}

/// Hand-rolled parser, mirrors Go `parseTrzszArgs()` (`trzsz/trzsz.go:68-95`).
///
/// `argv[0]` is the program name.
pub fn parse_trzsz_args(argv: &[String]) -> TrzszArgs {
    let mut out = TrzszArgs::default();
    let mut i = 1;
    loop {
        if i >= argv.len() {
            out.help = true;
            return out;
        }
        match argv[i].as_str() {
            "-h" | "--help" => {
                out.help = true;
                return out;
            }
            "-v" | "--version" => {
                out.version = true;
                return out;
            }
            "-r" | "--relay" => out.relay = true,
            "-t" | "--tracelog" => out.tracelog = true,
            "-d" | "--dragfile" => out.dragfile = true,
            "-z" | "--zmodem" => out.zmodem = true,
            "-o" | "--osc52" => out.osc52 = true,
            _ => break,
        }
        i += 1;
    }
    out.name = argv[i].clone();
    out.args = argv[i + 1..].to_vec();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(s: &str) -> Result<i64, String> {
        BufSize::from_str(s).map(|b| b.0)
    }

    #[test]
    fn bufsize_go_parity() {
        assert_eq!(size("10M"), Ok(10 * 1024 * 1024));
        assert_eq!(size("1K"), Ok(1024));
        assert_eq!(size("1G"), Ok(1024 * 1024 * 1024));
        assert_eq!(size("2mb"), Ok(2 * 1024 * 1024));
        assert_eq!(size("512b"), Err("less than 1K".to_string()));
        assert_eq!(size("1024"), Ok(1024));
        assert_eq!(size("2G"), Err("greater than 1G".to_string()));
        assert_eq!(size(""), Err("invalid size ".to_string()));
        assert_eq!(size("1T"), Err("invalid size 1T".to_string()));
        assert_eq!(size("10 M"), Err("invalid size 10 M".to_string()));
        assert_eq!(size("1.5M"), Err("invalid size 1.5M".to_string()));
    }

    #[test]
    fn compress_go_parity() {
        assert_eq!("auto".parse::<Compress>(), Ok(Compress::Auto));
        assert_eq!(" YES ".parse::<Compress>(), Ok(Compress::Yes));
        assert_eq!("No".parse::<Compress>(), Ok(Compress::No));
        assert!("maybe".parse::<Compress>().is_err());
    }

    #[test]
    fn clap_flags_and_defaults() {
        let args =
            TrzArgs::try_parse_from(["trz", "-r", "-B", "1M", "-t", "-5", "-c", "yes", "dest"])
                .unwrap();
        let mut base = args.base;
        assert!(base.recursive);
        assert!(!base.directory);
        base.normalize();
        assert!(base.directory);
        assert_eq!(base.bufsize.0, 1024 * 1024);
        assert_eq!(base.timeout, -5);
        assert_eq!(base.compress, Compress::Yes);
        assert_eq!(args.path, "dest");

        let args = TrzArgs::try_parse_from(["trz"]).unwrap();
        assert_eq!(args.base.bufsize.0, BufSize::DEFAULT);
        assert_eq!(args.base.timeout, 20);
        assert_eq!(args.base.compress, Compress::Auto);
        assert_eq!(args.path, ".");
    }

    #[test]
    fn clap_rejects_invalid_arguments() {
        assert!(TrzArgs::try_parse_from(["trz", "-B", "512"]).is_err());
        assert!(TrzArgs::try_parse_from(["trz", "-B", "2G"]).is_err());
        assert!(TrzArgs::try_parse_from(["trz", "-c", "maybe"]).is_err());
        assert!(TszArgs::try_parse_from(["tsz"]).is_err());
        assert!(TszArgs::try_parse_from(["tsz", "--version"]).is_ok());
    }

    #[test]
    fn trzsz_manual_parser() {
        let argv: Vec<String> = ["trzsz", "-r", "-o", "ssh", "-p", "22"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let args = parse_trzsz_args(&argv);
        assert!(args.relay && args.osc52);
        assert_eq!(args.name, "ssh");
        assert_eq!(args.args, ["-p", "22"]);

        let argv: Vec<String> = ["trzsz", "-h"].iter().map(|s| s.to_string()).collect();
        assert!(parse_trzsz_args(&argv).help);

        let argv: Vec<String> = ["trzsz"].iter().map(|s| s.to_string()).collect();
        assert!(parse_trzsz_args(&argv).help);
    }
}
