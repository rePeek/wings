//! Linux inherits the caller's environment; no login shell or UI globals are involved.
use std::ffi::OsString;

/// Capture once when a reproducible child environment is required. Assign this
/// to LaunchOptions::env with clear_env = true; otherwise normal inheritance applies.
pub fn snapshot() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}
