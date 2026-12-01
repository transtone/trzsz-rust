//! Detecting zellij: its panes re-render every byte through a VT parser, so a
//! trzsz protocol stream cannot survive one. The binaries warn instead of
//! failing silently; these tests pin the detection and the message.

use trzsz::app::zellij_warning;

#[test]
fn no_zellij_env_means_no_warning() {
    assert!(zellij_warning(None, None).is_none());
    assert!(zellij_warning(None, Some("session".to_string())).is_none());
}

#[test]
fn zellij_env_produces_a_warning_with_the_session_name() {
    let warning = zellij_warning(Some("0".to_string()), Some("work".to_string()))
        .expect("zellij should be detected");
    assert!(warning.contains("zellij"), "{warning}");
    assert!(warning.contains("session work"), "{warning}");
    assert!(warning.contains("outside zellij"), "{warning}");
}

#[test]
fn the_session_name_is_optional() {
    let warning = zellij_warning(Some("my-session".to_string()), None).expect("detected");
    assert!(warning.contains("session my-session"), "{warning}");

    let warning = zellij_warning(Some("0".to_string()), Some(String::new())).expect("detected");
    assert!(warning.contains("session 0"), "{warning}");
}
