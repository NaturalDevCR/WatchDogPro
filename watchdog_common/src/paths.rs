//! Well-known locations shared by the service and the panel.

use std::path::PathBuf;

/// Root data directory, `%ProgramData%\WatchDogPro`.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("WatchDogPro")
}

/// Path of the JSON configuration file.
pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

/// Directory where the service writes its log files.
pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// Named pipe used by the panel (and CLI) to talk to the service.
pub const PIPE_NAME: &str = r"\\.\pipe\WatchDogPro";
