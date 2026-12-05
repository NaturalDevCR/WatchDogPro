//! Win32 implementation of [`ProcessOps`].

use crate::supervisor::{KILLED_EXIT_CODE, ProcessOps, SpawnError, normalize_path};
use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use watchdog_common::config::non_empty;
use watchdog_common::{ProcessConfig, RunAs, secret};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_LOGON_TYPE_NOT_GRANTED, ERROR_NO_TOKEN, ERROR_PRIVILEGE_NOT_HELD, HANDLE,
    WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    GetTokenInformation, LOGON32_LOGON, LOGON32_LOGON_BATCH, LOGON32_LOGON_INTERACTIVE,
    LOGON32_PROVIDER_DEFAULT, LogonUserW, TOKEN_ELEVATION_TYPE, TOKEN_LINKED_TOKEN,
    TokenElevationType, TokenElevationTypeLimited, TokenLinkedToken,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive, WTSDisconnected,
    WTSEnumerateSessionsW, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQueryUserToken,
};
use windows::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    CreateProcessAsUserW, CreateProcessW, GetExitCodeProcess, OpenProcess, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, ResumeThread, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{LoadUserProfileW, PROFILEINFOW, UnloadUserProfile};
use windows::core::{PCWSTR, PWSTR};

/// Ensures a raw handle is closed exactly once.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// A supervised process. Dropping it closes the handles; it does not kill it.
pub struct WinProcess {
    process: OwnedHandle,
    pid: u32,
    /// Job containing the process tree, so `terminate` also kills children.
    job: Option<OwnedHandle>,
    /// Loaded user profile for `run_as = user`, unloaded on drop.
    profile: Option<(OwnedHandle, HANDLE)>,
}

// Win32 handles may be used from any thread.
unsafe impl Send for WinProcess {}

impl Drop for WinProcess {
    fn drop(&mut self) {
        if let Some((token, profile)) = &self.profile {
            // Only unload once the process is gone, otherwise its HKCU would vanish.
            let exited = unsafe { WaitForSingleObject(self.process.0, 0) } == WAIT_OBJECT_0;
            if exited {
                unsafe {
                    let _ = UnloadUserProfile(token.0, *profile);
                }
            }
        }
    }
}

pub struct WinOps;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn win_err(context: &str, e: windows::core::Error) -> String {
    format!("{context}: {} (0x{:08X})", e.message(), e.code().0 as u32)
}

fn is_win32(e: &windows::core::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    e.code() == code.to_hresult()
}

/// Splits `DOMAIN\user` into its parts; an explicit domain field wins.
fn split_user(cfg: &ProcessConfig) -> (Option<String>, String) {
    let user = non_empty(&cfg.username).unwrap_or_default().to_string();
    if let Some(domain) = non_empty(&cfg.domain) {
        return (Some(domain.to_string()), user);
    }
    match user.split_once('\\') {
        Some((d, u)) => (Some(d.to_string()), u.to_string()),
        // UPN (user@domain) needs a NULL domain, local accounts work with ".".
        None if user.contains('@') => (None, user),
        None => (Some(".".to_string()), user),
    }
}

fn password(cfg: &ProcessConfig) -> Result<String, String> {
    if let Some(enc) = non_empty(&cfg.password_enc) {
        return secret::decrypt(enc);
    }
    non_empty(&cfg.password)
        .map(str::to_string)
        .ok_or_else(|| "no password configured".to_string())
}

struct Launch {
    token: Option<OwnedHandle>,
    env: Option<*mut c_void>,
    desktop: Option<Vec<u16>>,
    flags: PROCESS_CREATION_FLAGS,
    profile: Option<HANDLE>,
}

impl Drop for Launch {
    fn drop(&mut self) {
        if let Some(env) = self.env.take() {
            unsafe {
                let _ = DestroyEnvironmentBlock(env);
            }
        }
    }
}

