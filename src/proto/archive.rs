//! Port of `trzsz/archive.go`: transferring a directory as a stream of
//! `header\n` lines followed by the raw bytes of each file.
//!
//! This is not a real tar archive; the header is `encodeString(JSON sourceFile)`
//! (zlib + base64), exactly like a protocol line payload.

use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;

use super::encoding::{decode_string, encode_string};
use super::error::TrzszError;
use super::source_file::SourceFile;
use super::transfer::{Created, PROTOCOL_VERSION, Transfer};

struct ArchiveEntry {
    header: Vec<u8>,
    path: Option<PathBuf>,
    size: i64,
}

/// Port of Go `archiveSourceFiles`: with protocol >= 4 and no `--overwrite`, all
/// files that came from the same CLI argument are grouped under the first one,
/// which then travels as an archive.
pub fn archive_source_files(
    source_files: &[SourceFile],
    overwrite: bool,
    protocol: i32,
) -> Vec<SourceFile> {
    if overwrite || protocol < PROTOCOL_VERSION || source_files.is_empty() {
        return source_files.to_vec();
    }
    let mut grouped: Vec<SourceFile> = Vec::new();
    for src_file in source_files {
        match grouped.iter_mut().find(|g| g.path_id == src_file.path_id) {
            Some(group) => group.sub_files.push(src_file.clone()),
            None => grouped.push(src_file.clone()),
        }
    }
    grouped
}

/// Port of Go `archiveFileReader`.
pub struct ArchiveReader {
    entries: Vec<ArchiveEntry>,
    idx: usize,
    pending: Vec<u8>,
    file: Option<BufReader<File>>,
    left: i64,
    size: i64,
}

impl ArchiveReader {
    /// Port of Go `newArchiveReader`.
    pub fn new(src_file: &SourceFile) -> Result<Self, TrzszError> {
        let mut entries = Vec::with_capacity(src_file.sub_files.len());
        let mut size: i64 = 0;
        for file in &src_file.sub_files {
            let source = file.marshal()?;
            let header = format!("{}\n", encode_string(&source)).into_bytes();
            size += header.len() as i64;
            if !file.is_dir {
                size += file.size;
            }
            entries.push(ArchiveEntry {
                header,
                path: (!file.is_dir).then(|| file.abs_path.clone()),
                size: if file.is_dir { 0 } else { file.size },
            });
        }
        Ok(Self {
            entries,
            idx: 0,
            pending: Vec::new(),
            file: None,
            left: 0,
            size,
        })
    }

    /// Port of Go `archiveFileReader.getSize`.
    pub fn size(&self) -> i64 {
        self.size
    }
}

impl Read for ArchiveReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if !self.pending.is_empty() {
                let n = out.len().min(self.pending.len());
                out[..n].copy_from_slice(&self.pending[..n]);
                self.pending.drain(..n);
                return Ok(n);
            }
            if self.left > 0 {
                let Some(file) = self.file.as_mut() else {
                    return Err(std::io::Error::other("archive entry has no file"));
                };
                let want = (out.len() as i64).min(self.left) as usize;
                let n = file.read(&mut out[..want])?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!("EOF but left [{}] <> 0", self.left),
                    ));
                }
                self.left -= n as i64;
                if self.left == 0 {
                    self.file = None;
                }
                return Ok(n);
            }
            let Some(entry) = self.entries.get(self.idx) else {
                return Ok(0);
            };
            self.idx += 1;
            self.pending = entry.header.clone();
            self.left = entry.size;
            self.file = match &entry.path {
                Some(path) => Some(BufReader::new(File::open(path)?)),
                None => None,
            };
        }
    }
}

/// Where an incoming file payload is written: a plain file, or an archive that
/// creates files and directories as its headers arrive.
pub enum RecvTarget {
    /// Port of Go `simpleFileWriter`.
    File(File),
    /// Port of Go `archiveFileWriter`.
    Archive {
        dest_path: PathBuf,
        buf: Vec<u8>,
        file: Option<File>,
        left: i64,
    },
}

impl RecvTarget {
    pub fn as_file_mut(&mut self) -> Option<&mut File> {
        match self {
            RecvTarget::File(file) => Some(file),
            RecvTarget::Archive { .. } => None,
        }
    }

    /// Port of Go `archiveFileWriter.Write` (which writes at most one header per
    /// call; here the remainder is processed in the same loop).
    pub fn write_chunk(&mut self, transfer: &mut Transfer, data: &[u8]) -> Result<(), TrzszError> {
        let RecvTarget::Archive {
            dest_path,
            buf,
            file,
            left,
        } = self
        else {
            if let RecvTarget::File(file) = self {
                return file
                    .write_all(data)
                    .map_err(|e| TrzszError::simple(format!("Write file error: {e}")));
            }
            return Ok(());
        };

        let mut offset = 0;
        while offset < data.len() {
            if *left > 0 && file.is_some() {
                let m = (*left).min((data.len() - offset) as i64) as usize;
                let target = file.as_mut().expect("archive file");
                target
                    .write_all(&data[offset..offset + m])
                    .map_err(|e| TrzszError::simple(format!("Write file error: {e}")))?;
                *left -= m as i64;
                offset += m;
                continue;
            }
            let newline = data[offset..].iter().position(|&b| b == b'\n');
            let Some(idx) = newline else {
                buf.extend_from_slice(&data[offset..]);
                return Ok(());
            };
            let mut header = std::mem::take(buf);
            header.extend_from_slice(&data[offset..offset + idx]);
            let json = decode_string(&String::from_utf8_lossy(&header))
                .map_err(|e| TrzszError::simple(format!("Decode archive header error: {e}")))?;
            let src_file = SourceFile::unmarshal(&String::from_utf8_lossy(&json))?;
            match transfer.create_dir_or_file(dest_path, &src_file, true)? {
                Created::File(created) => *file = Some(created),
                Created::Archive { .. } | Created::Dir => *file = None,
            }
            *left = if src_file.is_dir { 0 } else { src_file.size };
            offset += idx + 1;
        }
        Ok(())
    }
}

/// The source of an outgoing file payload.
pub enum SendSource {
    /// Port of Go `simpleFileReader`.
    File(File),
    /// Port of Go `archiveFileReader`.
    Archive(ArchiveReader),
}

impl SendSource {
    pub fn as_file_mut(&mut self) -> Option<&mut File> {
        match self {
            SendSource::File(file) => Some(file),
            SendSource::Archive(_) => None,
        }
    }

    pub fn size(&self) -> i64 {
        match self {
            SendSource::File(file) => file.metadata().map(|m| m.len() as i64).unwrap_or(0),
            SendSource::Archive(reader) => reader.size(),
        }
    }
}

impl Read for SendSource {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        match self {
            SendSource::File(file) => file.read(out),
            SendSource::Archive(reader) => reader.read(out),
        }
    }
}
