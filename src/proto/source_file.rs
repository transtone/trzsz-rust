//! Port of `trzsz/comm.go` file descriptors and path helpers.

use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::error::TrzszError;

/// Port of Go `sourceFile`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceFile {
    #[serde(rename = "path_id")]
    pub path_id: usize,
    #[serde(rename = "path_name")]
    pub rel_path: Vec<String>,
    #[serde(rename = "is_dir")]
    pub is_dir: bool,
    #[serde(rename = "archive")]
    pub archive: bool,
    #[serde(rename = "size")]
    pub size: i64,
    #[serde(rename = "perm")]
    pub perm: Option<u32>,
    #[serde(skip)]
    pub abs_path: PathBuf,
    /// Go `Header`: the encoded header emitted in front of each archived file.
    #[serde(skip)]
    pub header: String,
    /// Go `SubFiles`: the files that make up an archived directory.
    #[serde(skip)]
    pub sub_files: Vec<SourceFile>,
}

impl SourceFile {
    /// Port of Go `getFileName`.
    pub fn get_file_name(&self) -> String {
        self.rel_path.last().cloned().unwrap_or_default()
    }

    /// Port of Go `marshalSourceFile`: `archive` is derived from `sub_files`.
    pub fn marshal(&self) -> Result<String, TrzszError> {
        let mut file = self.clone();
        file.archive = !file.sub_files.is_empty();
        serde_json::to_string(&file).map_err(|e| TrzszError::simple(e.to_string()))
    }

    /// Port of Go `unmarshalSourceFile`.
    pub fn unmarshal(source: &str) -> Result<Self, TrzszError> {
        let file: SourceFile = serde_json::from_str(source)
            .map_err(|e| TrzszError::simple(format!("Invalid source file: {e}")))?;
        if file.rel_path.is_empty() {
            return Err(TrzszError::simple(format!("Invalid source file: {source}")));
        }
        Ok(file)
    }
}

/// Port of Go `targetFile`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TargetFile {
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "size")]
    pub size: i64,
}

impl TargetFile {
    /// Port of Go `marshalTargetFile`.
    pub fn marshal(&self) -> Result<String, TrzszError> {
        serde_json::to_string(self).map_err(|e| TrzszError::simple(e.to_string()))
    }

    /// Port of Go `unmarshalTargetFile`.
    pub fn unmarshal(target: &str) -> Result<Self, TrzszError> {
        let file: TargetFile = serde_json::from_str(target)
            .map_err(|e| TrzszError::simple(format!("Invalid target file: {e}")))?;
        if file.size < 0 {
            return Err(TrzszError::simple(format!("Invalid target file: {target}")));
        }
        Ok(file)
    }
}

