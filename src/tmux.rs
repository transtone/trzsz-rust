//! Port of Go `comm.go`'s tmux helpers and `tmuxcc.go`'s mode detection: which
//! tmux mode are we in, and where does the real terminal live.
//!
//! The by-pane stream handling lives in [`crate::tmuxcc`]; this module only
//! answers "am I inside tmux, and in which mode" plus the status-interval
//! fiddling Go does for the progress bar.

use std::process::Command;

/// Port of Go `tmuxModeType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxMode {
    NoTmux,
    /// Plain tmux pane: the progress bar has to write straight to the tty.
    Normal,
    /// `tmux -CC`: everything goes through control mode framing.
    Control,
}

/// Result of Go `checkTmux`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmuxInfo {
    pub mode: TmuxMode,
    /// `#{client_tty}` (empty outside tmux).
    pub client_tty: String,
    /// `#{pane_width}`, `-1` when tmux does not report it.
    pub pane_width: i32,
}

impl TmuxInfo {
    pub fn no_tmux() -> Self {
        Self {
            mode: TmuxMode::NoTmux,
            client_tty: String::new(),
            pane_width: -1,
        }
    }
}

/// Port of Go `checkTmux` up to (but not including) opening the tty: the mode,
/// the tty path and the pane width.
pub fn check_tmux() -> Result<TmuxInfo, String> {
    if std::env::var_os("TMUX").is_none() {
        return Ok(TmuxInfo::no_tmux());
    }

    let output = Command::new("tmux")
        .arg("display-message")
        .arg("-p")
        .arg("#{client_tty}:#{client_control_mode}:#{pane_width}")
        .output()
        .map_err(|e| format!("get tmux output failed: {e}"))?;

    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let tokens: Vec<&str> = text.split(':').collect();
    if tokens.len() != 3 {
        return Err(format!("unexpect tmux output: {text}"));
    }
    let (tmux_tty, control_mode, pane_width) = (tokens[0], tokens[1], tokens[2]);

    let pane_width = if pane_width.is_empty() {
        -1
    } else {
        pane_width
            .parse::<i32>()
            .map_err(|e| format!("parse tmux pane width [{pane_width}] failed: {e}"))?
    };

    // Go falls back to control mode when the tty is not a real file.
    if control_mode == "1" || !tmux_tty.starts_with('/') || !std::path::Path::new(tmux_tty).exists()
    {
        return Ok(TmuxInfo {
            mode: TmuxMode::Control,
            client_tty: tmux_tty.to_string(),
            pane_width,
        });
    }

    Ok(TmuxInfo {
        mode: TmuxMode::Normal,
        client_tty: tmux_tty.to_string(),
        pane_width,
    })
}

/// Port of Go `tmuxRefreshClient`.
pub fn tmux_refresh_client() {
    let _ = Command::new("tmux").arg("refresh-client").status();
}

/// Port of Go `getTmuxStatusInterval`; `15` is tmux's default.
pub fn get_tmux_status_interval() -> String {
    let output = Command::new("tmux")
        .arg("display-message")
        .arg("-p")
        .arg("#{status-interval}")
        .output();
    match output {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if text.is_empty() {
                "15".to_string()
            } else {
                text
            }
        }
        Err(_) => "15".to_string(),
    }
}

/// Port of Go `setTmuxStatusInterval`.
pub fn set_tmux_status_interval(interval: &str) {
    let interval = if interval.is_empty() { "15" } else { interval };
    let _ = Command::new("tmux")
        .args(["setw", "status-interval", interval])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_tmux_reports_no_tmux() {
        // The test harness must not inherit TMUX, otherwise this asserts the
        // wrong thing; Cargo tests do not set it.
        if std::env::var_os("TMUX").is_none() {
            assert_eq!(check_tmux().unwrap(), TmuxInfo::no_tmux());
        }
    }

    #[test]
    fn mode_defaults_are_stable() {
        let info = TmuxInfo::no_tmux();
        assert_eq!(info.mode, TmuxMode::NoTmux);
        assert_eq!(info.pane_width, -1);
    }
}
