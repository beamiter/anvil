//! Exercise the native sidebar without a GTK display or an active CLI session.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../src/artifact_uri.rs"]
mod artifact_uri;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../src/codex_preview.rs"]
mod codex_preview;