#[cfg(unix)]
fn file_perm(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn file_perm(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

fn is_readable(path: &Path) -> bool {
    std::fs::File::open(path).is_ok()
}

fn check_path_readable(
    path_id: usize,
    path: &Path,
    info: &std::fs::Metadata,
    list: &mut Vec<SourceFile>,
    rel_path: Vec<String>,
    visited_dir: &mut Vec<PathBuf>,
) -> Result<(), TrzszError> {
    let perm = file_perm(info);
    if !info.is_dir() {
        if !info.is_file() {
            return Err(TrzszError::simple(format!(
                "Not a regular file: {}",
                path.display()
            )));
        }
        if !is_readable(path) {
            return Err(TrzszError::simple(format!(
                "No permission to read: {}",
                path.display()
            )));
        }
        list.push(SourceFile {
            path_id,
            abs_path: path.to_path_buf(),
            rel_path,
            size: info.len() as i64,
            perm,
            ..Default::default()
        });
        return Ok(());
    }

    let real_path = std::fs::canonicalize(path).map_err(|e| {
        TrzszError::simple(format!("Eval symlinks [{}] error: {e}", path.display()))
    })?;
    if visited_dir.contains(&real_path) {
        return Err(TrzszError::simple(format!(
            "Duplicate link: {}",
            path.display()
        )));
    }
    visited_dir.push(real_path);
    list.push(SourceFile {
        path_id,
        abs_path: path.to_path_buf(),
        rel_path: rel_path.clone(),
        is_dir: true,
        perm,
        ..Default::default()
    });

    let entries = std::fs::read_dir(path)
        .map_err(|e| TrzszError::simple(format!("Open [{}] error: {e}", path.display())))?
        .collect::<Result<Vec<_>, io::Error>>()
        .map_err(|e| TrzszError::simple(format!("Readdir [{}] error: {e}", path.display())))?;

    for entry in entries {
        let p = path.join(entry.file_name());
        let info = std::fs::metadata(&p)
            .map_err(|e| TrzszError::simple(format!("Stat [{}] error: {e}", p.display())))?;
        let mut r = rel_path.clone();
        r.push(entry.file_name().to_string_lossy().into_owned());
        check_path_readable(path_id, &p, &info, list, r, visited_dir)?;
    }
    Ok(())
}

/// Port of Go `checkPathsReadable`.
pub fn check_paths_readable(
    paths: &[String],
    directory: bool,
) -> Result<Vec<SourceFile>, TrzszError> {
    let mut list = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let path = absolute_path(p)?;
        let info = match std::fs::metadata(&path) {
            Ok(info) => info,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(TrzszError::simple(format!(
                    "No such file: {}",
                    path.display()
                )));
            }
            Err(e) => return Err(TrzszError::simple(e.to_string())),
        };
        if !directory && info.is_dir() {
            return Err(TrzszError::simple(format!(
                "Is a directory: {}",
                path.display()
            )));
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        check_path_readable(i, &path, &info, &mut list, vec![name], &mut Vec::new())?;
    }
    Ok(list)
}

/// Port of Go `checkPathWritable`.
pub fn check_path_writable(path: &str) -> Result<(), TrzszError> {
    let path = resolve_home_dir(path);
    let p = PathBuf::from(&path);
    let info = match std::fs::metadata(&p) {
        Ok(info) => info,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(TrzszError::simple(format!("No such directory: {path}")));
        }
        Err(e) => return Err(TrzszError::simple(e.to_string())),
    };
    if !info.is_dir() {
        return Err(TrzszError::simple(format!("Not a directory: {path}")));
    }
    if !is_writable(&p) {
        return Err(TrzszError::simple(format!(
            "No permission to write: {path}"
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn is_writable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL terminated C string.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn is_writable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| !m.permissions().readonly())
        .unwrap_or(false)
}

/// Port of Go `checkDuplicateNames`.
pub fn check_duplicate_names(source_files: &[SourceFile]) -> Result<(), TrzszError> {
    let mut seen = std::collections::HashSet::new();
    for src_file in source_files {
        let p = src_file.rel_path.join(std::path::MAIN_SEPARATOR_STR);
        if !seen.insert(p.clone()) {
            return Err(TrzszError::simple(format!("Duplicate name: {p}")));
        }
    }
    Ok(())
}

/// Port of Go `getNewName`.
pub fn get_new_name(path: &Path, name: &str) -> Result<String, TrzszError> {
    const MAX_NAME_LEN: usize = 255;
    if name.len() > MAX_NAME_LEN {
        return Err(TrzszError::simple(format!("File name too long: {name}")));
    }
    if !path.join(name).exists() {
        return Ok(name.to_string());
    }
    for i in 0..1000 {
        let new_name = format!("{name}.{i}");
        if !path.join(&new_name).exists() {
            return Ok(new_name);
        }
    }
    Err(TrzszError::simple(format!(
        "Fail to assign new file name to {name}"
    )))
}

/// Port of Go `resolveAbsoluteDir`.
pub fn resolve_absolute_dir(path: &str) -> Result<PathBuf, TrzszError> {
    let path = resolve_home_dir(path);
    let p = PathBuf::from(&path);
    if !p.is_absolute() {
        return Err(TrzszError::simple(format!(
            "path {path:?} is not an absolute path"
        )));
    }
    let info = std::fs::metadata(&p)
        .map_err(|e| TrzszError::simple(format!("path {path:?} is invalid: {e}")))?;
    if !info.is_dir() {
        return Err(TrzszError::simple(format!(
            "path {path:?} is not a directory"
        )));
    }
    Ok(p)
}

/// Port of Go `isPathWithinDir`.
pub fn is_path_within_dir(abs_path: &Path, abs_dir: &Path) -> bool {
    match abs_path.strip_prefix(abs_dir) {
        Ok(rel) => rel.as_os_str().is_empty() || !rel.starts_with(Component::ParentDir),
        Err(_) => false,
    }
}

/// Port of Go `formatSavedFiles`.
pub fn format_saved_files(file_names: &[String], dest_path: &str) -> String {
    let mut out = String::from("Saved ");
    out.push_str(&file_names.len().to_string());
    if file_names.len() > 1 {
        out.push_str(" files/directories");
    } else {
        out.push_str(" file/directory");
    }
    if !dest_path.is_empty() {
        out.push_str(" to ");
        out.push_str(dest_path);
    }
    for name in file_names {
        out.push_str("\r\n- ");
        out.push_str(name);
    }
    out
}

/// Port of Go `joinFileNames`.
pub fn join_file_names(header: &str, file_names: &[String]) -> String {
    let mut out = String::from(header);
    for name in file_names {
        out.push_str("\r\n- ");
        out.push_str(name);
    }
    out
}

/// Port of Go `resolveHomeDir`.
pub fn resolve_home_dir(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
        && let Some(home) = home_dir()
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn absolute_path(path: &str) -> Result<PathBuf, TrzszError> {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        return Ok(normalize(&p));
    }
    let cwd = std::env::current_dir().map_err(|e| TrzszError::simple(e.to_string()))?;
    Ok(normalize(&cwd.join(p)))
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
