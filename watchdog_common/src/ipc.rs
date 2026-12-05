//! Panel <-> service protocol over a named pipe.
//!
//! One request per connection: the client writes a single JSON line, the
//! service answers with a single JSON line and closes the pipe.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Runtime status of every configured process.
    Status,
    /// Re-read config.json now instead of waiting for the next check.
    Reload,
    /// Kill and immediately relaunch a process.
    Restart { id: String },
    /// Kill a process and keep it stopped until `Start` (or a service restart).
    Stop { id: String },
    /// Resume supervising a process stopped with `Stop`.
    Start { id: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<Vec<ProcessStatus>>,
    /// Problem loading config.json (the service keeps the last good config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Service version, so the panel can detect mismatches.
    #[serde(default)]
    pub version: String,
}

impl Response {
    pub fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            processes: None,
            config_error: None,
            version: String::new(),
        }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            ..Self::ok()
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    Running,
    /// Waiting before the next restart attempt.
    Backoff,
    /// `run_as = session` and nobody is logged on.
    WaitingSession,
    /// Stopped by the user from the panel.
    Paused,
    Disabled,
    /// Last launch attempt failed (see `last_error`).
    Error,
    Starting,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ProcessStatus {
    pub id: String,
    pub name: String,
    pub state: ProcessState,
    pub pid: Option<u32>,
    /// Unix timestamp (seconds) of the current run's start.
    pub started_at: Option<u64>,
    /// Restarts performed by the service since it started.
    pub restarts: u32,
    pub last_exit_code: Option<u32>,
    pub last_error: Option<String>,
    /// Unix timestamp (seconds) of the next restart attempt when in backoff.
    pub next_attempt_at: Option<u64>,
}

#[cfg(windows)]
pub mod client {
    //! Blocking named-pipe client.
    use super::{Request, Response};
    use crate::paths::PIPE_NAME;
    use std::io::{BufRead, BufReader, Write};
    use std::time::{Duration, Instant};

    /// ERROR_FILE_NOT_FOUND: no listening instance (service down, or between instances).
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    /// ERROR_PIPE_BUSY: every pipe instance is in use, retry shortly.
    const ERROR_PIPE_BUSY: i32 = 231;

    pub fn send(request: &Request) -> Result<Response, String> {
        let start = Instant::now();
        let mut pipe = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(PIPE_NAME)
            {
                Ok(f) => break f,
                Err(e) => {
                    let retry = match e.raw_os_error() {
                        Some(ERROR_PIPE_BUSY) => start.elapsed() < Duration::from_secs(3),
                        Some(ERROR_FILE_NOT_FOUND) => start.elapsed() < Duration::from_millis(300),
                        _ => false,
                    };
                    if !retry {
                        return Err(format!("service not reachable: {e}"));
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
        };
        let mut line = serde_json::to_string(request).map_err(|e| e.to_string())?;
        line.push('\n');
        pipe.write_all(line.as_bytes())
            .map_err(|e| format!("pipe write: {e}"))?;
        let mut reader = BufReader::new(pipe);
        let mut answer = String::new();
        reader
            .read_line(&mut answer)
            .map_err(|e| format!("pipe read: {e}"))?;
        serde_json::from_str(&answer).map_err(|e| format!("bad response: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_format() {
        assert_eq!(
            serde_json::to_string(&Request::Status).unwrap(),
            r#"{"cmd":"status"}"#
        );
        let r: Request = serde_json::from_str(r#"{"cmd":"restart","id":"x"}"#).unwrap();
        assert_eq!(r, Request::Restart { id: "x".into() });
    }

    #[test]
    fn response_roundtrip() {
        let mut resp = Response::ok();
        resp.processes = Some(vec![ProcessStatus {
            id: "1".into(),
            name: "n".into(),
            state: ProcessState::WaitingSession,
            pid: None,
            started_at: None,
            restarts: 2,
            last_exit_code: Some(1),
            last_error: None,
            next_attempt_at: None,
        }]);
        let s = serde_json::to_string(&resp).unwrap();
        assert!(s.contains("waiting_session"));
        assert_eq!(serde_json::from_str::<Response>(&s).unwrap(), resp);
    }
}
