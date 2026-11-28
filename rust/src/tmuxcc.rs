//! Port of the pure helpers in `trzsz/tmuxcc.go`: tmux control mode (`tmux -CC`)
//! framing, key encoding and octal unescaping.
//!
//! The live integration (writing into a pane, ack matching, `%output` frames)
//! needs a running `tmux -CC` client, so only these building blocks are wired
//! into the progress bar for now.

/// Go's `kMaxLiteralCharacters`.
const MAX_LITERAL_CHARACTERS: usize = 1000;
/// Go's `kMaxHexCharacters` (`len(' C-Space') = 8`).
const MAX_HEX_CHARACTERS: usize = MAX_LITERAL_CHARACTERS / 8;

/// Port of Go `encodeTmuxOutput`: wrap terminal output for tmux control mode.
pub fn encode_tmux_output(prefix: &str, output: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(prefix.len() + output.len() * 4 + 2);
    buf.extend_from_slice(prefix.as_bytes());
    for &b in output {
        if b < b' ' || b == b'\\' || b > b'~' {
            buf.extend_from_slice(format!("\\{b:03o}").as_bytes());
        } else {
            buf.push(b);
        }
    }
    buf.extend_from_slice(b"\r\n");
    buf
}

/// Port of Go `decodeTmuxInput`: turn `send -lt %N ...` / `send -t %N 0x1b ...`
/// commands back into the bytes they represent, also returning the pane id.
pub fn decode_tmux_input(input: &[u8]) -> (Vec<u8>, String) {
    let mut buf = Vec::new();
    let mut pane_id: Option<String> = None;

    let mut start = 0;
    let n = input.len();
    for i in 0..=n {
        if i < n && input[i] != b';' && input[i] != b'\r' {
            continue;
        }

        let cmd = trim(input, start, i);
        start = i + 1;
        if cmd.len() < 13 || !cmd.starts_with(b"send ") {
            if i == n {
                break;
            }
            continue;
        }

        if cmd[5..].starts_with(b"-lt %") {
            let Some(pos) = cmd[10..].iter().position(|&b| b == b' ') else {
                if i == n {
                    break;
                }
                continue;
            };
            if pane_id.is_none() {
                pane_id = Some(String::from_utf8_lossy(&cmd[10..10 + pos]).into_owned());
            }
            buf.extend_from_slice(&cmd[11 + pos..]);
        } else if cmd[5..].starts_with(b"-t %") {
            let Some(pos) = cmd[9..].iter().position(|&b| b == b' ') else {
                if i == n {
                    break;
                }
                continue;
            };
            if pane_id.is_none() {
                pane_id = Some(String::from_utf8_lossy(&cmd[9..9 + pos]).into_owned());
            }
            for hex in cmd[10 + pos..]
                .split(|&b| b == b' ')
                .filter(|f| !f.is_empty())
            {
                if let Some(digits) = hex.strip_prefix(b"0x")
                    && let Ok(value) = u8::from_str_radix(&String::from_utf8_lossy(digits), 16)
                {
                    buf.push(value);
                }
            }
        }

        if i == n {
            break;
        }
    }

    (buf, pane_id.unwrap_or_default())
}

fn trim(buf: &[u8], start: usize, end: usize) -> &[u8] {
    let mut s = start;
    let mut e = end;
    while s < e && buf[s].is_ascii_whitespace() {
        s += 1;
    }
    while e > s && buf[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    &buf[s..e]
}

/// Port of Go `canSendAsLiteralCharacter`.
pub fn can_send_as_literal_character(b: u8) -> bool {
    if !(0x21..0x7f).contains(&b) {
        return false;
    }
    !matches!(b, b'"' | b'#' | b'\'' | b';' | b'\\' | b'{' | b'}')
}

/// Port of Go `convertToHexStrings` (`0x0` becomes `C-Space`).
pub fn convert_to_hex_strings(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 5);
    for (i, &b) in data.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        if b == 0 {
            out.extend_from_slice(b"C-Space");
        } else {
            out.extend_from_slice(format!("0x{b:x}").as_bytes());
        }
    }
    out
}

/// One `send` command produced by `tmuxccWriteAll`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendKeys {
    /// `send -lt` (literal characters) or `send -t` (hex escapes).
    pub literal: bool,
    pub data: Vec<u8>,
}

