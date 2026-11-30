//! 1:1 port of `trzsz/escape.go` (lines 38-188).
//!
//! When binary mode is negotiated the peers escape a small set of control
//! characters so that they can travel over a terminal safely. The sentinel byte
//! is 0xEE; the tables are symmetric between escaping and unescaping.

use super::error::TrzszError;

/// Go's `escapeLeaderByte`.
pub const ESCAPE_LEADER_BYTE: u8 = 0xEE;

/// Port of Go `escapeTable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscapeTable {
    total_count: usize,
    escape_codes: [Option<u8>; 256],
    unescape_codes: [Option<u8>; 256],
    /// The `[key, escape-code]` pairs in their original order, so that the
    /// table can be marshalled back to the same JSON the Go peer sent.
    pairs: Vec<(u8, u8)>,
}

impl Default for EscapeTable {
    fn default() -> Self {
        Self {
            total_count: 0,
            escape_codes: [None; 256],
            unescape_codes: [None; 256],
            pairs: Vec::new(),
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
        pairs: escape_chars.iter().map(|&[k, c]| (k, c)).collect(),
        ..EscapeTable::default()
    };
    for &[key, code] in escape_chars {
        table.escape_codes[key as usize] = Some(code);
        table.unescape_codes[code as usize] = Some(key);
    }
    Ok(table)
}

/// Encode one escape char pair the way Go's `unicode.MarshalJSON` does:
/// ISO-8859-1 code points as a JSON string (e.g. `"\u00ee1"`).
pub fn escape_pair_to_chars(pair: [u8; 2]) -> [String; 2] {
    [
        char::from(pair[0]).to_string(),
        [char::from(ESCAPE_LEADER_BYTE), char::from(pair[1])]
            .iter()
            .collect(),
    ]
}

/// Port of Go `escapeCharsToTable` when the chars come from JSON.
pub fn escape_chars_from_json(chars: &[Vec<String>]) -> Result<EscapeTable, TrzszError> {
    let mut pairs = Vec::with_capacity(chars.len());
    for pair in chars {
        let invalid = || TrzszError::simple(format!("Escape chars invalid: {pair:?}"));
        if pair.len() != 2 {
            return Err(invalid());
        }
        let key = latin1_bytes(&pair[0]).ok_or_else(invalid)?;
        if key.len() != 1 {
            return Err(invalid());
        }
        let code = latin1_bytes(&pair[1]).ok_or_else(invalid)?;
        if code.len() != 2 || code[0] != ESCAPE_LEADER_BYTE {
            return Err(invalid());
        }
        pairs.push([key[0], code[1]]);
    }
    escape_chars_to_table(&pairs)
}

fn latin1_bytes(s: &str) -> Option<Vec<u8>> {
    s.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect()
}

impl serde::Serialize for EscapeTable {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.pairs.len()))?;
        for pair in &self.pairs {
            seq.serialize_element(&escape_pair_to_chars([pair.0, pair.1]))?;
        }
        seq.end()
    }
}

impl<'de> serde::Deserialize<'de> for EscapeTable {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let chars = Vec::<Vec<String>>::deserialize(deserializer)?;
        escape_chars_from_json(&chars).map_err(serde::de::Error::custom)
    }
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
