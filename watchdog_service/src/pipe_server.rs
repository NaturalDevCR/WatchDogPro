//! Named pipe server answering panel/CLI requests.
//!
//! The pipe uses the default security descriptor for a pipe created by
//! LocalSystem: only administrators and SYSTEM can write to it, so only an
//! elevated panel can send commands.

use crate::supervisor::{ProcessOps, Supervisor};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use watchdog_common::paths::PIPE_NAME;
use watchdog_common::{Request, Response};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::core::PCWSTR;

const MAX_REQUEST: u64 = 64 * 1024;

/// Pipe handles may be used from any thread.
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

pub struct PipeServer {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PipeServer {
    pub fn start<O>(sup: Arc<Mutex<Supervisor<O>>>) -> std::io::Result<Self>
    where
        O: ProcessOps + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        // Create the first instance up front so squatting is detected early.
        let first = SendHandle(create_instance(true)?);
        let thread = std::thread::Builder::new()
            .name("pipe-server".into())
            .spawn(move || {
                let first = first;
                accept_loop(first.0, sup, stop2)
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Unblock ConnectNamedPipe with a dummy connection.
        let _ = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(PIPE_NAME);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn create_instance(first: bool) -> std::io::Result<HANDLE> {
    let name: Vec<u16> = PIPE_NAME.encode_utf16().chain(Some(0)).collect();
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(handle)
}

fn accept_loop<O>(mut pipe: HANDLE, sup: Arc<Mutex<Supervisor<O>>>, stop: Arc<AtomicBool>)
where
    O: ProcessOps + Send + 'static,
{
    loop {
        let connected = match unsafe { ConnectNamedPipe(pipe, None) } {
            Ok(()) => true,
            Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
        };
        if stop.load(Ordering::SeqCst) {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            return;
        }
        // Have the next instance listening before serving this client.
        let next = loop {
            match create_instance(false) {
                Ok(h) => break h,
                Err(e) => {
                    log::error!("cannot create pipe instance: {e}");
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    if stop.load(Ordering::SeqCst) {
                        unsafe {
                            let _ = CloseHandle(pipe);
                        }
                        return;
                    }
                }
            }
        };
        if connected {
            // The File takes ownership of the handle and closes it on drop.
            let file = unsafe { File::from_raw_handle(pipe.0) };
            let sup = sup.clone();
            let _ = std::thread::Builder::new()
                .name("pipe-client".into())
                .spawn(move || serve(file, &sup));
        } else {
            unsafe {
                let _ = CloseHandle(pipe);
            }
        }
        pipe = next;
    }
}

fn serve<O: ProcessOps>(file: File, sup: &Mutex<Supervisor<O>>) {
    let mut reader = BufReader::new(std::io::Read::take(&file, MAX_REQUEST));
    let mut line = String::new();
    let response = match reader.read_line(&mut line) {
        Ok(0) => return,
        Ok(_) => match serde_json::from_str::<Request>(&line) {
            Ok(req) => match sup.lock() {
                Ok(mut s) => s.handle(req),
                Err(_) => Response::err("internal error"),
            },
            Err(e) => Response::err(format!("bad request: {e}")),
        },
        Err(e) => {
            log::debug!("pipe read failed: {e}");
            return;
        }
    };
    let mut out = serde_json::to_string(&response).unwrap_or_else(|_| "{\"ok\":false}".into());
    out.push('\n');
    let mut file = file;
    let _ = file.write_all(out.as_bytes());
    // FlushFileBuffers: wait until the client has read the answer before the
    // handle is closed, otherwise the unread data could be discarded.
    let _ = file.sync_all();
}