impl WinOps {
    /// Token of an interactive user: the console session first, then any
    /// active Remote Desktop session, then a disconnected one (the app is
    /// there when the user reconnects).
    fn session_launch(&self, cfg: &ProcessConfig) -> Result<Option<Launch>, SpawnError> {
        let (session, token) = match find_user_session() {
            Ok(found) => found,
            Err(e) if is_win32(&e, ERROR_PRIVILEGE_NOT_HELD) => {
                // Not running as LocalSystem (console/debug mode): launch in
                // our own session instead.
                return Ok(None);
            }
            Err(e) if is_win32(&e, ERROR_NO_TOKEN) => return Err(SpawnError::NoSession),
            Err(e) => return Err(SpawnError::Failed(win_err("WTSQueryUserToken", e))),
        };
        let token = if cfg.elevated {
            match linked_admin_token(&token) {
                Some(admin) => admin,
                None => {
                    log::warn!(
                        "{}: \"run as administrator\" requested but the user in session {session} \
                         has no administrator token; launching normally",
                        cfg.name
                    );
                    token
                }
            }
        } else {
            token
        };
        log::debug!("{}: launching in session {session}", cfg.name);
        let mut env: *mut c_void = std::ptr::null_mut();
        let env = unsafe { CreateEnvironmentBlock(&mut env, Some(token.0), false) }
            .ok()
            .map(|_| env);
        Ok(Some(Launch {
            token: Some(token),
            env,
            desktop: Some(wide(r"winsta0\default")),
            flags: CREATE_NEW_CONSOLE,
            profile: None,
        }))
    }

    fn user_launch(&self, cfg: &ProcessConfig) -> Result<Launch, SpawnError> {
        let (domain, user) = split_user(cfg);
        let pass = password(cfg).map_err(SpawnError::Failed)?;
        let user_w = wide(&user);
        let domain_w = domain.as_deref().map(wide);
        let pass_w = wide(&pass);
        let logon = |kind: LOGON32_LOGON| {
            let mut token = HANDLE::default();
            unsafe {
                LogonUserW(
                    PCWSTR(user_w.as_ptr()),
                    domain_w
                        .as_ref()
                        .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                    PCWSTR(pass_w.as_ptr()),
                    kind,
                    LOGON32_PROVIDER_DEFAULT,
                    &mut token,
                )
            }
            .map(|_| OwnedHandle(token))
        };
        // Batch logon is meant for exactly this; fall back to interactive.
        let token = match logon(LOGON32_LOGON_BATCH) {
            Ok(t) => t,
            Err(e) if is_win32(&e, ERROR_LOGON_TYPE_NOT_GRANTED) => {
                logon(LOGON32_LOGON_INTERACTIVE)
                    .map_err(|e| SpawnError::Failed(win_err("LogonUser", e)))?
            }
            Err(e) => return Err(SpawnError::Failed(win_err("LogonUser", e))),
        };

        let mut user_buf = wide(&user);
        let mut profile = PROFILEINFOW {
            dwSize: std::mem::size_of::<PROFILEINFOW>() as u32,
            dwFlags: 1, // PI_NOUI
            lpUserName: PWSTR(user_buf.as_mut_ptr()),
            ..Default::default()
        };
        let profile_handle = match unsafe { LoadUserProfileW(token.0, &mut profile) } {
            Ok(()) => Some(profile.hProfile),
            Err(e) => {
                log::warn!("{}: LoadUserProfile failed: {}", cfg.name, e.message());
                None
            }
        };

        let mut env: *mut c_void = std::ptr::null_mut();
        let env = unsafe { CreateEnvironmentBlock(&mut env, Some(token.0), false) }
            .ok()
            .map(|_| env);
        Ok(Launch {
            token: Some(token),
            env,
            // Empty desktop: Windows creates a private non-interactive window
            // station for this logon, avoiding 0xC0000142 init failures.
            desktop: Some(vec![0]),
            flags: CREATE_NO_WINDOW,
            profile: profile_handle,
        })
    }
}

impl ProcessOps for WinOps {
    type Proc = WinProcess;

