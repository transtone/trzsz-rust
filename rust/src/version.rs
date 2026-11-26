//! Version constant, must match `kTrzszVersion` in `trzsz/version.go`.

pub const VERSION: &str = "1.2.0";

/// `<tool> (trzsz) rs <VERSION>`
pub fn version_line(tool: &str) -> String {
    format!("{tool} (trzsz) rs {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_matches_go_layout() {
        assert_eq!(version_line("trz"), "trz (trzsz) rs 1.2.0");
        assert_eq!(version_line("tsz"), "tsz (trzsz) rs 1.2.0");
        assert_eq!(version_line("trzsz"), "trzsz (trzsz) rs 1.2.0");
        assert_eq!(VERSION, "1.2.0");
    }
}
