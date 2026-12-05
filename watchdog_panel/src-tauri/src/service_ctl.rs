//! Start/stop/query the WatchDogPro Windows service.

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::time::{Duration, Instant};
    use watchdog_common::SERVICE_NAME;
    use windows_service::service::{Service, ServiceAccess, ServiceState};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    fn open(access: ServiceAccess) -> Result<Option<Service>, String> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|e| e.to_string())?;
        match manager.open_service(SERVICE_NAME, access) {
            Ok(s) => Ok(Some(s)),
            Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(1060) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn wait(service: &Service, wanted: ServiceState, timeout: Duration) -> Result<(), String> {
        let start = Instant::now();
        loop {
            let state = service
                .query_status()
                .map_err(|e| e.to_string())?
                .current_state;
            if state == wanted {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(format!("timeout waiting for the service ({state:?})"));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    pub fn state() -> String {
        match open(ServiceAccess::QUERY_STATUS) {
            Ok(None) => "not_installed".into(),
            Ok(Some(s)) => match s.query_status().map(|st| st.current_state) {
                Ok(ServiceState::Running) => "running".into(),
                Ok(ServiceState::Stopped) => "stopped".into(),
                Ok(ServiceState::StartPending) => "start_pending".into(),
                Ok(ServiceState::StopPending) => "stop_pending".into(),
                _ => "unknown".into(),
            },
            Err(_) => "unknown".into(),
        }
    }

    pub fn start() -> Result<(), String> {
        let s = open(ServiceAccess::QUERY_STATUS | ServiceAccess::START)?
            .ok_or("service is not installed")?;
        let current = s.query_status().map_err(|e| e.to_string())?.current_state;
        if current != ServiceState::Running {
            s.start(&[] as &[&OsStr]).map_err(|e| e.to_string())?;
        }
        wait(&s, ServiceState::Running, Duration::from_secs(20))
    }

    pub fn stop() -> Result<(), String> {
        let s = open(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP)?
            .ok_or("service is not installed")?;
        let current = s.query_status().map_err(|e| e.to_string())?.current_state;
        if current != ServiceState::Stopped {
            s.stop().map_err(|e| e.to_string())?;
        }
        wait(&s, ServiceState::Stopped, Duration::from_secs(30))
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn state() -> String {
        "not_installed".into()
    }
    pub fn start() -> Result<(), String> {
        Err("Windows only".into())
    }
    pub fn stop() -> Result<(), String> {
        Err("Windows only".into())
    }
}

pub use imp::{start, state, stop};
