//! "Start with Windows" for the panel.
//!
//! The panel requires elevation, and Windows silently skips elevated programs
//! listed under the registry `Run` key. A scheduled task with a logon trigger
//! and "highest privileges" starts it elevated without a UAC prompt instead.

/// Name of the scheduled task (removed again by the uninstaller).
#[cfg_attr(not(windows), allow(dead_code))]
pub const TASK_NAME: &str = "WatchDogPro Panel";

/// Command line flag: start hidden in the notification area.
pub const MINIMIZED_ARG: &str = "--minimized";

#[cfg(windows)]
mod imp {
    use super::{MINIMIZED_ARG, TASK_NAME};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Output};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn schtasks(args: &[&str]) -> std::io::Result<Output> {
        Command::new("schtasks.exe")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }

    fn current_user() -> Result<String, String> {
        let user = std::env::var("USERNAME").map_err(|_| "USERNAME not set".to_string())?;
        Ok(match std::env::var("USERDOMAIN") {
            Ok(domain) if !domain.is_empty() => format!("{domain}\\{user}"),
            _ => user,
        })
    }

    pub fn is_enabled() -> bool {
        schtasks(&["/Query", "/TN", TASK_NAME])
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn set(enabled: bool) -> Result<(), String> {
        if !enabled {
            if !is_enabled() {
                return Ok(());
            }
            let out = schtasks(&["/Delete", "/TN", TASK_NAME, "/F"]).map_err(|e| e.to_string())?;
            return check(out);
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let user = xml_escape(&current_user()?);
        let exe = xml_escape(&exe.to_string_lossy());
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Opens the WatchDogPro panel in the notification area at logon.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
      <Delay>PT5S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{MINIMIZED_ARG}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
        );
        // schtasks expects UTF-16 with a BOM for XML definitions.
        let mut bytes = vec![0xFF, 0xFE];
        for unit in xml.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let path =
            std::env::temp_dir().join(format!("watchdogpro-task-{}.xml", std::process::id()));
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        let path_s = path.to_string_lossy().to_string();
        let out = schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &path_s, "/F"]);
        let _ = std::fs::remove_file(&path);
        check(out.map_err(|e| e.to_string())?)
    }

    fn check(out: Output) -> Result<(), String> {
        if out.status.success() {
            Ok(())
        } else {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if msg.is_empty() {
                format!("schtasks failed ({})", out.status)
            } else {
                msg
            })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn is_enabled() -> bool {
        false
    }
    pub fn set(_enabled: bool) -> Result<(), String> {
        Err("Windows only".into())
    }
}

pub use imp::{is_enabled, set};