    fn spawn(&mut self, cfg: &ProcessConfig) -> Result<WinProcess, SpawnError> {
        let exe = cfg.path.trim().trim_matches('"');
        if !Path::new(exe).is_file() {
            return Err(SpawnError::Failed(format!("executable not found: {exe}")));
        }
        let mut launch = match cfg.run_as() {
            RunAs::System => None,
            RunAs::Session => self.session_launch(cfg)?,
            RunAs::User => Some(self.user_launch(cfg)?),
        };

        let app = wide(exe);
        let mut cmd = wide(&cfg.command_line());
        // Default working directory: the executable's folder, not System32.
        let cwd = non_empty(&cfg.work_dir).map(str::to_string).or_else(|| {
            Path::new(exe)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
        });
        let cwd_w = cwd.as_deref().map(wide);
        let cwd_p = cwd_w
            .as_ref()
            .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));

        let mut si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        if let Some(desktop) = launch.as_mut().and_then(|l| l.desktop.as_mut()) {
            si.lpDesktop = PWSTR(desktop.as_mut_ptr());
        }
        let extra = launch.as_ref().map_or(CREATE_NEW_CONSOLE, |l| l.flags);
        let flags = CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED | extra;
        let env = launch
            .as_ref()
            .and_then(|l| l.env)
            .map(|e| e as *const c_void);
        let mut pi = PROCESS_INFORMATION::default();

        let created = unsafe {
            match launch.as_ref().and_then(|l| l.token.as_ref()) {
                Some(token) => CreateProcessAsUserW(
                    Some(token.0),
                    PCWSTR(app.as_ptr()),
                    Some(PWSTR(cmd.as_mut_ptr())),
                    None,
                    None,
                    false,
                    flags,
                    env,
                    cwd_p,
                    &si,
                    &mut pi,
                ),
                None => CreateProcessW(
                    PCWSTR(app.as_ptr()),
                    Some(PWSTR(cmd.as_mut_ptr())),
                    None,
                    None,
                    false,
                    flags,
                    env,
                    cwd_p,
                    &si,
                    &mut pi,
                ),
            }
        };
        if let Err(e) = created {
            if let Some(l) = launch.as_mut()
                && let (Some(token), Some(profile)) = (&l.token, l.profile.take())
            {
                unsafe {
                    let _ = UnloadUserProfile(token.0, profile);
                }
            }
            return Err(SpawnError::Failed(win_err("CreateProcess", e)));
        }

        let process = OwnedHandle(pi.hProcess);
        let thread = OwnedHandle(pi.hThread);
        // Put the process in a job so terminate() can kill the whole tree.
        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .ok()
            .map(OwnedHandle)
            .filter(|job| unsafe { AssignProcessToJobObject(job.0, process.0) }.is_ok());
        unsafe {
            ResumeThread(thread.0);
        }

        let profile = launch
            .as_mut()
            .and_then(|l| match (l.token.take(), l.profile.take()) {
                (Some(token), Some(profile)) => Some((token, profile)),
                _ => None,
            });
        Ok(WinProcess {
            process,
            pid: pi.dwProcessId,
            job,
            profile,
        })
    }

    fn pid(&self, proc: &WinProcess) -> u32 {
        proc.pid
    }

    fn exit_code(&self, proc: &WinProcess) -> Option<u32> {
        unsafe {
            if WaitForSingleObject(proc.process.0, 0) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            GetExitCodeProcess(proc.process.0, &mut code).ok()?;
            Some(code)
        }
    }

    fn terminate(&self, proc: &WinProcess) {
        unsafe {
            match &proc.job {
                Some(job) => {
                    let _ = TerminateJobObject(job.0, KILLED_EXIT_CODE);
                }
                None => {
                    let _ = TerminateProcess(proc.process.0, KILLED_EXIT_CODE);
                }
            }
            WaitForSingleObject(proc.process.0, 5000);
        }
    }

    fn find_running(&self, path: &str, exclude: &[u32]) -> Option<WinProcess> {
        let wanted = normalize_path(path);
        let file_name = Path::new(&wanted)
            .file_name()?
            .to_string_lossy()
            .into_owned();
        let snapshot =
            OwnedHandle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
        while more {
            let pid = entry.th32ProcessID;
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
            if name == file_name
                && !exclude.contains(&pid)
                && let Some(found) = open_if_path_matches(pid, &wanted)
            {
                return Some(found);
            }
            more = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
        }
        None
    }
}

