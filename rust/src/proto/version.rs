//! 1:1 port of `trzsz/comm.go` `trzszVersion` (lines 654-682).
//!
//! The version string is part of the transfer trigger (`::TRZSZ:TRANSFER:S:1.2.3`),
//! so parsing and comparison must match Go exactly, including rejecting anything
//! that is not exactly three dot-separated `u32` values.

use std::cmp::Ordering;
use std::fmt;

use super::error::TrzszError;

/// Port of Go `trzszVersion` (`[3]uint32`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrzszVersion(pub [u32; 3]);

impl TrzszVersion {
    pub fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self([major, minor, patch])
    }

    /// Port of Go `parseTrzszVersion`.
    pub fn parse(ver: &str) -> Result<Self, TrzszError> {
        let tokens: Vec<&str> = ver.split('.').collect();
        if tokens.len() != 3 {
            return Err(invalid(ver));
        }
        let mut version = [0u32; 3];
        for (i, token) in tokens.iter().enumerate() {
            version[i] = token.parse::<u32>().map_err(|_| invalid(ver))?;
        }
        Ok(Self(version))
    }

    /// Port of Go `compare`: `Ordering::Less` is Go's `-1`.
    pub fn compare(&self, other: &Self) -> Ordering {
        for i in 0..3 {
            match self.0[i].cmp(&other.0[i]) {
                Ordering::Equal => continue,
                ord => return ord,
            }
        }
        Ordering::Equal
    }
}

fn invalid(ver: &str) -> TrzszError {
    TrzszError::simple(format!("Version [{ver}] invalid"))
}

impl fmt::Display for TrzszVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0[0], self.0[1], self.0[2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(ver: &str, expect: Option<TrzszVersion>) {
        match expect {
            Some(expect) => {
                let v = TrzszVersion::parse(ver).unwrap();
                assert_eq!(v, expect);
                assert_eq!(v.compare(&expect), Ordering::Equal);
            }
            None => assert!(TrzszVersion::parse(ver).is_err(), "{ver} should be invalid"),
        }
    }

    #[test]
    fn parses_valid_versions() {
        check("0.0.0", Some(TrzszVersion([0, 0, 0])));
        check("1.0.0", Some(TrzszVersion([1, 0, 0])));
        check("1.2.0", Some(TrzszVersion([1, 2, 0])));
        check("1.2.3", Some(TrzszVersion([1, 2, 3])));
        check("3.0.0", Some(TrzszVersion([3, 0, 0])));
    }

    #[test]
    fn rejects_invalid_versions() {
        check("1", None);
        check("1.", None);
        check("1.0", None);
        check("1.0.", None);
        check("1.0.a", None);
        check("1.-1.0", None);
        check("0.0.4294967296", None);
    }

    #[test]
    fn compares_like_go() {
        use Ordering::{Greater, Less};
        assert_eq!(
            TrzszVersion([2, 1, 1]).compare(&TrzszVersion([1, 1, 2])),
            Greater
        );
        assert_eq!(
            TrzszVersion([3, 2, 1]).compare(&TrzszVersion([3, 2, 1])),
            Ordering::Equal
        );
        assert_eq!(
            TrzszVersion([1, 1, 1]).compare(&TrzszVersion([1, 2, 0])),
            Less
        );
        assert_eq!(
            TrzszVersion([1, 1, 3]).compare(&TrzszVersion([1, 1, 3])),
            Ordering::Equal
        );
        assert_eq!(
            TrzszVersion([1, 1, 2]).compare(&TrzszVersion([1, 1, 3])),
            Less
        );
        assert_eq!(
            TrzszVersion([1, 1, 4]).compare(&TrzszVersion([1, 1, 3])),
            Greater
        );
        assert_eq!(
            TrzszVersion([0, 2, 100]).compare(&TrzszVersion([1, 1, 0])),
            Less
        );
    }
}
