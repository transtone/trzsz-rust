//! Port of `trzsz/pipeline.go` and the V3 file name exchange of `trzsz/append.go`.

use std::io::Read;
use std::path::Path;
use std::time::Instant;

use base64::Engine;
use md5::{Digest, Md5};

use super::archive::{ArchiveReader, RecvTarget, SendSource};
use super::error::TrzszError;
use super::escape::{escape_data, unescape_data};
use super::source_file::TargetFile;
use super::transfer::{PROTOCOL_VERSION3, Transfer};

const CHUNK_SIZE: usize = 32 * 1024;
const COMPRESS_YES: i32 = 1;
const COMPRESS_NO: i32 = 2;

impl Transfer {
    /// Port of Go `isCompressFixed`.
    pub fn is_compress_fixed(&self, size: i64) -> (bool, bool) {
        if self.config.protocol < PROTOCOL_VERSION3 {
            return (true, !self.config.binary);
        }
        if self.config.compress == COMPRESS_YES {
            return (true, true);
        }
        if self.config.compress == COMPRESS_NO {
            return (true, false);
        }
        if size < 512 {
            return (true, false);
        }
        if size < 128 * 1024 {
            return (true, true);
        }
        (false, false)
    }

    /// Port of Go `isCompressionProfitable`.
    fn is_compression_profitable(data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }
        let Ok(compressed) = zstd::encode_all(data, 3) else {
            return false;
        };
        compressed.len() < data.len()
    }

    /// Port of Go `sendCompressFlag`.
    fn send_compress_flag(&mut self, data: &[u8]) -> Result<bool, TrzszError> {
        let (fixed, compress) = self.is_compress_fixed(data.len() as i64);
        if fixed {
            return Ok(compress);
        }
        let compress = Self::is_compression_profitable(data);
        self.send_line("COMP", if compress { "true" } else { "false" })?;
        Ok(compress)
    }

    /// Port of Go `recvCompressFlag`.
    fn recv_compress_flag(&mut self, size: i64) -> Result<bool, TrzszError> {
        let (fixed, compress) = self.is_compress_fixed(size);
        if fixed {
            return Ok(compress);
        }
        let flag = self.recv_check("COMP", false, self.get_new_timeout())?;
        match flag.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(TrzszError::simple(format!(
                "Unknown compress flag: {other}"
            ))),
        }
    }

    /// Encode one chunk into its wire representation, returning (payload_len, bytes).
    ///
    /// `data` is already escaped in binary mode and already base64 encoded in
    /// text mode, mirroring Go's writer chain (`escapeWriter`/`base64Writer` in
    /// front of `sendDataWriter`).
    fn encode_chunk(&self, data: &[u8]) -> (usize, Vec<u8>) {
        let len = data.len();
        let mut buf = Vec::with_capacity(len + 16);
        if self.config.binary {
            buf.extend_from_slice(format!("#DATA:{len}{}", self.config.newline).as_bytes());
            buf.extend_from_slice(data);
        } else {
            buf.extend_from_slice(b"#DATA:");
            buf.extend_from_slice(data);
            buf.extend_from_slice(self.config.newline.as_bytes());
        }
        (len, buf)
    }

    /// Escape one payload chunk the way Go's `escapeWriter` does (only in
    /// binary mode; base64 output is never escaped).
    fn encode_payload_chunk(&self, data: &[u8]) -> Vec<u8> {
        if self.config.binary {
            escape_data(data, self.config.escape_table.as_ref())
        } else {
            data.to_vec()
        }
    }

    /// Port of Go `pipelineRecvCurrentAck`.
    fn recv_current_ack(&mut self) -> Result<(i64, i64), TrzszError> {
        let resp = self.recv_check("SUCC", false, self.get_new_timeout())?;
        let mut tokens = resp.split('/');
        let (Some(length), Some(step), None) = (tokens.next(), tokens.next(), tokens.next()) else {
            return Err(TrzszError::simple(format!(
                "Response number is not 2 but {}",
                resp.split('/').count()
            )));
        };
        let length = length
            .parse::<i64>()
            .map_err(|e| TrzszError::simple(format!("Parse int from {length} error: {e}")))?;
        let step = step
            .parse::<i64>()
            .map_err(|e| TrzszError::simple(format!("Parse int from {step} error: {e}")))?;
        Ok((length, step))
    }

    /// Port of Go `pipelineRecvFinalAck`.
    fn recv_final_ack(&mut self, size: i64) -> Result<(), TrzszError> {
        loop {
            let resp = self.recv_check("SUCC", false, self.get_new_timeout())?;
            let Ok(step) = resp.parse::<i64>() else {
                continue; // a chunk ack left over from the pipeline
            };
            if step > size {
                return Err(TrzszError::simple(format!(
                    "RecvFinalAck expected step {size} but was {step}"
                )));
            }
            if step == size {
                return Ok(());
            }
        }
    }

    fn send_chunk(&mut self, data: &[u8]) -> Result<(), TrzszError> {
        let (len, buf) = self.encode_chunk(data);
        self.write_all(&buf)?;
        let (ack_len, step) = self.recv_current_ack()?;
        if ack_len != len as i64 {
            return Err(TrzszError::simple(format!(
                "SendData length check [{ack_len}] <> [{len}]"
            )));
        }
        if let Some(progress) = self.progress.as_mut() {
            progress.on_step(step);
        }
        Ok(())
    }

    /// Port of Go `sendFileDataV2`.
    pub fn send_file_data_v2(
        &mut self,
        source: &mut SendSource,
        size: i64,
    ) -> Result<Vec<u8>, TrzszError> {
        let mut data = Vec::with_capacity(size.max(0) as usize);
        source
            .read_to_end(&mut data)
            .map_err(|e| TrzszError::simple(format!("Read file error: {e}")))?;
        if data.len() as i64 != size {
            return Err(TrzszError::simple(format!(
                "EOF but step [{}] <> size [{size}]",
                data.len()
            )));
        }

        let compress = self.send_compress_flag(&data)?;
        let payload = if compress {
            zstd::encode_all(data.as_slice(), 3)
                .map_err(|e| TrzszError::simple(format!("Zstd compress error: {e}")))?
        } else {
            data.clone()
        };

        // In base64 mode the receiver sees one continuous base64 stream spread
        // over all DATA chunks (Go uses a streaming encoder), so the encoding
        // has to happen before the payload is cut into chunks.
        let encoded = if self.config.binary {
            None
        } else {
            Some(base64::engine::general_purpose::STANDARD.encode(&payload))
        };
        let payload = match &encoded {
            Some(text) => text.as_bytes(),
            None => payload.as_slice(),
        };

        let mut hasher = Md5::new();
        hasher.update(&data);

        for chunk in payload.chunks(CHUNK_SIZE) {
            self.check_stop()?;
            let begin = Instant::now();
            let escaped = self.encode_payload_chunk(chunk);
            self.send_chunk(&escaped)?;
            self.set_last_chunk_time(begin.elapsed());
        }
        self.send_chunk(&[])?;
        self.recv_final_ack(size)?;
        Ok(hasher.finalize().to_vec())
    }

    /// Port of Go `recvFileDataV2`.
    pub fn recv_file_data_v2(
        &mut self,
        target: &mut RecvTarget,
        size: i64,
    ) -> Result<Vec<u8>, TrzszError> {
        let compress = self.recv_compress_flag(size)?;
        let mut hasher = Md5::new();

        if compress {
            let mut encoded: Vec<u8> = Vec::new();
            loop {
                let chunk = self.recv_data_chunk()?;
                self.send_chunk_ack(&chunk)?;
                if chunk.data.is_empty() {
                    break;
                }
                encoded.extend_from_slice(&chunk.data);
            }
            let raw = if self.config.binary {
                // The compressed stream is escaped in binary mode; escape codes
                // may be split across chunks, so unescape the whole stream.
                let (buf, remaining) = unescape_data(&encoded, self.config.escape_table.as_ref())?;
                if !remaining.is_empty() {
                    return Err(TrzszError::simple(format!(
                        "Unescape has bytes remaining: {remaining:?}"
                    )));
                }
                buf
            } else {
                // DATA payloads are a plain (streaming) base64 stream, not the
                // zlib + base64 codec used for `MD5`/strings.
                base64::engine::general_purpose::STANDARD
                    .decode(&encoded)
                    .map_err(|e| TrzszError::simple(format!("Base64 decode error: {e}")))?
            };
            let decoded = zstd::decode_all(raw.as_slice())
                .map_err(|e| TrzszError::simple(format!("Zstd decode error: {e}")))?;
            if decoded.len() as i64 != size {
                return Err(TrzszError::simple(format!(
                    "SaveFile expected step {size} but was {}",
                    decoded.len()
                )));
            }
            hasher.update(&decoded);
            target.write_chunk(self, &decoded)?;
            if let Some(progress) = self.progress.as_mut() {
                progress.on_step(size);
            }
            self.send_plain_ack(size)?;
            return Ok(hasher.finalize().to_vec());
        }

        let mut step: i64 = 0;
        let mut leftover: Vec<u8> = Vec::new();
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let chunk = self.recv_data_chunk()?;
            let finished = chunk.data.is_empty();
            if !finished {
                let raw = if self.config.binary {
                    // An escape code may straddle a chunk boundary, keep the
                    // tail around just like Go's `escapeReader`.
                    pending.extend_from_slice(&chunk.data);
                    let (buf, remaining) =
                        unescape_data(&pending, self.config.escape_table.as_ref())?;
                    pending = remaining;
                    buf
                } else {
                    let mut text = std::mem::take(&mut leftover);
                    text.extend_from_slice(&chunk.data);
                    let take = text.len() - text.len() % 4;
                    leftover = text[take..].to_vec();
                    base64::engine::general_purpose::STANDARD
                        .decode(&text[..take])
                        .map_err(|e| TrzszError::simple(format!("Base64 decode error: {e}")))?
                };
                if !raw.is_empty() {
                    hasher.update(&raw);
                    target.write_chunk(self, &raw)?;
                    step += raw.len() as i64;
                    if let Some(progress) = self.progress.as_mut() {
                        progress.on_step(step);
                    }
                }
            }
            self.send_chunk_ack_with_step(&chunk.encoded_len, step)?;
            if finished {
                break;
            }
        }

        if !pending.is_empty() {
            return Err(TrzszError::simple(format!(
                "Unescape has bytes remaining: {pending:?}"
            )));
        }
        if step != size {
            return Err(TrzszError::simple(format!(
                "SaveFile expected step {size} but was {step}"
            )));
        }
        self.send_plain_ack(size)?;
        Ok(hasher.finalize().to_vec())
    }

    fn send_plain_ack(&mut self, step: i64) -> Result<(), TrzszError> {
        self.write_all(format!("#SUCC:{step}{}", self.config.newline).as_bytes())
    }

    fn send_chunk_ack(&mut self, chunk: &RecvChunk) -> Result<(), TrzszError> {
        self.send_chunk_ack_with_step(&chunk.encoded_len, 0)
    }

    fn send_chunk_ack_with_step(&mut self, len: &str, step: i64) -> Result<(), TrzszError> {
        self.write_all(format!("#SUCC:{len}/{step}{}", self.config.newline).as_bytes())
    }

    fn recv_data_chunk(&mut self) -> Result<RecvChunk, TrzszError> {
        let timeout = self.get_new_timeout();
        if self.config.binary {
            let len = self.recv_integer("DATA", false, timeout)?;
            if len == 0 {
                return Ok(RecvChunk {
                    data: Vec::new(),
                    encoded_len: "0".to_string(),
                });
            }
            let data = match self.buffer.read_binary(len as usize, timeout) {
                Ok(data) => data,
                Err(err) => {
                    self.check_stop()?;
                    return Err(err);
                }
            };
            Ok(RecvChunk {
                data,
                encoded_len: len.to_string(),
            })
        } else {
            let data = self.recv_check("DATA", false, timeout)?.into_bytes();
            let encoded_len = data.len().to_string();
            Ok(RecvChunk { data, encoded_len })
        }
    }

    /// Port of Go `sendFileNameV3`.
    pub fn send_file_name_v3(
        &mut self,
        src_file: &super::source_file::SourceFile,
    ) -> Result<(SendSource, String, i64), TrzszError> {
        let source = src_file.marshal()?;
        self.send_string("NAME", &source)?;
        let target = self.recv_string("SUCC", false, self.get_new_timeout())?;
        let tgt_file = TargetFile::unmarshal(&target)?;

        if !src_file.sub_files.is_empty() {
            // A directory travels as an archive: no prefix hash (it is not
            // seekable), the whole stream is sent.
            let reader = ArchiveReader::new(src_file)?;
            let size = reader.size();
            if let Some(progress) = self.progress.as_mut() {
                progress.on_name(&src_file.get_file_name());
            }
            return Ok((SendSource::Archive(reader), tgt_file.name, size));
        }
        if src_file.is_dir {
            return Err(TrzszError::simple(format!(
                "Archive is not a directory: {}",
                src_file.get_file_name()
            )));
        }
        let mut file = std::fs::File::open(&src_file.abs_path).map_err(|e| {
            TrzszError::simple(format!("Open [{}] error: {e}", src_file.abs_path.display()))
        })?;
        let remaining = self.send_prefix_hash(&mut file, src_file.size, tgt_file.size)?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_name(&src_file.get_file_name());
        }
        Ok((SendSource::File(file), tgt_file.name, remaining))
    }

    /// Port of Go `recvFileNameV3`.
    pub fn recv_file_name_v3(
        &mut self,
        path: &Path,
    ) -> Result<(Option<RecvTarget>, String), TrzszError> {
        let json_name = self.recv_string("NAME", false, self.get_new_timeout())?;
        let src_file = super::source_file::SourceFile::unmarshal(&json_name)?;

        if src_file.archive {
            // Directories: create the top level directory and stream the
            // headers + payloads through an archive sink. Its current size is
            // zero, so no prefix hash is exchanged.
            let (target, local_name) = self.create_target(path, &src_file, false)?;
            let tgt_file = TargetFile {
                name: local_name.clone(),
                size: 0,
            };
            self.send_string("SUCC", &tgt_file.marshal()?)?;
            return Ok((target, local_name));
        }

        let local_name = if self.config.overwrite {
            src_file.get_file_name()
        } else {
            super::source_file::get_new_name(path, &src_file.get_file_name())?
        };
        let (file, local_name) = self.create_file(path, &local_name, false, src_file.perm)?;
        let size = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        let tgt_file = TargetFile {
            name: local_name.clone(),
            size,
        };
        self.send_string("SUCC", &tgt_file.marshal()?)?;
        if let Some(progress) = self.progress.as_mut() {
            progress.on_name(&src_file.get_file_name());
        }
        match file {
            Some(mut file) => {
                self.recv_prefix_hash(&mut file, src_file.size, size)?;
                Ok((Some(RecvTarget::File(file)), local_name))
            }
            None => Ok((None, local_name)),
        }
    }
}

struct RecvChunk {
    data: Vec<u8>,
    encoded_len: String,
}
