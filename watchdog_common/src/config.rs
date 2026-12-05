//! Configuration file format (`config.json`).

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;

pub const CURRENT_VERSION: u32 = 1;
pub const DEFAULT_CHECK_INTERVAL_SECS: u64 = 2;
pub const DEFAULT_RESTART_DELAY_SECS: u64 = 5;
pub const MAX_RESTART_DELAY_SECS: u64 = 300;

/// How a supervised process is launched.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunAs {
    /// In the desktop session of the user currently logged on to the console
    /// (visible windows). Waits until somebody logs on.
    Session,
    /// As LocalSystem in the background (session 0, no visible UI).
    System,
    /// As a specific account (username/password), in the background.
    User,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AppConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    /// How often (seconds) the service checks the processes.
    #[serde(default = "default_check_interval")]
    pub check_interval_secs: u64,
    #[serde(default)]
    pub processes: Vec<ProcessConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            check_interval_secs: DEFAULT_CHECK_INTERVAL_SECS,
            processes: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ProcessConfig {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// Launch mode. Missing in old configs: inferred by [`ProcessConfig::run_as`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as: Option<RunAs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Password protected with DPAPI (machine scope), base64 encoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_enc: Option<String>,
    /// Legacy plaintext password (v0 configs). Read but never written back.
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Base delay before restarting after an exit. Grows with repeated crashes.
    #[serde(default = "default_restart_delay")]
    pub restart_delay_secs: u64,
    /// `run_as = session` only: launch with the user's full administrator
    /// token (no UAC prompt) when the logged-on user is an administrator.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elevated: bool,
}

fn default_version() -> u32 {
    CURRENT_VERSION
}
fn default_check_interval() -> u64 {
    DEFAULT_CHECK_INTERVAL_SECS
}
fn default_restart_delay() -> u64 {
    DEFAULT_RESTART_DELAY_SECS
}
fn default_true() -> bool {
    true
}

impl ProcessConfig {
    /// Effective launch mode. Legacy entries with a username run as that user,
    /// everything else defaults to the interactive session.
    pub fn run_as(&self) -> RunAs {
        match self.run_as {
            Some(mode) => mode,
            None if non_empty(&self.username).is_some() => RunAs::User,
            None => RunAs::Session,
        }
    }

    /// Checks the entry for problems that make it impossible to launch.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("id is empty".into());
        }
        if self.name.trim().is_empty() {
            return Err("name is empty".into());
        }
        if self.path.trim().is_empty() {
            return Err(format!("{}: executable path is empty", self.name));
        }
        if self.run_as() == RunAs::User {
            if non_empty(&self.username).is_none() {
                return Err(format!("{}: username is required", self.name));
            }
            if non_empty(&self.password_enc).is_none() && non_empty(&self.password).is_none() {
                return Err(format!("{}: password is required", self.name));
            }
        }
        Ok(())
    }

    /// Full command line passed to CreateProcess: quoted executable + arguments.
    pub fn command_line(&self) -> String {
        let path = self.path.trim();
        match non_empty(&self.args) {
            Some(args) => format!("\"{path}\" {args}"),
            None => format!("\"{path}\""),
        }
    }
}

/// Returns the trimmed value when it is present and not blank.
pub fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl AppConfig {
    /// Loads the config. A missing file yields an empty default config.
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(content) => Self::parse(&content),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    pub fn parse(content: &str) -> Result<Self, String> {
        // Tolerate a UTF-8 BOM (Notepad likes to add one).
        let content = content.trim_start_matches('\u{feff}');
        if content.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(content).map_err(|e| format!("invalid config: {e}"))
    }

    /// Writes the config atomically (temp file + rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let content =
            serde_json::to_string_pretty(self).map_err(|e| format!("serialize config: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, content).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("cannot replace {}: {e}", path.display()))
    }

    /// Validates every entry and checks ids are unique.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for p in &self.processes {
            p.validate()?;
            if !seen.insert(p.id.as_str()) {
                return Err(format!("duplicate process id {}", p.id));
            }
        }
        Ok(())
    }

    pub fn check_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.check_interval_secs.clamp(1, 60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ProcessConfig {
        ProcessConfig {
            id: "a".into(),
            name: "App".into(),
            path: r"C:\Apps\app.exe".into(),
            args: None,
            work_dir: None,
            run_as: None,
            domain: None,
            username: None,
            password_enc: None,
            password: None,
            enabled: true,
            restart_delay_secs: 5,
            elevated: false,
        }
    }

    #[test]
    fn legacy_config_without_new_fields_parses() {
        let json = r#"{"processes":[{"id":"1","name":"n","path":"p.exe","args":null,
            "work_dir":null,"domain":null,"username":"bob","password":"pw","enabled":true}]}"#;
        let cfg = AppConfig::parse(json).unwrap();
        assert_eq!(cfg.version, CURRENT_VERSION);
        assert_eq!(cfg.check_interval_secs, DEFAULT_CHECK_INTERVAL_SECS);
        let p = &cfg.processes[0];
        assert_eq!(p.run_as(), RunAs::User);
        assert_eq!(p.password.as_deref(), Some("pw"));
        assert_eq!(p.restart_delay_secs, DEFAULT_RESTART_DELAY_SECS);
    }

    #[test]
    fn plaintext_password_is_never_written() {
        let mut p = sample();
        p.password = Some("secret".into());
        let cfg = AppConfig {
            processes: vec![p],
            ..Default::default()
        };
        let out = serde_json::to_string(&cfg).unwrap();
        assert!(!out.contains("secret"));
    }

    #[test]
    fn empty_or_bom_file_is_default() {
        assert_eq!(AppConfig::parse("").unwrap(), AppConfig::default());
        assert_eq!(
            AppConfig::parse("\u{feff}  ").unwrap(),
            AppConfig::default()
        );
        let cfg = AppConfig::parse("\u{feff}{\"processes\":[]}").unwrap();
        assert!(cfg.processes.is_empty());
    }

    #[test]
    fn run_as_defaults_to_session() {
        assert_eq!(sample().run_as(), RunAs::Session);
        let mut p = sample();
        p.username = Some("  ".into());
        assert_eq!(p.run_as(), RunAs::Session);
        p.run_as = Some(RunAs::System);
        assert_eq!(p.run_as(), RunAs::System);
    }

    #[test]
    fn command_line_quotes_path() {
        let mut p = sample();
        assert_eq!(p.command_line(), r#""C:\Apps\app.exe""#);
        p.args = Some("--port 80".into());
        assert_eq!(p.command_line(), r#""C:\Apps\app.exe" --port 80"#);
        p.args = Some("   ".into());
        assert_eq!(p.command_line(), r#""C:\Apps\app.exe""#);
    }

    #[test]
    fn validation() {
        assert!(sample().validate().is_ok());
        let mut p = sample();
        p.run_as = Some(RunAs::User);
        assert!(p.validate().is_err());
        p.username = Some("bob".into());
        assert!(p.validate().is_err());
        p.password_enc = Some("xx".into());
        assert!(p.validate().is_ok());

        let cfg = AppConfig {
            processes: vec![sample(), sample()],
            ..Default::default()
        };
        assert!(cfg.validate().unwrap_err().contains("duplicate"));
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("wdp-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let cfg = AppConfig {
            processes: vec![sample()],
            ..Default::default()
        };
        cfg.save(&path).unwrap();
        assert_eq!(AppConfig::load(&path).unwrap(), cfg);
        let _ = fs::remove_dir_all(dir);
        assert_eq!(AppConfig::load(&path).unwrap(), AppConfig::default());
    }
}
