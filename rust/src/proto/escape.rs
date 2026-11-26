//! 1:1 port of `trzsz/escape.go` (lines 38-188).
//!
//! When binary mode is negotiated the peers escape a small set of control
//! characters so that they can travel over a terminal safely. The sentinel byte
//! is 0xEE; the tables are symmetric between escaping and unescaping.

use super::error::TrzszError;

/// Go's `escapeLeaderByte`.
pub const ESCAPE_LEADER_BYTE: u8 = 0xEE;

/// Port of Go `escapeTable`.
#[derive(Debug, Clone)]
pub struct EscapeTable {
    total_count: usize,
    escape_codes: [Option<u8>; 256],
    unescape_codes: [Option<u8>; 256],
}

impl Default for EscapeTable {
    fn default() -> Self {
        Self {
            total_count: 0,
            escape_codes: [None; 256],
            unescape_codes: [None; 256],
        }
    }
}

impl EscapeTable {
    pub fn total_count(&self) -> usize {
        self.total_count
    }
}

/// Port of Go `getEscapeChars`.
pub fn get_escape_chars(escape_all: bool) -> Vec<[u8; 2]> {
    let mut chars: Vec<[u8; 2]> = vec![[ESCAPE_LEADER_BYTE; 2], *b"~1"];
    if escape_all {
        const CHARS: &[u8] = b"\x02\x0d\x10\x11\x13\x18\x1b\x1d\x8d\x90\x91\x93\x9d";
        let mut e = b'A';
        for &c in CHARS {
            chars.push([c, e]);
            e = e.wrapping_add(1);
        }
    }
    chars
}

/// Port of Go `escapeCharsToTable`.
///
/// Go takes JSON values and validates them through an ISO-8859-1 encoder; the
/// Rust port takes the already-encoded byte pairs `[key, escape-code]`, so the
/// shape checks are enforced by the type.
pub fn escape_chars_to_table(escape_chars: &[[u8; 2]]) -> Result<EscapeTable, TrzszError> {
    let mut table = EscapeTable {
        total_count: escape_chars.len(),
        ..EscapeTable::default()
    };
    for &[key, code] in escape_chars {
        table.escape_codes[key as usize] = Some(code);
        table.unescape_codes[code as usize] = Some(key);
    }
    Ok(table)
}

/// Port of Go `escapeData`.
pub fn escape_data(data: &[u8], table: Option<&EscapeTable>) -> Vec<u8> {
    let Some(table) = table else {
        return data.to_vec();
    };
    if table.total_count == 0 {
        return data.to_vec();
    }
    let mut buf = Vec::with_capacity(data.len() * 2);
    for &b in data {
        match table.escape_codes[b as usize] {
            None => buf.push(b),
            Some(code) => {
                buf.push(ESCAPE_LEADER_BYTE);
                buf.push(code);
            }
        }
    }
    buf
}

/// Port of Go `unescapeData`: returns the decoded prefix plus any bytes that
/// belong to the next escape sequence (the caller keeps them for the next read).
pub fn unescape_data(
    data: &[u8],
    table: Option<&EscapeTable>,
) -> Result<(Vec<u8>, Vec<u8>), TrzszError> {
    let Some(table) = table else {
        return Ok((data.to_vec(), Vec::new()));
    };
    if table.total_count == 0 {
        return Ok((data.to_vec(), Vec::new()));
    }

    let mut buf = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == ESCAPE_LEADER_BYTE {
            if i == data.len() - 1 {
                return Ok((buf, data[i..].to_vec()));
            }
            i += 1;
            match table.unescape_codes[data[i] as usize] {
                Some(code) => buf.push(code),
                None => {
                    return Err(TrzszError::simple(format!(
                        "Unknown escape code: {}",
                        data[i]
                    )));
                }
            }
        } else {
            buf.push(data[i]);
        }
        i += 1;
    }
    Ok((buf, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_chars() {
        let chars = get_escape_chars(false);
        assert_eq!(chars, vec![[0xEE, 0xEE], *b"~1"]);
        assert_eq!(get_escape_chars(true).len(), 2 + 13);
        // Go: value = "\u00ee" + "A" (string concatenation), not 0xEE + b'A'.
        assert_eq!(get_escape_chars(true)[2], [0x02, b'A']);
        assert_eq!(get_escape_chars(true)[4], [0x10, b'C']);
    }

    #[test]
    fn round_trip() {
        let table = escape_chars_to_table(&get_escape_chars(true)).unwrap();
        let data: Vec<u8> = (0u8..=255).collect();
        let escaped = escape_data(&data, Some(&table));
        let (decoded, remaining) = unescape_data(&escaped, Some(&table)).unwrap();
        assert_eq!(decoded, data);
        assert!(remaining.is_empty());
    }

    #[test]
    fn unescape_returns_partial_data() {
        let table = escape_chars_to_table(&get_escape_chars(false)).unwrap();
        let (decoded, remaining) = unescape_data(b"abc\xee", Some(&table)).unwrap();
        assert_eq!(decoded, b"abc");
        assert_eq!(remaining, b"\xee");
    }

    #[test]
    fn unknown_escape_code() {
        let table = escape_chars_to_table(&get_escape_chars(false)).unwrap();
        let err = unescape_data(b"\xeeZ", Some(&table)).unwrap_err();
        assert_eq!(err.to_string(), "Unknown escape code: 90");
    }

    #[test]
    fn nil_table_is_identity() {
        assert_eq!(escape_data(b"\x02\xee", None), b"\x02\xee");
        assert_eq!(unescape_data(b"\xee\xee", None).unwrap().0, b"\xee\xee");
    }
}
