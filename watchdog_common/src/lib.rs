//! Shared types for WatchDogPro: configuration file format, IPC protocol
//! between the panel and the service, well-known paths and secret helpers.

pub mod config;
pub mod ipc;
pub mod paths;
pub mod secret;

pub use config::{AppConfig, ProcessConfig, RunAs};
pub use ipc::{ProcessState, ProcessStatus, Request, Response};

/// Windows service name (also used as the display-name prefix).
pub const SERVICE_NAME: &str = "WatchDogPro";
/// Human readable service name shown in services.msc.
pub const SERVICE_DISPLAY_NAME: &str = "WatchDogPro Process Watchdog";
/// Service description shown in services.msc.
pub const SERVICE_DESCRIPTION: &str =
    "Keeps configured applications running and restarts them when they exit.";
