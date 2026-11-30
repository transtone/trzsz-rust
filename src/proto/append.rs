//! Port of `trzsz/append.go`: the prefix-hash exchange that lets a transfer
//! resume an unfinished file instead of starting over.
//!
//! Wire format (protocol >= 3, `transferConfig.protocol >= 4` skips the extra
//! `SIZE` line):
//!
//! ```text
//! sender                                    receiver
//!   HASH {"step":N,"hash":"<md5 of prefix>"} ->
//!                                     <-      SUCC {"step":N,"match":true}
//!   ...                                       ...
//!   HASH {"over":true}              ->        (seek + truncate to match step)
//! ```

use std::io::{Read, Seek, SeekFrom};

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};

use super::error::TrzszError;
use super::transfer::{PROTOCOL_VERSION, Transfer};

/// Go's `kPrefixHashStep` (10 MiB).
const PREFIX_HASH_STEP: usize = 10 * 1024 * 1024;

/// Port of Go `prefixHash`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrefixHash {
    #[serde(default)]
    pub step: i64,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub over: bool,
}

/// Port of Go `prefixHashAck`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrefixHashAck {
    #[serde(default)]
    pub step: i64,
    #[serde(default, rename = "match")]
    pub matched: bool,
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

impl Transfer {
    /// Port of Go `sendHash`.
    fn send_hash(&mut self, hash: &PrefixHash) -> Result<(), TrzszError> {
        let json = serde_json::to_string(hash).map_err(|e| TrzszError::simple(e.to_string()))?;
        self.send_string("HASH", &json)
    }

    /// Port of Go `recvHash`.
    fn recv_hash(&mut self) -> Result<PrefixHash, TrzszError> {
        let line = self.recv_string("HASH", false, self.get_new_timeout())?;
        serde_json::from_str(&line).map_err(|e| TrzszError::simple(e.to_string()))
    }

    /// Port of Go `sendHashAck`.
    fn send_hash_ack(&mut self, ack: &PrefixHashAck) -> Result<(), TrzszError> {
        let json = serde_json::to_string(ack).map_err(|e| TrzszError::simple(e.to_string()))?;
        self.send_string("SUCC", &json)
    }

    /// Port of Go `recvHashAck`.
    fn recv_hash_ack(&mut self) -> Result<PrefixHashAck, TrzszError> {
        let line = self.recv_string("SUCC", false, self.get_new_timeout())?;
        serde_json::from_str(&line).map_err(|e| TrzszError::simple(e.to_string()))
    }

    /// Port of Go `sendPrefixHash`: returns the number of bytes still to send,
    /// leaving the source file positioned at the first unmatched byte.
    pub fn send_prefix_hash(
        &mut self,
        file: &mut std::fs::File,
        src_size: i64,
        tgt_size: i64,
    ) -> Result<i64, TrzszError> {
        if tgt_size <= 0 {
            return Ok(src_size);
        }
        if self.config().protocol < PROTOCOL_VERSION {
            // Protocol 3 sends the full source size up front.
            self.send_integer("SIZE", src_size)?;
        }

        let size = src_size.min(tgt_size);
        file.seek(SeekFrom::Start(0))
            .map_err(|e| TrzszError::simple(e.to_string()))?;

        let mut hasher = Md5::new();
        let mut buffer = vec![0u8; PREFIX_HASH_STEP];
        let mut step: i64 = 0;
        let mut match_step: i64 = 0;
        let mut matched = true;

        while step < size && matched {
            self.check_stop()?;
            let want = (size - step).min(PREFIX_HASH_STEP as i64) as usize;
            let n = file
                .read(&mut buffer[..want])
                .map_err(|e| TrzszError::simple(e.to_string()))?;
            if n == 0 {
                return Err(TrzszError::simple(format!(
                    "EOF but step [{step}] <> size [{size}]"
                )));
            }
            step += n as i64;
            hasher.update(&buffer[..n]);
            let hash = PrefixHash {
                step,
                hash: hex(&hasher.clone().finalize()),
                over: false,
            };
            self.send_hash(&hash)?;

            let ack = self.recv_hash_ack()?;
            if ack.matched {
                match_step = ack.step;
            } else {
                matched = false;
            }
        }

        // Go always sends the finish marker, even after a mismatch.
        self.send_hash(&PrefixHash {
            step: 0,
            hash: String::new(),
            over: true,
        })?;

        file.seek(SeekFrom::Start(match_step as u64))
            .map_err(|e| TrzszError::simple(e.to_string()))?;
        if let Some(progress) = self.progress.as_mut() {
            progress.set_pre_size(match_step);
        }
        Ok(src_size - match_step)
    }

    /// Port of Go `recvPrefixHash`: truncates the partial file to the matched
    /// prefix and leaves the handle positioned there.
    pub fn recv_prefix_hash(
        &mut self,
        file: &mut std::fs::File,
        src_size: i64,
        tgt_size: i64,
    ) -> Result<(), TrzszError> {
        if tgt_size <= 0 {
            return Ok(());
        }

        let _size = if self.config().protocol < PROTOCOL_VERSION {
            self.recv_integer("SIZE", false, self.get_new_timeout())?
        } else {
            src_size
        };

        let mut hasher = Md5::new();
        let mut match_step: i64 = 0;
        let mut matched = true;
        let mut buffer: Vec<u8> = Vec::new();

        loop {
            let hash = self.recv_hash()?;
            if hash.over {
                break;
            }
            if !matched {
                continue;
            }
            let len = usize::try_from(hash.step - match_step)
                .map_err(|e| TrzszError::simple(e.to_string()))?;
            buffer.resize(len, 0);
            file.read_exact(&mut buffer)
                .map_err(|e| TrzszError::simple(e.to_string()))?;
            hasher.update(&buffer);
            matched = hash.hash == hex(&hasher.clone().finalize());
            if matched {
                match_step = hash.step;
            }
            self.send_hash_ack(&PrefixHashAck {
                step: hash.step,
                matched,
            })?;
        }

        file.seek(SeekFrom::Start(match_step as u64))
            .map_err(|e| TrzszError::simple(e.to_string()))?;
        file.set_len(match_step as u64)
            .map_err(|e| TrzszError::simple(e.to_string()))?;
        if let Some(progress) = self.progress.as_mut() {
            progress.set_pre_size(match_step);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_matches_go_formatting() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
        let empty: [u8; 0] = [];
        assert_eq!(hex(&empty), "");
    }

    #[test]
    fn prefix_hash_json_matches_go() {
        let hash = PrefixHash {
            step: 1024,
            hash: "abcd".to_string(),
            over: false,
        };
        assert_eq!(
            serde_json::to_string(&hash).unwrap(),
            r#"{"step":1024,"hash":"abcd","over":false}"#
        );
        // Go marshals the finish marker with zeroed fields.
        assert_eq!(
            serde_json::to_string(&PrefixHash {
                over: true,
                ..PrefixHash::default()
            })
            .unwrap(),
            r#"{"step":0,"hash":"","over":true}"#
        );
    }

    #[test]
    fn prefix_hash_ack_json_matches_go() {
        let ack = PrefixHashAck {
            step: 42,
            matched: true,
        };
        assert_eq!(
            serde_json::to_string(&ack).unwrap(),
            r#"{"step":42,"match":true}"#
        );
    }
}
