//! Platform independent supervision logic.
//!
//! The OS specific parts (spawning, polling, killing processes) live behind
//! [`ProcessOps`], so the state machine can be unit tested on any platform.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use watchdog_common::config::MAX_RESTART_DELAY_SECS;
use watchdog_common::{AppConfig, ProcessConfig, ProcessState, ProcessStatus, Request, Response};

/// A run shorter than this counts as a crash and increases the backoff.
pub const STABLE_RUN: Duration = Duration::from_secs(30);
/// Exit code given to processes killed by the watchdog.
pub const KILLED_EXIT_CODE: u32 = 1;

#[derive(Debug)]
pub enum SpawnError {
    /// `run_as = session` but nobody is logged on to the console.
    NoSession,
    Failed(String),
}

pub trait ProcessOps {
    type Proc: Send;
    fn spawn(&mut self, cfg: &ProcessConfig) -> Result<Self::Proc, SpawnError>;
    fn pid(&self, proc: &Self::Proc) -> u32;
    /// `Some(exit code)` once the process has exited.
    fn exit_code(&self, proc: &Self::Proc) -> Option<u32>;
    /// Kills the process (and its children when possible) and waits briefly.
    fn terminate(&self, proc: &Self::Proc);
    /// Finds an already running instance of `path` whose pid is not in `exclude`.
    fn find_running(&self, path: &str, exclude: &[u32]) -> Option<Self::Proc>;
}

/// Delay before the next launch: `base` doubled for each consecutive crash.
pub fn backoff(base_secs: u64, failures: u32) -> Duration {
    let base = base_secs.max(1);
    let factor = 1u64 << failures.saturating_sub(1).min(16);
    Duration::from_secs(base.saturating_mul(factor).min(MAX_RESTART_DELAY_SECS))
}

