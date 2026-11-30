//! Port of Go `TrzszFilter.readTrzszConfig` (`trzsz/filter.go:322`): the
//! `~/.trzsz.conf` file with `Name = Value` lines, `#` comments, case
//! insensitive keys.

use std::path::PathBuf;

/// Values understood by `~/.trzsz.conf`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TrzszConfig {
    /// `AllowedAutoUploadDirs`
    pub allowed_auto_upload_dirs: Option<String>,
    /// `DefaultUploadPath`
    pub default_upload_path: Option<String>,
    /// `DefaultDownloadPath`
    pub default_download_path: Option<String>,
    /// `DragFileUploadCommand`
    pub drag_file_upload_command: Option<String>,
    /// `ProgressColorPair`, two `rrggbb` values separated by a space.
    pub progress_color_pair: Option<String>,
    /// `ZmodemAutoRename`
    pub zmodem_auto_rename: Option<bool>,
}

/// Parse the config file contents; returns the warnings Go prints for invalid
/// values (`warning()` in `comm.go`).
pub fn parse_trzsz_config(text: &str) -> (TrzszConfig, Vec<String>) {
    let mut config = TrzszConfig::default();
    let mut warnings = Vec::new();

    for line in text.lines() {
        let line = match line.find('#') {
            Some(idx) => &line[..idx],
            None => line,
        };
        let Some(idx) = line.find('=') else {
            continue;
        };
        let name = line[..idx].trim().to_lowercase();
        let value = line[idx + 1..].trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        match name.as_str() {
            "allowedautouploaddirs" if config.allowed_auto_upload_dirs.is_none() => {
                if let Err(e) = resolve_dir(value) {
                    warnings.push(format!("AllowedAutoUploadDirs {value:?} is invalid: {e}"));
                } else {
                    config.allowed_auto_upload_dirs = Some(value.to_string());
                }
            }
            "defaultuploadpath" if config.default_upload_path.is_none() => {
                if let Err(e) = resolve_dir(value) {
                    warnings.push(format!("DefaultUploadPath {value:?} is invalid: {e}"));
                } else {
                    config.default_upload_path = Some(value.to_string());
                }
            }
            "defaultdownloadpath" if config.default_download_path.is_none() => {
                if let Err(e) = resolve_dir(value) {
                    warnings.push(format!("DefaultDownloadPath {value:?} is invalid: {e}"));
                } else {
                    config.default_download_path = Some(value.to_string());
                }
            }
            "dragfileuploadcommand" if config.drag_file_upload_command.is_none() => {
                config.drag_file_upload_command = Some(value.to_string());
            }
            "progresscolorpair" if config.progress_color_pair.is_none() => {
                config.progress_color_pair = Some(value.to_string());
            }
            "zmodemautorename" if config.zmodem_auto_rename.is_none() => {
                match value.to_lowercase().as_str() {
                    "on" | "true" | "yes" | "1" => config.zmodem_auto_rename = Some(true),
                    "off" | "false" | "no" | "0" => config.zmodem_auto_rename = Some(false),
                    _ => warnings.push(format!("ZmodemAutoRename {value:?} is invalid")),
                }
            }
            _ => {}
        }
    }
    (config, warnings)
}

/// Port of Go `readTrzszConfig`: read `~/.trzsz.conf` if it exists.
pub fn read_trzsz_config() -> (TrzszConfig, Vec<String>) {
    let Some(path) = config_path() else {
        return (TrzszConfig::default(), Vec::new());
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (TrzszConfig::default(), Vec::new());
    };
    let (config, warnings) = parse_trzsz_config(&text);
    (config, warnings)
}

fn config_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(home.join(".trzsz.conf"))
}

fn resolve_dir(path: &str) -> Result<(), String> {
    let path = crate::proto::source_file::resolve_home_dir(path);
    let dir = PathBuf::from(&path);
    if !dir.is_absolute() {
        return Err(format!("path {path:?} is not an absolute path"));
    }
    if !dir.is_dir() {
        return Err(format!("path {path:?} is not a directory"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keys_comments_and_case() {
        let dir = std::env::temp_dir();
        let dir = dir.to_string_lossy().replace('\\', "/");
        let text = format!(
            "\
# a comment
DefaultUploadPath = {dir}
DefaultDownloadPath={dir}   # trailing comment
ProgressColorPair = ff0000 00ff00
ZmodemAutoRename = on
UnknownKey = ignored
EmptyValue =
NoEqualsSign
"
        );
        let (config, warnings) = parse_trzsz_config(&text);
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(config.default_upload_path.as_deref(), Some(dir.as_str()));
        assert_eq!(config.default_download_path.as_deref(), Some(dir.as_str()));
        assert_eq!(config.progress_color_pair.as_deref(), Some("ff0000 00ff00"));
        assert_eq!(config.zmodem_auto_rename, Some(true));
    }

    #[test]
    fn first_value_wins_and_invalid_paths_warn() {
        // Both candidates must be invalid on every platform, otherwise `/tmp`
        // would be accepted on Unix and the test would assert the wrong thing.
        let text = "\
DefaultDownloadPath = /does/not/exist
DefaultDownloadPath = /also/not/here
ZmodemAutoRename = maybe
";
        let (config, warnings) = parse_trzsz_config(text);
        assert_eq!(config.default_download_path, None);
        assert_eq!(config.zmodem_auto_rename, None);
        assert!(warnings.len() >= 2, "warnings: {warnings:?}");
        assert!(warnings[0].contains("DefaultDownloadPath"));
        assert!(
            warnings.iter().any(|w| w.contains("ZmodemAutoRename")),
            "warnings: {warnings:?}"
        );
    }

    /// The first valid value wins, whichever platform the suite runs on.
    #[test]
    fn first_valid_value_wins() {
        let dir = std::env::temp_dir().to_string_lossy().replace('\\', "/");
        let text = format!("DefaultDownloadPath = {dir}\nDefaultDownloadPath = /also/not/here\n");
        let (config, warnings) = parse_trzsz_config(&text);
        assert_eq!(config.default_download_path.as_deref(), Some(dir.as_str()));
        // Duplicate keys are ignored silently once a value is accepted.
        assert!(
            config.default_download_path.as_deref() != Some("/also/not/here"),
            "the second value must not replace the first: {warnings:?}"
        );
    }
}
