//! WatchDogPro control panel backend (Tauri commands).
//!
//! The panel edits `%ProgramData%\WatchDogPro\config.json` directly, talks to
//! the running service over a named pipe for live status and per-process
//! actions, and controls the Windows service through the SCM.

mod service_ctl;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use watchdog_common::config::non_empty;
use watchdog_common::{paths, secret, AppConfig, ProcessConfig, ProcessStatus, Request, RunAs};

/// A process as shown to / edited by the UI. Passwords never go to the UI:
/// it only learns whether one is stored and may send a new one.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ProcessView {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub args: Option<String>,
    #[serde(default)]
    pub work_dir: Option<String>,
    pub run_as: RunAs,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    pub enabled: bool,
    pub restart_delay_secs: u64,
    #[serde(default)]
    pub has_password: bool,
    /// New password typed in the form; `None`/empty keeps the stored one.
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ConfigView {
    pub check_interval_secs: u64,
    pub processes: Vec<ProcessView>,
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct StatusView {
    /// not_installed | stopped | start_pending | stop_pending | running | unknown
    pub service_state: String,
    /// The control pipe answered.
    pub reachable: bool,
    pub error: Option<String>,
    pub config_error: Option<String>,
    pub service_version: Option<String>,
    pub processes: Vec<ProcessStatus>,
}

#[derive(Serialize)]
pub struct AppInfo {
    pub version: String,
    pub config_path: String,
    pub log_dir: String,
    pub data_dir: String,
}

fn opt(value: Option<String>) -> Option<String> {
    non_empty(&value).map(str::to_string)
}

fn to_view(p: &ProcessConfig) -> ProcessView {
    ProcessView {
        id: p.id.clone(),
        name: p.name.clone(),
        path: p.path.clone(),
        args: p.args.clone(),
        work_dir: p.work_dir.clone(),
        run_as: p.run_as(),
        domain: p.domain.clone(),
        username: p.username.clone(),
        enabled: p.enabled,
        restart_delay_secs: p.restart_delay_secs,
        has_password: non_empty(&p.password_enc).is_some() || non_empty(&p.password).is_some(),
        password: None,
    }
}

/// Builds the config to store from the UI view, keeping (or migrating to
/// encrypted form) existing passwords that were not changed.
fn from_view(view: ConfigView, existing: &AppConfig) -> Result<AppConfig, String> {
    let mut processes = Vec::with_capacity(view.processes.len());
    for v in view.processes {
        let old = existing.processes.iter().find(|p| p.id == v.id);
        let is_user = v.run_as == RunAs::User;
        let password_enc = if !is_user {
            None
        } else if let Some(new) = non_empty(&v.password) {
            Some(secret::encrypt(new)?)
        } else {
            match old {
                Some(o) if non_empty(&o.password_enc).is_some() => o.password_enc.clone(),
                Some(o) => match non_empty(&o.password) {
                    Some(legacy) => Some(secret::encrypt(legacy)?),
                    None => None,
                },
                None => None,
            }
        };
        processes.push(ProcessConfig {
            id: v.id.trim().to_string(),
            name: v.name.trim().to_string(),
            path: v.path.trim().trim_matches('"').to_string(),
            args: opt(v.args),
            work_dir: opt(v.work_dir).map(|d| d.trim_matches('"').to_string()),
            run_as: Some(v.run_as),
            domain: if is_user { opt(v.domain) } else { None },
            username: if is_user { opt(v.username) } else { None },
            password_enc,
            password: None,
            enabled: v.enabled,
            restart_delay_secs: v.restart_delay_secs.clamp(1, 3600),
        });
    }
    let cfg = AppConfig {
        version: watchdog_common::config::CURRENT_VERSION,
        check_interval_secs: view.check_interval_secs.clamp(1, 60),
        processes,
    };
    cfg.validate()?;
    Ok(cfg)
}

#[tauri::command(async)]
fn get_config() -> Result<ConfigView, String> {
    let cfg = AppConfig::load(&paths::config_path())?;
    Ok(ConfigView {
        check_interval_secs: cfg.check_interval_secs,
        processes: cfg.processes.iter().map(to_view).collect(),
    })
}

#[tauri::command(async)]
fn save_config(config: ConfigView) -> Result<(), String> {
    let path = paths::config_path();
    // An unreadable file is replaced; passwords stored in it are lost.
    let existing = AppConfig::load(&path).unwrap_or_default();
    let cfg = from_view(config, &existing)?;
    cfg.save(&path)?;
    // Ask the service to apply it right away (it also notices on its own).
    let _ = send(Request::Reload);
    Ok(())
}

#[cfg(windows)]
fn send(req: Request) -> Result<watchdog_common::Response, String> {
    watchdog_common::ipc::client::send(&req)
}

#[cfg(not(windows))]
fn send(_req: Request) -> Result<watchdog_common::Response, String> {
    Err("the WatchDogPro service only runs on Windows".into())
}

#[tauri::command(async)]
fn get_status() -> StatusView {
    let service_state = service_ctl::state();
    let mut view = StatusView {
        service_state: service_state.clone(),
        ..Default::default()
    };
    if service_state != "running" {
        return view;
    }
    match send(Request::Status) {
        Ok(resp) => {
            view.reachable = true;
            view.processes = resp.processes.unwrap_or_default();
            view.config_error = resp.config_error;
            view.service_version = Some(resp.version);
            view.error = resp.error;
        }
        Err(e) => view.error = Some(e),
    }
    view
}

#[tauri::command(async)]
fn service_control(action: String) -> Result<(), String> {
    match action.as_str() {
        "start" => service_ctl::start(),
        "stop" => service_ctl::stop(),
        "restart" => service_ctl::stop().and_then(|_| service_ctl::start()),
        other => Err(format!("unknown action {other}")),
    }
}

#[tauri::command(async)]
fn process_action(id: String, action: String) -> Result<(), String> {
    let req = match action.as_str() {
        "restart" => Request::Restart { id },
        "stop" => Request::Stop { id },
        "start" => Request::Start { id },
        other => return Err(format!("unknown action {other}")),
    };
    let resp = send(req)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp.error.unwrap_or_else(|| "request failed".into()))
    }
}