/// Case-insensitive, separator-insensitive form of a Windows path.
pub fn normalize_path(path: &str) -> String {
    path.trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_lowercase()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn launch_params_changed(a: &ProcessConfig, b: &ProcessConfig) -> bool {
    a.path != b.path
        || a.args != b.args
        || a.work_dir != b.work_dir
        || a.run_as() != b.run_as()
        || a.domain != b.domain
        || a.username != b.username
        || a.password_enc != b.password_enc
        || a.password != b.password
        || a.elevated != b.elevated
}

struct Entry<P> {
    cfg: ProcessConfig,
    proc: Option<P>,
    pid: Option<u32>,
    started_at: Option<u64>,
    started_instant: Option<Instant>,
    /// Successful launches (or adoptions) since the service started.
    launches: u32,
    /// Consecutive crashes / failed launches, drives the backoff.
    failures: u32,
    last_exit_code: Option<u32>,
    last_error: Option<String>,
    next_attempt: Option<Instant>,
    paused: bool,
    waiting_session: bool,
}

impl<P> Entry<P> {
    fn new(cfg: ProcessConfig) -> Self {
        Self {
            cfg,
            proc: None,
            pid: None,
            started_at: None,
            started_instant: None,
            launches: 0,
            failures: 0,
            last_exit_code: None,
            last_error: None,
            next_attempt: None,
            paused: false,
            waiting_session: false,
        }
    }

    fn state(&self) -> ProcessState {
        if !self.cfg.enabled {
            ProcessState::Disabled
        } else if self.paused {
            ProcessState::Paused
        } else if self.proc.is_some() {
            ProcessState::Running
        } else if self.waiting_session {
            ProcessState::WaitingSession
        } else if self.last_error.is_some() {
            ProcessState::Error
        } else if self.next_attempt.is_some() {
            ProcessState::Backoff
        } else {
            ProcessState::Starting
        }
    }
}

pub struct Supervisor<O: ProcessOps> {
    ops: O,
    entries: Vec<Entry<O::Proc>>,
    config_path: PathBuf,
    /// (modified time, length) of the config file last loaded.
    config_stamp: Option<(Option<SystemTime>, u64)>,
    config_error: Option<String>,
    interval: Duration,
}

impl<O: ProcessOps> Supervisor<O> {
    pub fn new(ops: O, config_path: impl Into<PathBuf>) -> Self {
        Self {
            ops,
            entries: Vec::new(),
            config_path: config_path.into(),
            config_stamp: None,
            config_error: None,
            interval: AppConfig::default().check_interval(),
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    fn stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
        std::fs::metadata(path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()))
    }

    /// Reloads config.json when it changed on disk (or always with `force`).
    /// On a parse error the previous configuration stays in effect.
    pub fn reload(&mut self, force: bool) {
        let stamp = Self::stamp(&self.config_path);
        if !force && self.config_stamp.is_some() && stamp == self.config_stamp {
            return;
        }
        self.config_stamp = stamp;
        match AppConfig::load(&self.config_path) {
            Ok(cfg) => {
                if self.config_error.take().is_some() {
                    log::info!("config file is valid again");
                }
                log::info!(
                    "loaded config: {} process(es) from {}",
                    cfg.processes.len(),
                    self.config_path.display()
                );
                self.apply_config(cfg);
            }
            Err(e) => {
                log::error!("{e} (keeping previous configuration)");
                self.config_error = Some(e);
            }
        }
    }

    pub fn apply_config(&mut self, cfg: AppConfig) {
        self.interval = cfg.check_interval();
        let mut old = std::mem::take(&mut self.entries);
        let mut seen = HashSet::new();
        for pc in cfg.processes {
            if !seen.insert(pc.id.clone()) {
                log::warn!("ignoring duplicate process id {}", pc.id);
                continue;
            }
            let entry = match old.iter().position(|e| e.cfg.id == pc.id) {
                Some(pos) => {
                    let mut e = old.swap_remove(pos);
                    if e.proc.is_some() && launch_params_changed(&e.cfg, &pc) {
                        log::info!("{}: launch settings changed, restarting", pc.name);
                        self.kill(&mut e);
                        e.next_attempt = None;
                        e.failures = 0;
                    }
                    if e.cfg.restart_delay_secs != pc.restart_delay_secs {
                        e.next_attempt = None;
                    }
                    e.cfg = pc;
                    e.last_error = None;
                    e
                }
                None => Entry::new(pc),
            };
            self.entries.push(entry);
        }
        for mut e in old {
            if e.proc.is_some() {
                log::info!("{}: removed from config, stopping", e.cfg.name);
                self.kill(&mut e);
            }
        }
    }

    fn kill_entry(ops: &O, e: &mut Entry<O::Proc>) {
        if let Some(p) = e.proc.take() {
            ops.terminate(&p);
            e.last_exit_code = ops.exit_code(&p).or(Some(KILLED_EXIT_CODE));
        }
        e.pid = None;
        e.started_at = None;
        e.started_instant = None;
    }

    fn kill(&self, e: &mut Entry<O::Proc>) {
        Self::kill_entry(&self.ops, e);
    }

    /// Checks every process, reaping exits and (re)launching as needed.
    pub fn tick(&mut self, now: Instant) {
        for i in 0..self.entries.len() {
            self.tick_entry(i, now);
        }
    }

    fn tick_entry(&mut self, i: usize, now: Instant) {
        let managed: Vec<u32> = self.entries.iter().filter_map(|e| e.pid).collect();
        let path_key = normalize_path(&self.entries[i].cfg.path);
        let unique_path = self
            .entries
            .iter()
            .filter(|e| normalize_path(&e.cfg.path) == path_key)
            .count()
            == 1;
        let ops = &mut self.ops;
        let e = &mut self.entries[i];

        // 1. Reap a process that exited.
        if let Some(code) = e.proc.as_ref().and_then(|p| ops.exit_code(p)) {
            let ran = e
                .started_instant
                .map(|s| now.saturating_duration_since(s))
                .unwrap_or_default();
            e.proc = None;
            e.pid = None;
            e.started_at = None;
            e.started_instant = None;
            e.last_exit_code = Some(code);
            if ran < STABLE_RUN {
                e.failures += 1;
            } else {
                e.failures = 0;
            }
            let delay = backoff(e.cfg.restart_delay_secs, e.failures);
            log::warn!(
                "{}: exited with code {code} after {}s, restarting in {}s",
                e.cfg.name,
                ran.as_secs(),
                delay.as_secs()
            );
            e.next_attempt = Some(now + delay);
        }

        // 2. Should it run at all?
        if !e.cfg.enabled || e.paused {
            if e.proc.is_some() {
                log::info!("{}: disabled/stopped, terminating", e.cfg.name);
                Self::kill_entry(ops, e);
            }
            e.waiting_session = false;
            return;
        }
        if e.proc.is_some() {
            return;
        }
        if let Err(msg) = e.cfg.validate() {
            if e.last_error.as_deref() != Some(msg.as_str()) {
                log::error!("{msg}");
            }
            e.last_error = Some(msg);
            return;
        }
        if e.next_attempt.is_some_and(|t| now < t) {
            return;
        }

        // 3. Adopt an instance that is already running (e.g. after a service
        //    restart) instead of launching a duplicate.
        if unique_path && let Some(p) = ops.find_running(&e.cfg.path, &managed) {
            let pid = ops.pid(&p);
            log::info!(
                "{}: adopted already running instance (pid {pid})",
                e.cfg.name
            );
            e.proc = Some(p);
            e.pid = Some(pid);
            e.started_at = Some(unix_now());
            e.started_instant = Some(now);
            e.launches += 1;
            e.last_error = None;
            e.waiting_session = false;
            e.next_attempt = None;
            return;
        }

        // 4. Launch.
        match ops.spawn(&e.cfg) {
            Ok(p) => {
                let pid = ops.pid(&p);
                log::info!("{}: started (pid {pid})", e.cfg.name);
                e.proc = Some(p);
                e.pid = Some(pid);
                e.started_at = Some(unix_now());
                e.started_instant = Some(now);
                e.launches += 1;
                e.last_error = None;
                e.waiting_session = false;
                e.next_attempt = None;
            }
            Err(SpawnError::NoSession) => {
                if !e.waiting_session {
                    log::info!("{}: waiting for a user to log on", e.cfg.name);
                }
                e.waiting_session = true;
                e.next_attempt = None;
            }
            Err(SpawnError::Failed(msg)) => {
                e.failures += 1;
                let delay = backoff(e.cfg.restart_delay_secs, e.failures);
                log::error!(
                    "{}: launch failed: {msg} (retry in {}s)",
                    e.cfg.name,
                    delay.as_secs()
                );
                e.last_error = Some(msg);
                e.waiting_session = false;
                e.next_attempt = Some(now + delay);
            }
        }
    }

    fn index_of(&self, id: &str) -> Result<usize, String> {
        self.entries
            .iter()
            .position(|e| e.cfg.id == id)
            .ok_or_else(|| format!("unknown process id {id}"))
    }

    pub fn restart(&mut self, id: &str, now: Instant) -> Result<(), String> {
        let i = self.index_of(id)?;
        if !self.entries[i].cfg.enabled {
            return Err("process is disabled".into());
        }
        let mut e = &mut self.entries[i];
        log::info!("{}: restart requested", e.cfg.name);
        Self::kill_entry(&self.ops, e);
        e = &mut self.entries[i];
        e.paused = false;
        e.failures = 0;
        e.next_attempt = None;
        self.tick_entry(i, now);
        Ok(())
    }

    pub fn stop(&mut self, id: &str) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = &mut self.entries[i];
        log::info!("{}: stop requested", e.cfg.name);
        Self::kill_entry(&self.ops, e);
        e.paused = true;
        e.waiting_session = false;
        Ok(())
    }

    pub fn start(&mut self, id: &str, now: Instant) -> Result<(), String> {
        let i = self.index_of(id)?;
        if !self.entries[i].cfg.enabled {
            return Err("process is disabled".into());
        }
        let e = &mut self.entries[i];
        log::info!("{}: start requested", e.cfg.name);
        e.paused = false;
        e.failures = 0;
        e.next_attempt = None;
        self.tick_entry(i, now);
        Ok(())
    }

    pub fn status(&self, now: Instant) -> Vec<ProcessStatus> {
        let unix = unix_now();
        self.entries
            .iter()
            .map(|e| ProcessStatus {
                id: e.cfg.id.clone(),
                name: e.cfg.name.clone(),
                state: e.state(),
                pid: e.pid,
                started_at: e.started_at,
                restarts: e.launches.saturating_sub(1),
                last_exit_code: e.last_exit_code,
                last_error: e.last_error.clone(),
                next_attempt_at: e
                    .next_attempt
                    .filter(|_| e.proc.is_none())
                    .map(|t| unix + t.saturating_duration_since(now).as_secs()),
            })
            .collect()
    }

    pub fn handle(&mut self, req: Request) -> Response {
        let now = Instant::now();
        let result = match req {
            Request::Status => Ok(()),
            Request::Reload => {
                self.reload(true);
                self.tick(now);
                Ok(())
            }
            Request::Restart { id } => self.restart(&id, now),
            Request::Stop { id } => self.stop(&id),
            Request::Start { id } => self.start(&id, now),
        };
        let mut resp = match result {
            Ok(()) => Response::ok(),
            Err(e) => Response::err(e),
        };
        resp.processes = Some(self.status(now));
        resp.config_error = self.config_error.clone();
        resp.version = env!("CARGO_PKG_VERSION").to_string();
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use watchdog_common::RunAs;

    #[derive(Default)]
    struct World {
        next_pid: u32,
        /// pid -> exit code once exited
        procs: HashMap<u32, Option<u32>>,
        /// pid -> path of processes not started by us
        foreign: HashMap<u32, String>,
        spawned: Vec<String>,
        no_session: bool,
        fail: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<World>>);
    // The supervisor requires Send handles; the fake only lives on one thread.
    struct FakeProc(u32);
    unsafe impl Send for FakeProc {}

    impl ProcessOps for Fake {
        type Proc = FakeProc;
        fn spawn(&mut self, cfg: &ProcessConfig) -> Result<FakeProc, SpawnError> {
            let mut w = self.0.borrow_mut();
            if cfg.run_as() == RunAs::Session && w.no_session {
                return Err(SpawnError::NoSession);
            }
            if w.fail {
                return Err(SpawnError::Failed("boom".into()));
            }
            w.next_pid += 1;
            let pid = w.next_pid;
            w.procs.insert(pid, None);
            w.spawned.push(cfg.id.clone());
            Ok(FakeProc(pid))
        }
        fn pid(&self, p: &FakeProc) -> u32 {
            p.0
        }
        fn exit_code(&self, p: &FakeProc) -> Option<u32> {
            self.0.borrow().procs.get(&p.0).copied().flatten()
        }
        fn terminate(&self, p: &FakeProc) {
            self.0
                .borrow_mut()
                .procs
                .insert(p.0, Some(KILLED_EXIT_CODE));
        }
        fn find_running(&self, path: &str, exclude: &[u32]) -> Option<FakeProc> {
            let mut w = self.0.borrow_mut();
            let pid = w
                .foreign
                .iter()
                .find(|(pid, p)| {
                    normalize_path(p) == normalize_path(path) && !exclude.contains(pid)
                })
                .map(|(pid, _)| *pid)?;
            w.foreign.remove(&pid);
            w.procs.insert(pid, None);
            Some(FakeProc(pid))
        }
    }

    fn proc_cfg(id: &str) -> ProcessConfig {
        ProcessConfig {
            id: id.into(),
            name: format!("proc-{id}"),
            path: format!(r"C:\apps\{id}.exe"),
            args: None,
            work_dir: None,
            run_as: Some(RunAs::System),
            domain: None,
            username: None,
            password_enc: None,
            password: None,
            enabled: true,
            restart_delay_secs: 5,
            elevated: false,
        }
    }

    fn sup(procs: Vec<ProcessConfig>) -> (Supervisor<Fake>, Fake) {
        let fake = Fake::default();
        let mut s = Supervisor::new(fake.clone(), "/nonexistent/config.json");
        s.apply_config(AppConfig {
            processes: procs,
            ..Default::default()
        });
        (s, fake)
    }

    fn state(s: &Supervisor<Fake>, id: &str, now: Instant) -> ProcessStatus {
        s.status(now).into_iter().find(|p| p.id == id).unwrap()
    }

    fn exit(fake: &Fake, pid: u32, code: u32) {
        fake.0.borrow_mut().procs.insert(pid, Some(code));
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(5, 0), Duration::from_secs(5));
        assert_eq!(backoff(5, 1), Duration::from_secs(5));
        assert_eq!(backoff(5, 2), Duration::from_secs(10));
        assert_eq!(backoff(5, 3), Duration::from_secs(20));
        assert_eq!(backoff(5, 40), Duration::from_secs(MAX_RESTART_DELAY_SECS));
        assert_eq!(backoff(0, 0), Duration::from_secs(1));
    }

    #[test]
    fn starts_and_restarts_crashed_process_with_backoff() {
        let (mut s, fake) = sup(vec![proc_cfg("a")]);
        let t0 = Instant::now();
        s.tick(t0);
        let st = state(&s, "a", t0);
        assert_eq!(st.state, ProcessState::Running);
        assert_eq!(st.pid, Some(1));

        // Crash right away: backoff of 5s.
        exit(&fake, 1, 3);
        s.tick(t0 + Duration::from_secs(1));
        let st = state(&s, "a", t0 + Duration::from_secs(1));
        assert_eq!(st.state, ProcessState::Backoff);
        assert_eq!(st.last_exit_code, Some(3));
        s.tick(t0 + Duration::from_secs(3));
        assert_eq!(fake.0.borrow().spawned.len(), 1);
        s.tick(t0 + Duration::from_secs(6));
        let st = state(&s, "a", t0 + Duration::from_secs(6));
        assert_eq!(st.state, ProcessState::Running);
        assert_eq!(st.restarts, 1);

        // Second quick crash doubles the delay.
        exit(&fake, 2, 1);
        s.tick(t0 + Duration::from_secs(7));
        s.tick(t0 + Duration::from_secs(13));
        assert_eq!(fake.0.borrow().spawned.len(), 2);
        s.tick(t0 + Duration::from_secs(17));
        assert_eq!(fake.0.borrow().spawned.len(), 3);
    }

    #[test]
    fn long_run_resets_failures() {
        let (mut s, fake) = sup(vec![proc_cfg("a")]);
        let t0 = Instant::now();
        s.tick(t0);
        exit(&fake, 1, 1);
        s.tick(t0 + Duration::from_secs(1));
        s.tick(t0 + Duration::from_secs(6)); // pid 2
        exit(&fake, 2, 1);
        let t1 = t0 + Duration::from_secs(6) + STABLE_RUN + Duration::from_secs(1);
        s.tick(t1);
        s.tick(t1 + Duration::from_secs(5));
        assert_eq!(state(&s, "a", t1).state, ProcessState::Running);
    }

    #[test]
    fn disable_and_remove_terminate() {
        let (mut s, fake) = sup(vec![proc_cfg("a"), proc_cfg("b")]);
        let t0 = Instant::now();
        s.tick(t0);
        let mut a = proc_cfg("a");
        a.enabled = false;
        s.apply_config(AppConfig {
            processes: vec![a],
            ..Default::default()
        });
        // b removed -> killed immediately
        assert_eq!(fake.0.borrow().procs[&2], Some(KILLED_EXIT_CODE));
        s.tick(t0);
        assert_eq!(fake.0.borrow().procs[&1], Some(KILLED_EXIT_CODE));
        assert_eq!(state(&s, "a", t0).state, ProcessState::Disabled);
        assert_eq!(s.status(t0).len(), 1);
    }

    #[test]
    fn changed_launch_settings_restart_process() {
        let (mut s, fake) = sup(vec![proc_cfg("a")]);
        let t0 = Instant::now();
        s.tick(t0);
        let mut a = proc_cfg("a");
        a.name = "renamed".into();
        s.apply_config(AppConfig {
            processes: vec![a.clone()],
            ..Default::default()
        });
        assert_eq!(fake.0.borrow().procs[&1], None, "rename must not restart");
        a.args = Some("--x".into());
        s.apply_config(AppConfig {
            processes: vec![a],
            ..Default::default()
        });
        assert_eq!(fake.0.borrow().procs[&1], Some(KILLED_EXIT_CODE));
        s.tick(t0);
        assert_eq!(state(&s, "a", t0).pid, Some(2));
    }

    #[test]
    fn stop_start_restart_commands() {
        let (mut s, fake) = sup(vec![proc_cfg("a")]);
        let t0 = Instant::now();
        s.tick(t0);
        s.stop("a").unwrap();
        s.tick(t0);
        assert_eq!(state(&s, "a", t0).state, ProcessState::Paused);
        assert_eq!(fake.0.borrow().spawned.len(), 1);
        s.start("a", t0).unwrap();
        assert_eq!(state(&s, "a", t0).state, ProcessState::Running);
        s.restart("a", t0).unwrap();
        let st = state(&s, "a", t0);
        assert_eq!(st.pid, Some(3));
        assert_eq!(st.restarts, 2);
        assert!(s.restart("zzz", t0).is_err());
        let resp = s.handle(Request::Stop { id: "nope".into() });
        assert!(!resp.ok);
        assert_eq!(resp.processes.unwrap().len(), 1);
    }

    #[test]
    fn waits_for_session() {
        let mut cfg = proc_cfg("a");
        cfg.run_as = Some(RunAs::Session);
        let (mut s, fake) = sup(vec![cfg]);
        fake.0.borrow_mut().no_session = true;
        let t0 = Instant::now();
        s.tick(t0);
        assert_eq!(state(&s, "a", t0).state, ProcessState::WaitingSession);
        fake.0.borrow_mut().no_session = false;
        s.tick(t0);
        assert_eq!(state(&s, "a", t0).state, ProcessState::Running);
    }

    #[test]
    fn launch_failure_reports_error_and_retries() {
        let (mut s, fake) = sup(vec![proc_cfg("a")]);
        fake.0.borrow_mut().fail = true;
        let t0 = Instant::now();
        s.tick(t0);
        let st = state(&s, "a", t0);
        assert_eq!(st.state, ProcessState::Error);
        assert_eq!(st.last_error.as_deref(), Some("boom"));
        assert!(st.next_attempt_at.is_some());
        fake.0.borrow_mut().fail = false;
        s.tick(t0 + Duration::from_secs(5));
        assert_eq!(state(&s, "a", t0).state, ProcessState::Running);
    }

    #[test]
    fn invalid_entry_is_not_launched() {
        let mut cfg = proc_cfg("a");
        cfg.run_as = Some(RunAs::User);
        let (mut s, fake) = sup(vec![cfg]);
        let t0 = Instant::now();
        s.tick(t0);
        assert_eq!(state(&s, "a", t0).state, ProcessState::Error);
        assert!(fake.0.borrow().spawned.is_empty());
    }

    #[test]
    fn adopts_running_instance_only_for_unique_paths() {
        let (mut s, fake) = sup(vec![proc_cfg("a")]);
        fake.0
            .borrow_mut()
            .foreign
            .insert(77, r"c:/APPS/a.exe".into());
        let t0 = Instant::now();
        s.tick(t0);
        assert_eq!(state(&s, "a", t0).pid, Some(77));
        assert!(fake.0.borrow().spawned.is_empty());

        let mut b = proc_cfg("b");
        b.path = proc_cfg("c").path;
        let mut c = proc_cfg("c");
        c.args = Some("--two".into());
        let (mut s, fake) = sup(vec![b, c]);
        fake.0.borrow_mut().foreign.insert(88, proc_cfg("c").path);
        s.tick(t0);
        assert_eq!(fake.0.borrow().spawned.len(), 2, "shared path: no adoption");
    }

    #[test]
    fn bad_config_file_keeps_previous_config() {
        let dir = std::env::temp_dir().join(format!("wdp-sup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let cfg = AppConfig {
            processes: vec![proc_cfg("a")],
            ..Default::default()
        };
        cfg.save(&path).unwrap();
        let mut s = Supervisor::new(Fake::default(), &path);
        s.reload(false);
        assert_eq!(s.status(Instant::now()).len(), 1);
        std::fs::write(&path, "{ not json").unwrap();
        s.reload(true);
        let resp = s.handle(Request::Status);
        assert!(resp.config_error.is_some());
        assert_eq!(resp.processes.unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