/// Interactive sessions in order of preference, with the user's token.
/// Errors with ERROR_NO_TOKEN when nobody is logged on.
fn find_user_session() -> windows::core::Result<(u32, OwnedHandle)> {
    let mut candidates = Vec::new();
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    if console != u32::MAX {
        candidates.push(console);
    }
    let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    if unsafe {
        WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut count)
    }
    .is_ok()
        && !info.is_null()
    {
        let sessions = unsafe { std::slice::from_raw_parts(info, count as usize) };
        for wanted in [WTSActive, WTSDisconnected] {
            for s in sessions {
                if s.State == wanted && s.SessionId != 0 && !candidates.contains(&s.SessionId) {
                    candidates.push(s.SessionId);
                }
            }
        }
        unsafe { WTSFreeMemory(info as *mut c_void) };
    }

    let mut last_err = windows::core::Error::from(ERROR_NO_TOKEN.to_hresult());
    for session in candidates {
        let mut token = HANDLE::default();
        match unsafe { WTSQueryUserToken(session, &mut token) } {
            Ok(()) => return Ok((session, OwnedHandle(token))),
            Err(e) if is_win32(&e, ERROR_PRIVILEGE_NOT_HELD) => return Err(e),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// For an administrator under UAC, the full (elevated) token linked to the
/// filtered one. Requires SeTcbPrivilege, which LocalSystem has.
fn linked_admin_token(token: &OwnedHandle) -> Option<OwnedHandle> {
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut len = 0u32;
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevationType,
            Some(&mut kind as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut len,
        )
    }
    .ok()?;
    if kind != TokenElevationTypeLimited {
        return None;
    }
    let mut linked = TOKEN_LINKED_TOKEN::default();
    unsafe {
        GetTokenInformation(
            token.0,
            TokenLinkedToken,
            Some(&mut linked as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_LINKED_TOKEN>() as u32,
            &mut len,
        )
    }
    .ok()?;
    Some(OwnedHandle(linked.LinkedToken))
}

fn open_if_path_matches(pid: u32, wanted: &str) -> Option<WinProcess> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
    let handle = OwnedHandle(unsafe { OpenProcess(access, false, pid) }.ok()?);
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    }
    .ok()?;
    let image = String::from_utf16_lossy(&buf[..size as usize]);
    (normalize_path(&image) == wanted).then_some(WinProcess {
        process: handle,
        pid,
        job: None,
        profile: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(user: &str, domain: Option<&str>) -> ProcessConfig {
        let mut c: ProcessConfig = serde_json::from_str(
            r#"{"id":"1","name":"n","path":"C:\\x.exe","run_as":"user","password":"p"}"#,
        )
        .unwrap();
        c.username = Some(user.into());
        c.domain = domain.map(Into::into);
        c
    }

    #[test]
    fn user_splitting() {
        assert_eq!(
            split_user(&cfg("bob", None)),
            (Some(".".into()), "bob".into())
        );
        assert_eq!(
            split_user(&cfg(r"CORP\bob", None)),
            (Some("CORP".into()), "bob".into())
        );
        assert_eq!(
            split_user(&cfg("bob@corp.com", None)),
            (None, "bob@corp.com".into())
        );
        assert_eq!(
            split_user(&cfg("bob", Some("LAB"))),
            (Some("LAB".into()), "bob".into())
        );
    }

    #[test]
    fn spawn_and_terminate_real_process() {
        let mut ops = WinOps;
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let mut c = cfg("x", None);
        c.run_as = Some(RunAs::System);
        c.path = format!(r"{windir}\System32\ping.exe");
        c.args = Some("-n 30 127.0.0.1".into());
        let p = ops.spawn(&c).expect("spawn ping");
        assert!(ops.exit_code(&p).is_none());
        let found = ops.find_running(&c.path, &[]).expect("find ping");
        assert!(found.pid > 0);
        ops.terminate(&p);
        assert_eq!(ops.exit_code(&p), Some(KILLED_EXIT_CODE));
    }
}