fn newest_log() -> Option<PathBuf> {
    std::fs::read_dir(paths::log_dir())
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

#[tauri::command(async)]
fn read_log(lines: Option<usize>) -> Result<String, String> {
    let Some(path) = newest_log() else {
        return Ok(String::new());
    };
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    let n = lines.unwrap_or(500).min(5000);
    Ok(all[all.len().saturating_sub(n)..].join("\n"))
}

#[tauri::command(async)]
fn open_data_dir() -> Result<(), String> {
    let dir = paths::data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(&dir)
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err(format!("open {} manually", dir.display()))
    }
}

#[tauri::command]
fn path_exists(path: String) -> bool {
    let p = path.trim().trim_matches('"');
    !p.is_empty() && std::path::Path::new(p).exists()
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        config_path: paths::config_path().display().to_string(),
        log_dir: paths::log_dir().display().to_string(),
        data_dir: paths::data_dir().display().to_string(),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_config,
            get_status,
            service_control,
            process_action,
            read_log,
            open_data_dir,
            path_exists,
            app_info
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, run_as: RunAs) -> ProcessView {
        ProcessView {
            id: id.into(),
            name: " App ".into(),
            path: r#" "C:\a.exe" "#.into(),
            args: Some("  ".into()),
            work_dir: None,
            run_as,
            domain: Some("D".into()),
            username: Some("u".into()),
            enabled: true,
            restart_delay_secs: 0,
            has_password: false,
            password: None,
        }
    }

    #[test]
    fn view_is_normalised_and_credentials_dropped_when_not_user() {
        let cfg = from_view(
            ConfigView {
                check_interval_secs: 999,
                processes: vec![view("1", RunAs::Session)],
            },
            &AppConfig::default(),
        )
        .unwrap();
        let p = &cfg.processes[0];
        assert_eq!(p.name, "App");
        assert_eq!(p.path, r"C:\a.exe");
        assert_eq!(p.args, None);
        assert_eq!(p.username, None);
        assert_eq!(p.domain, None);
        assert_eq!(p.restart_delay_secs, 1);
        assert_eq!(cfg.check_interval_secs, 60);
    }

    #[test]
    fn user_mode_keeps_existing_encrypted_password() {
        let mut existing = from_view(
            ConfigView {
                check_interval_secs: 2,
                processes: vec![view("1", RunAs::Session)],
            },
            &AppConfig::default(),
        )
        .unwrap();
        existing.processes[0].password_enc = Some("BLOB".into());
        let cfg = from_view(
            ConfigView {
                check_interval_secs: 2,
                processes: vec![view("1", RunAs::User)],
            },
            &existing,
        )
        .unwrap();
        assert_eq!(cfg.processes[0].password_enc.as_deref(), Some("BLOB"));
        assert!(to_view(&cfg.processes[0]).has_password);
    }

    #[test]
    fn user_mode_without_password_is_rejected() {
        let err = from_view(
            ConfigView {
                check_interval_secs: 2,
                processes: vec![view("1", RunAs::User)],
            },
            &AppConfig::default(),
        )
        .unwrap_err();
        assert!(err.contains("password"));
    }
}
