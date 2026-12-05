//! WatchDogPro service executable.
//!
//! ```text
//! watchdog_service.exe            started by the Service Control Manager
//! watchdog_service.exe install    register (or update) and start the service
//! watchdog_service.exe uninstall  stop and remove the service
//! watchdog_service.exe start|stop start / stop the installed service
//! watchdog_service.exe run        run the watchdog in this console (debugging)
//! watchdog_service.exe status     print the runtime status as JSON
//! ```

#![cfg_attr(not(windows), allow(dead_code))]

mod supervisor;

#[cfg(windows)]
mod pipe_server;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod winproc;

#[cfg(windows)]
fn main() {
    std::process::exit(service::cli(std::env::args().skip(1).collect()));
}

#[cfg(not(windows))]
fn main() {
    eprintln!("watchdog_service only runs on Windows.");
    std::process::exit(1);
}
