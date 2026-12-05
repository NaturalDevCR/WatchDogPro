//! Windows service plumbing, logging and the command line interface.

use crate::pipe_server::PipeServer;
use crate::supervisor::Supervisor;
use crate::winproc::WinOps;
use flexi_logger::{
    Cleanup, Criterion, DeferredNow, Duplicate, FileSpec, Logger, LoggerHandle, Naming, WriteMode,
};
use std::ffi::{OsStr, OsString};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use watchdog_common::ipc::client;
use watchdog_common::{Request, SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME, SERVICE_NAME, paths};
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
WatchDogPro service

Usage: watchdog_service.exe <command>

Commands:
  install     Register (or update) the Windows service and start it
  uninstall   Stop and remove the Windows service
  start       Start the installed service
  stop        Stop the installed service
  status      Print the runtime status reported by the service (JSON)
  run         Run the watchdog in this console (for debugging)

Without a command the program expects to be started by the Service Control
Manager. Configuration: %ProgramData%\\WatchDogPro\\config.json";

pub fn cli(args: Vec<String>) -> i32 {
    let result = match args.first().map(String::as_str) {
        None => {
            return match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
                Ok(()) => 0,
                Err(_) => {
                    eprintln!("{USAGE}");
                    2
                }
            };
        }
        Some("run") => {
            let _logger = init_logger(true);
            let (_tx, rx) = mpsc::channel();
            run_watchdog(rx);
            Ok(())
        }
        Some("install") => install(),
        Some("uninstall") => uninstall(),
        Some("start") => control(true),
        Some("stop") => control(false),
        Some("status") => print_status(),
        Some("-V" | "--version" | "version") => {
            println!("watchdog_service {VERSION}");
            Ok(())
        }
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------- logging

fn log_format(
    w: &mut dyn std::io::Write,
    now: &mut DeferredNow,
    record: &log::Record,
) -> std::io::Result<()> {
    write!(
        w,
        "{} {:<5} {}",
        now.format("%Y-%m-%d %H:%M:%S"),
        record.level(),
        record.args()
    )
}

fn init_logger(console: bool) -> Option<LoggerHandle> {
    let _ = std::fs::create_dir_all(paths::log_dir());
    let logger = Logger::try_with_env_or_str("info")
        .ok()?
        .log_to_file(
            FileSpec::default()
                .directory(paths::log_dir())
                .basename("watchdog"),
        )
        .rotate(
            Criterion::Size(5 * 1024 * 1024),
            Naming::Numbers,
            Cleanup::KeepLogFiles(5),
        )
        .append()
        .format(log_format)
        .write_mode(WriteMode::Direct)
        .duplicate_to_stderr(if console {
            Duplicate::Info
        } else {
            Duplicate::None
        });
    match logger.start() {
        Ok(handle) => Some(handle),
        Err(e) => {
            eprintln!("cannot initialise logging: {e}");
            None
        }
    }
}

// ---------------------------------------------------------------- service

define_windows_service!(ffi_service_main, service_main);

fn service_main(_arguments: Vec<OsString>) {
    let _logger = init_logger(false);
    if let Err(e) = run_service() {
        log::error!("service failed: {e}");
    }
}

fn set_status(
    handle: &service_control_handler::ServiceStatusHandle,
    state: ServiceState,
    accept: ServiceControlAccept,
) -> windows_service::Result<()> {
    handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    })
}

fn run_service() -> windows_service::Result<()> {
    let (tx, rx) = mpsc::channel();
    let handler = move |event| match event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SERVICE_NAME, handler)?;
    set_status(
        &status,
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
    )?;
    secure_data_dir();
    run_watchdog(rx);
    set_status(
        &status,
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
    )
}

/// Main supervision loop; returns when `shutdown` fires or is dropped.
fn run_watchdog(shutdown: Receiver<()>) {
    log::info!("WatchDogPro {VERSION} starting");
    let _ = std::fs::create_dir_all(paths::data_dir());
    let sup = Arc::new(Mutex::new(Supervisor::new(WinOps, paths::config_path())));
    let pipe = match PipeServer::start(sup.clone()) {
        Ok(p) => Some(p),
        Err(e) => {
            log::error!("cannot start control pipe {}: {e}", paths::PIPE_NAME);
            None
        }
    };
    loop {
        let interval = {
            let mut s = sup.lock().unwrap_or_else(|e| e.into_inner());
            s.reload(false);
            s.tick(Instant::now());
            s.interval()
        };
        match shutdown.recv_timeout(interval) {
            Err(RecvTimeoutError::Timeout) => continue,
            _ => break,
        }
    }
    if let Some(p) = pipe {
        p.shutdown();
    }
    // Supervised processes are left running on purpose: they are adopted
    // again when the service starts, so updates do not interrupt them.
    log::info!("WatchDogPro stopped");
}

