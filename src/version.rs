//! Version constant, comes from `Cargo.toml` (reported in the same shape as the
//! other trzsz implementations).

/// The crate version, e.g. `1.2.1`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `<tool> (trzsz) rs <VERSION>`
pub fn version_line(tool: &str) -> String {
    format!("{tool} (trzsz) rs {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_matches_the_expected_layout() {
        for tool in ["trz", "tsz", "trzsz"] {
            assert_eq!(version_line(tool), format!("{tool} (trzsz) rs {VERSION}"));
        }
        // Shape: major.minor.patch, all numeric.
        let parts: Vec<&str> = VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "unexpected version {VERSION}");
        assert!(parts.iter().all(|part| part.parse::<u32>().is_ok()));
    }
}
