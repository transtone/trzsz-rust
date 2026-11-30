//! Port of `trzsz/pipeline.go` and the V3 file name exchange of `trzsz/append.go`.

use std::io::Write;
use std::path::Path;
use std::time::Instant;

use base64::Engine;
use md5::{Digest, Md5};
use zstd::stream::raw::Operation;

use super::archive::{ArchiveReader, RecvTarget, SendSource};
use super::error::TrzszError;
use super::escape::{escape_data, unescape_data};
use super::source_file::TargetFile;
#[allow(unused_imports)]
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

    /// Port of Go `isCompressionProfitable`: sample up to three 128 KiB blocks
    /// and treat the file as already compressed when two of them do not shrink.
    fn is_compression_profitable(source: &mut SendSource, size: i64) -> Result<bool, TrzszError> {
        const BLOCK: i64 = 128 << 10;
        let Some(file) = source.as_file_mut() else {
            // Go: `if file == nil { return true, nil }` (archives).
            return Ok(true);
        };
        let position =
            std::io::Seek::stream_position(file).map_err(|e| TrzszError::simple(e.to_string()))?;

        let mut compressed_count = 0;
        let probes: Vec<i64> = {
            let mut probes = Vec::new();
            if size >= BLOCK {
                probes.push(position as i64);
            }
            if size >= 2 * BLOCK {
                probes.push(position as i64 + size - BLOCK);
            }
            if size >= 3 * BLOCK {
                probes.push(position as i64 + size / 2 - BLOCK / 2);
            }
            probes
        };

        for probe in probes {
            std::io::Seek::seek(file, std::io::SeekFrom::Start(probe as u64))
                .map_err(|e| TrzszError::simple(e.to_string()))?;
            let mut block = vec![0u8; BLOCK as usize];
            std::io::Read::read_exact(file, &mut block)
                .map_err(|e| TrzszError::simple(e.to_string()))?;
            let compressed = zstd::encode_all(block.as_slice(), 3)
                .map_err(|e| TrzszError::simple(format!("Zstd compress error: {e}")))?;
            if compressed.len() as i64 > BLOCK * 98 / 100 {
                compressed_count += 1;
            }
        }

        std::io::Seek::seek(file, std::io::SeekFrom::Start(position))
            .map_err(|e| TrzszError::simple(e.to_string()))?;
        Ok(compressed_count < 2)
    }

    /// Port of Go `sendCompressFlag`.
    fn send_compress_flag(
        &mut self,
        source: &mut SendSource,
        size: i64,
    ) -> Result<bool, TrzszError> {
        let (fixed, compress) = self.is_compress_fixed(size);
        if fixed {
            return Ok(compress);
        }
        let compress = Self::is_compression_profitable(source, size)?;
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
        let resp = loop {
            self.wait_while_pausing()?;
            let resp = self.recv_check("SUCC", false, self.get_new_timeout())?;
            if resp == "=" {
                // Go `recvCheckV2`: the peer is paused, keep reading.
                continue;
            }
            break resp;
        };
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
        self.check_stop_and_pause("DATA")?;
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
    ///
    /// The payload is streamed in `CHUNK_SIZE` pieces: nothing holds the whole
    /// file in memory. Compression is applied through a streaming zstd encoder
    /// and base64 stays one continuous stream across chunks, exactly like Go's
    /// writer chain.
    pub fn send_file_data_v2(
        &mut self,
        source: &mut SendSource,
        size: i64,
    ) -> Result<Vec<u8>, TrzszError> {
        let compress = self.send_compress_flag(source, size)?;

        let mut hasher = Md5::new();
        let mut base64 = Base64Stream::default();
        let mut encoder = if compress {
            Some(
                zstd::stream::write::Encoder::new(ChunkSink::default(), 3)
                    .map_err(|e| TrzszError::simple(format!("Zstd compress error: {e}")))?,
            )
        } else {
            None
        };

        let mut remaining = size;
        let mut buffer = vec![0u8; CHUNK_SIZE];
        while remaining > 0 {
            self.check_stop()?;
            let want = buffer.len().min(remaining as usize);
            let n = std::io::Read::read(source, &mut buffer[..want])
                .map_err(|e| TrzszError::simple(format!("Read file error: {e}")))?;
            if n == 0 {
                return Err(TrzszError::simple(format!(
                    "EOF but step [{}] <> size [{size}]",
                    size - remaining
                )));
            }
            remaining -= n as i64;
            hasher.update(&buffer[..n]);

            let piece = buffer[..n].to_vec();
            match encoder.as_mut() {
                Some(encoder) => {
                    std::io::Write::write_all(encoder, &piece)
                        .map_err(|e| TrzszError::simple(format!("Zstd compress error: {e}")))?;
                    encoder
                        .flush()
                        .map_err(|e| TrzszError::simple(format!("Zstd compress error: {e}")))?;
                    let produced = encoder.get_mut().take();
                    if !produced.is_empty() {
                        self.send_payload_chunk(&produced, &mut base64)?;
                    }
                }
                None => self.send_payload_chunk(&piece, &mut base64)?,
            }
        }

        if let Some(encoder) = encoder {
            let mut sink = encoder
                .finish()
                .map_err(|e| TrzszError::simple(format!("Zstd compress error: {e}")))?;
            let tail = sink.take();
            if !tail.is_empty() {
                self.send_payload_chunk(&tail, &mut base64)?;
            }
        }
        if let Some(tail) = base64.finish() {
            self.send_chunk(&tail)?;
        }

        self.send_chunk(&[])?;
        self.recv_final_ack(size)?;
        Ok(hasher.finalize().to_vec())
    }

    /// Encode (escape or base64) and send one payload piece.
    fn send_payload_chunk(
        &mut self,
        payload: &[u8],
        base64: &mut Base64Stream,
    ) -> Result<(), TrzszError> {
        let begin = Instant::now();
        if self.config.binary {
            let escaped = self.encode_payload_chunk(payload);
            self.send_chunk(&escaped)?;
        } else {
            let text = base64.encode(payload);
            if !text.is_empty() {
                self.send_chunk(&text)?;
            }
        }
        self.set_last_chunk_time(begin.elapsed());
        Ok(())
    }

    /// Port of Go `recvFileDataV2`.
    pub fn recv_file_data_v2(
        &mut self,
        target: &mut RecvTarget,
        size: i64,
    ) -> Result<Vec<u8>, TrzszError> {
        let compress = self.recv_compress_flag(size)?;
        let mut hasher = Md5::new();
        let mut payload = PayloadDecoder::new(self.config.binary, self.config.escape_table.clone());
        // Go pipes the chunks through a zstd reader; here the raw zstd decoder is
        // fed piece by piece so nothing has to be buffered.
        let mut decode = if compress {
            Some(
                zstd::stream::raw::Decoder::new()
                    .map_err(|e| TrzszError::simple(format!("New zstd reader error: {e}")))?,
            )
        } else {
            None
        };
        let mut out = vec![0u8; 64 * 1024];
        let mut step: i64 = 0;

        loop {
            let chunk = self.recv_data_chunk()?;
            let finished = chunk.data.is_empty();
            if !finished {
                let raw = payload.decode(&chunk.data)?;
                if !raw.is_empty() {
                    match decode.as_mut() {
                        Some(decoder) => {
                            let mut offset = 0;
                            loop {
                                let status =
                                    decoder.run_on_buffers(&raw[offset..], &mut out).map_err(
                                        |e| TrzszError::simple(format!("Zstd decode error: {e}")),
                                    )?;
                                offset += status.bytes_read;
                                if status.bytes_written > 0 {
                                    let produced = &out[..status.bytes_written];
                                    hasher.update(produced);
                                    target.write_chunk(self, produced)?;
                                    step += status.bytes_written as i64;
                                    if let Some(progress) = self.progress.as_mut() {
                                        progress.on_step(step);
                                    }
                                }
                                if status.bytes_written == 0
                                    && (status.bytes_read == 0 || offset >= raw.len())
                                {
                                    break;
                                }
                            }
                        }
                        None => {
                            hasher.update(&raw);
                            target.write_chunk(self, &raw)?;
                            step += raw.len() as i64;
                            if let Some(progress) = self.progress.as_mut() {
                                progress.on_step(step);
                            }
                        }
                    }
                }
            }
            if finished {
                // Drain whatever the decoder still holds.
                if let Some(decoder) = decode.as_mut() {
                    loop {
                        let status = decoder
                            .run_on_buffers(&[], &mut out)
                            .map_err(|e| TrzszError::simple(format!("Zstd decode error: {e}")))?;
                        if status.bytes_written == 0 {
                            break;
                        }
                        let produced = &out[..status.bytes_written];
                        hasher.update(produced);
                        target.write_chunk(self, produced)?;
                        step += status.bytes_written as i64;
                        if let Some(progress) = self.progress.as_mut() {
                            progress.on_step(step);
                        }
                    }
                }
            }
            self.send_chunk_ack_with_step(&chunk.encoded_len, step)?;
            if finished {
                break;
            }
        }

        payload.finish()?;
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

    fn send_chunk_ack_with_step(&mut self, len: &str, step: i64) -> Result<(), TrzszError> {
        self.check_stop_and_pause("SUCC")?;
        self.write_all(format!("#SUCC:{len}/{step}{}", self.config.newline).as_bytes())
    }

    fn recv_data_chunk(&mut self) -> Result<RecvChunk, TrzszError> {
        let timeout = self.get_new_timeout();
        loop {
            self.wait_while_pausing()?;
            if self.config.binary {
                let payload = self.recv_check("DATA", false, timeout)?;
                if payload == "=" {
                    continue;
                }
                let len: i64 = payload.parse().map_err(|e| {
                    TrzszError::simple(format!("Parse int from {payload} error: {e}"))
                })?;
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
                return Ok(RecvChunk {
                    data,
                    encoded_len: len.to_string(),
                });
            }
            let data = self.recv_check("DATA", false, timeout)?.into_bytes();
            if data == b"=" {
                continue;
            }
            let encoded_len = data.len().to_string();
            return Ok(RecvChunk { data, encoded_len });
        }
    }

    /// Port of Go `recvCheckV2`'s pause loop.
    fn wait_while_pausing(&self) -> Result<(), TrzszError> {
        if self.config.protocol < PROTOCOL_VERSION3 {
            return Ok(());
        }
        while self.is_pausing() {
            self.check_stop()?;
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Ok(())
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

/// Collects zstd output so it can be sent as soon as a piece is produced.
#[derive(Default)]
struct ChunkSink(Vec<u8>);

impl ChunkSink {
    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl std::io::Write for ChunkSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Streaming base64 encoder: quanta are emitted as soon as three bytes are
/// available, so the encoded stream stays continuous across chunks.
#[derive(Default)]
struct Base64Stream {
    pending: Vec<u8>,
}

impl Base64Stream {
    fn encode(&mut self, payload: &[u8]) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(payload);
        let take = buf.len() - buf.len() % 3;
        self.pending = buf[take..].to_vec();
        base64::engine::general_purpose::STANDARD
            .encode(&buf[..take])
            .into_bytes()
    }

    fn finish(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        let pending = std::mem::take(&mut self.pending);
        Some(
            base64::engine::general_purpose::STANDARD
                .encode(pending)
                .into_bytes(),
        )
    }
}

/// Streaming payload decoder: Go's `escapeReader` / `base64Reader` in front of
/// the zstd reader. Both may hold a partial unit between chunks.
struct PayloadDecoder {
    binary: bool,
    table: Option<super::escape::EscapeTable>,
    escape_pending: Vec<u8>,
    base64_pending: Vec<u8>,
}

impl PayloadDecoder {
    fn new(binary: bool, table: Option<super::escape::EscapeTable>) -> Self {
        Self {
            binary,
            table,
            escape_pending: Vec::new(),
            base64_pending: Vec::new(),
        }
    }

    fn decode(&mut self, data: &[u8]) -> Result<Vec<u8>, TrzszError> {
        if self.binary {
            let mut buf = std::mem::take(&mut self.escape_pending);
            buf.extend_from_slice(data);
            let (decoded, remaining) = unescape_data(&buf, self.table.as_ref())?;
            self.escape_pending = remaining;
            return Ok(decoded);
        }

        let mut text = std::mem::take(&mut self.base64_pending);
        text.extend_from_slice(data);
        let take = text.len() - text.len() % 4;
        self.base64_pending = text[take..].to_vec();
        if take == 0 {
            return Ok(Vec::new());
        }
        // DATA payloads are a plain (streaming) base64 stream, not the zlib +
        // base64 codec used for `MD5` and strings.
        base64::engine::general_purpose::STANDARD
            .decode(&text[..take])
            .map_err(|e| TrzszError::simple(format!("Base64 decode error: {e}")))
    }

    fn finish(&mut self) -> Result<(), TrzszError> {
        if !self.escape_pending.is_empty() {
            return Err(TrzszError::simple(format!(
                "Unescape has bytes remaining: {:?}",
                self.escape_pending
            )));
        }
        if !self.base64_pending.is_empty() {
            return Err(TrzszError::simple(format!(
                "Base64 has bytes remaining: {:?}",
                self.base64_pending
            )));
        }
        Ok(())
    }
}