/// Restricts %ProgramData%\WatchDogPro to SYSTEM/Administrators (full) and
/// Users (read). By default ProgramData lets any user create files, which
/// would let a standard user plant a config.json and run code as SYSTEM.
fn secure_data_dir() {
    let dir = paths::data_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::error!("cannot create {}: {e}", dir.display());
        return;
    }
    let dir_s = dir.to_string_lossy().to_string();
    let children = format!("{dir_s}\\*");
    let steps: [&[&str]; 3] = [
        &[&dir_s, "/setowner", "*S-1-5-32-544", "/T", "/C", "/Q"],
        &[
            &dir_s,
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            "*S-1-5-32-545:(OI)(CI)RX",
            "/C",
            "/Q",
        ],
        &[&children, "/reset", "/T", "/C", "/Q"],
    ];
    for args in steps {
        match Command::new("icacls.exe").args(args).output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => log::warn!(
                "icacls {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => log::warn!("cannot run icacls: {e}"),
        }
    }
}

// ---------------------------------------------------------------- SCM CLI

fn err(e: windows_service::Error) -> String {
    match e {
        windows_service::Error::Winapi(io) => match io.raw_os_error() {
            Some(5) => "access denied: run this command as Administrator".into(),
            _ => io.to_string(),
        },
        other => other.to_string(),
    }
}

fn wait_for(
    service: &windows_service::service::Service,
    wanted: ServiceState,
    timeout: Duration,
) -> Result<(), String> {
    let start = Instant::now();
    loop {
        let state = service.query_status().map_err(err)?.current_state;
        if state == wanted {
            return Ok(());
        }
        if start.elapsed() > timeout {
            return Err(format!("timed out waiting for {wanted:?} (now {state:?})"));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn install() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(err)?;
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: SERVICE_DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec![],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::CHANGE_CONFIG;
    let service = match manager.open_service(SERVICE_NAME, access) {
        Ok(s) => {
            s.change_config(&info).map_err(err)?;
            println!("Service {SERVICE_NAME} updated");
            s
        }
        Err(_) => {
            let s = manager.create_service(&info, access).map_err(err)?;
            println!("Service {SERVICE_NAME} created");
            s
        }
    };
    service.set_description(SERVICE_DESCRIPTION).map_err(err)?;
    let restart = |secs| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(secs),
    };
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(5), restart(10), restart(30)]),
        })
        .map_err(err)?;
    service
        .set_failure_actions_on_non_crash_failures(true)
        .map_err(err)?;

    secure_data_dir();

    if service.query_status().map_err(err)?.current_state != ServiceState::Running {
        service.start(&[] as &[&OsStr]).map_err(err)?;
    }
    wait_for(&service, ServiceState::Running, Duration::from_secs(20))?;
    println!("Service {SERVICE_NAME} is running");
    Ok(())
}

fn uninstall() -> Result<(), String> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(err)?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let service = match manager.open_service(SERVICE_NAME, access) {
        Ok(s) => s,
        Err(_) => {
            println!("Service {SERVICE_NAME} is not installed");
            return Ok(());
        }
    };
    if service.query_status().map_err(err)?.current_state != ServiceState::Stopped {
        let _ = service.stop();
        wait_for(&service, ServiceState::Stopped, Duration::from_secs(30))?;
    }
    service.delete().map_err(err)?;
    println!("Service {SERVICE_NAME} removed");
    Ok(())
}

fn control(start: bool) -> Result<(), String> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(err)?;
    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::START | ServiceAccess::STOP,
        )
        .map_err(err)?;
    let current = service.query_status().map_err(err)?.current_state;
    if start {
        if current != ServiceState::Running {
            service.start(&[] as &[&OsStr]).map_err(err)?;
        }
        wait_for(&service, ServiceState::Running, Duration::from_secs(20))?;
    } else {
        if current != ServiceState::Stopped {
            service.stop().map_err(err)?;
        }
        wait_for(&service, ServiceState::Stopped, Duration::from_secs(30))?;
    }
    println!(
        "Service {SERVICE_NAME} {}",
        if start { "started" } else { "stopped" }
    );
    Ok(())
}

fn print_status() -> Result<(), String> {
    let resp = client::send(&Request::Status)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
    );
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_default())
    }
}