/// Port of Go `tmuxccWriteAll`: split the payload into literal / hex runs,
/// bounded by tmux's command size limits.
pub fn split_send_keys(data: &[u8]) -> Vec<SendKeys> {
    if data.is_empty() {
        return Vec::new();
    }

    let mut commands = Vec::new();
    let mut start = 0;
    let mut literal = can_send_as_literal_character(data[0]);

    for i in 1..data.len() {
        let current = can_send_as_literal_character(data[i]);

        if literal != current {
            commands.push(SendKeys {
                literal,
                data: data[start..i].to_vec(),
            });
            start = i;
            literal = current;
            continue;
        }

        let current_length = i - start;
        if (literal && current_length >= MAX_LITERAL_CHARACTERS)
            || (!literal && current_length >= MAX_HEX_CHARACTERS)
        {
            commands.push(SendKeys {
                literal,
                data: data[start..i].to_vec(),
            });
            start = i;
        }
    }

    if start < data.len() {
        commands.push(SendKeys {
            literal,
            data: data[start..].to_vec(),
        });
    }
    commands
}

/// Port of Go `tmuxccSendKeys` formatting.
pub fn format_send_keys(pane_id: &str, keys: &SendKeys) -> Vec<u8> {
    let data = if keys.literal {
        keys.data.clone()
    } else {
        convert_to_hex_strings(&keys.data)
    };
    let mut out = Vec::with_capacity(9 + pane_id.len() + data.len());
    out.extend_from_slice(b"send");
    out.extend_from_slice(if keys.literal { b" -lt" } else { b" -t" });
    out.extend_from_slice(pane_id.as_bytes());
    out.extend_from_slice(&data);
    out.push(b'\r');
    out
}

/// Port of Go `tmuxccAddBuffer`: tmux control mode escapes non printable bytes
/// as `\ooo`; control characters are dropped.
pub fn unescape_tmux_output(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let c = data[i];
        if c < b' ' {
            i += 1;
            continue;
        }
        if c == b'\\' {
            if i + 3 >= data.len() {
                break;
            }
            let (a, b, d) = (data[i + 1], data[i + 2], data[i + 3]);
            if !(b'0'..=b'7').contains(&a)
                || !(b'0'..=b'7').contains(&b)
                || !(b'0'..=b'7').contains(&d)
            {
                break;
            }
            out.push((a - b'0') * 64 + (b - b'0') * 8 + (d - b'0'));
            i += 4;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_output_like_go() {
        assert_eq!(
            encode_tmux_output("%output %1 ", b"hi"),
            b"%output %1 hi\r\n"
        );
        assert_eq!(encode_tmux_output("", b"a\x1bb\\c"), b"a\\033b\\134c\r\n");
    }

    #[test]
    fn decodes_send_commands() {
        let input = b"send -lt %3 hello;send -t %3 0x1b 0x5b 0x41\r";
        let (bytes, pane) = decode_tmux_input(input);
        // Go's `decodeTmuxInput` returns the bare pane number, without `%`.
        assert_eq!(pane, "3");
        assert_eq!(bytes, b"hello\x1b[A");
    }

    #[test]
    fn literal_character_rules() {
        assert!(can_send_as_literal_character(b'a'));
        assert!(can_send_as_literal_character(b'~'));
        assert!(can_send_as_literal_character(b'%'));
        for c in [b' ', b'\\', b'"', b'#', b'\'', b';', b'{', b'}', 0x1b, 0x7f] {
            assert!(!can_send_as_literal_character(c), "{c}");
        }
    }

    #[test]
    fn hex_strings_match_go() {
        assert_eq!(
            convert_to_hex_strings(&[0x1b, 0x00, 0x41]),
            b"0x1b C-Space 0x41"
        );
    }

    #[test]
    fn splits_literal_and_hex_runs() {
        // A run switch happens on every character class change, like Go.
        let commands = split_send_keys(b"ab\x1bc");
        assert_eq!(
            commands,
            vec![
                SendKeys {
                    literal: true,
                    data: b"ab".to_vec()
                },
                SendKeys {
                    literal: false,
                    data: b"\x1b".to_vec()
                },
                SendKeys {
                    literal: true,
                    data: b"c".to_vec()
                },
            ]
        );
        // The chunk size limits are honoured.
        let long = vec![b'a'; MAX_LITERAL_CHARACTERS + 5];
        let commands = split_send_keys(&long);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].data.len(), MAX_LITERAL_CHARACTERS);
    }

    #[test]
    fn formats_send_keys() {
        let keys = SendKeys {
            literal: true,
            data: b"hi".to_vec(),
        };
        assert_eq!(format_send_keys("%1 ", &keys), b"send -lt%1 hi\r");
        let keys = SendKeys {
            literal: false,
            data: b"\x1b".to_vec(),
        };
        assert_eq!(format_send_keys("%1 ", &keys), b"send -t%1 0x1b\r");
    }

    #[test]
    fn unescapes_octal_output() {
        assert_eq!(unescape_tmux_output(b"a\\033b\\134c"), b"a\x1bb\\c");
        // control characters are dropped, like Go
        assert_eq!(unescape_tmux_output(b"a\x01b"), b"ab");
        // invalid octal is rejected
        assert_eq!(unescape_tmux_output(b"ok\\09"), b"ok");
    }
}
