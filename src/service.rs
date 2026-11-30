#[cfg(windows)]
use crate::account::AccountStore;
#[cfg(windows)]
use crate::server;
use std::path::PathBuf;

pub const DEFAULT_SERVICE_NAME: &str = "DropbearWin";

#[cfg(not(windows))]
pub fn run_service(
    _service_name: &str,
    _bind_addr: &str,
    _port: u16,
    _data_dir: Option<PathBuf>,
) -> Result<(), String> {
    Err("Windows SCM service mode is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn install_service(_service_name: &str, _port: u16) -> Result<(), String> {
    Err("Windows SCM service installation is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn uninstall_service(_service_name: &str) -> Result<(), String> {
    Err("Windows SCM service removal is only supported on Windows".to_string())
}

#[cfg(windows)]
mod win_scm {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Mutex, OnceLock};
    use tokio::sync::oneshot;
    use windows_sys::Win32::Foundation::{GetLastError, NO_ERROR};
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
        OpenServiceW, RegisterServiceCtrlHandlerExW, SetServiceStatus,
        StartServiceCtrlDispatcherW, StartServiceW, SC_MANAGER_ALL_ACCESS, SERVICE_ACCEPT_SHUTDOWN,
        SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_RUNNING,
        SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED,
        SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };

    struct ServiceConfig {
        service_name: String,
        bind_addr: String,
        port: u16,
        data_dir: Option<PathBuf>,
    }

    static SVC_CFG: OnceLock<ServiceConfig> = OnceLock::new();
    static STATUS_HANDLE: Mutex<isize> = Mutex::new(0);
    static SHUTDOWN_TX: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn set_status(state: u32, exit_code: u32, wait_hint: u32) {
        let h = *STATUS_HANDLE.lock().unwrap() as SERVICE_STATUS_HANDLE;
        if h.is_null() {
            return;
        }
        let controls = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint,
        };
        unsafe {
            SetServiceStatus(h, &status);
        }
    }

    unsafe extern "system" fn ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut core::ffi::c_void,
        _context: *mut core::ffi::c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                set_status(SERVICE_STOP_PENDING, NO_ERROR, 5000);
                if let Some(tx) = SHUTDOWN_TX.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR,
            _ => NO_ERROR,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        let cfg = match SVC_CFG.get() {
            Some(c) => c,
            None => return,
        };
        let name_w = to_wide(&cfg.service_name);
        let h = RegisterServiceCtrlHandlerExW(
            name_w.as_ptr(),
            Some(ctrl_handler),
            std::ptr::null_mut(),
        );
        if h.is_null() {
            return;
        }
        *STATUS_HANDLE.lock().unwrap() = h as isize;
        set_status(SERVICE_START_PENDING, NO_ERROR, 5000);

        let (tx, rx) = oneshot::channel::<()>();
        *SHUTDOWN_TX.lock().unwrap() = Some(tx);

        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(_) => {
                set_status(SERVICE_STOPPED, 1, 0);
                return;
            }
        };

        let accounts = match AccountStore::new(cfg.data_dir.clone()) {
            Ok(a) => a,
            Err(_) => {
                set_status(SERVICE_STOPPED, 1, 0);
                return;
            }
        };
        if accounts.load_account().is_err() {
            set_status(SERVICE_STOPPED, 1, 0);
            return;
        }

        set_status(SERVICE_RUNNING, NO_ERROR, 0);
        let res = rt.block_on(server::run_ssh_server_with_shutdown(
            &cfg.bind_addr,
            cfg.port,
            accounts,
            async {
                let _ = rx.await;
            },
        ));
        let exit_code = if res.is_ok() { NO_ERROR } else { 1 };
        set_status(SERVICE_STOPPED, exit_code, 0);
    }

    pub fn run_service(
        service_name: &str,
        bind_addr: &str,
        port: u16,
        data_dir: Option<PathBuf>,
    ) -> Result<(), String> {
        let _ = SVC_CFG.set(ServiceConfig {
            service_name: service_name.to_string(),
            bind_addr: bind_addr.to_string(),
            port,
            data_dir,
        });
        let mut name_w = to_wide(service_name);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name_w.as_mut_ptr(),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: std::ptr::null_mut(),
                lpServiceProc: None,
            },
        ];
        unsafe {
            if StartServiceCtrlDispatcherW(table.as_ptr()) == 0 {
                return Err(format!(
                    "StartServiceCtrlDispatcherW failed: error {}",
                    GetLastError()
                ));
            }
        }
        Ok(())
    }

    pub fn install_service(service_name: &str, port: u16) -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current_exe: {}", e))?;
        let bin_path = if port == 22 {
            format!("\"{}\" \"--service\" \"{}\"", exe.display(), service_name)
        } else {
            format!(
                "\"{}\" \"--service\" \"{}\" \"--port\" \"{}\"",
                exe.display(),
                service_name,
                port
            )
        };
        let name_w = to_wide(service_name);
        let disp_w = to_wide("DropbearWin SSH Server (Rust next)");
        let bin_w = to_wide(&bin_path);

        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
            if scm.is_null() {
                return Err(format!(
                    "OpenSCManagerW failed: error {} (run as Administrator)",
                    GetLastError()
                ));
            }
            let svc = CreateServiceW(
                scm,
                name_w.as_ptr(),
                disp_w.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                bin_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
            );
            if svc.is_null() {
                let err = GetLastError();
                CloseServiceHandle(scm);
                return Err(format!("CreateServiceW failed: error {}", err));
            }
            let _ = StartServiceW(svc, 0, std::ptr::null());
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
        }
        Ok(())
    }

    pub fn uninstall_service(service_name: &str) -> Result<(), String> {
        let name_w = to_wide(service_name);
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
            if scm.is_null() {
                return Err(format!(
                    "OpenSCManagerW failed: error {} (run as Administrator)",
                    GetLastError()
                ));
            }
            let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_ALL_ACCESS);
            if svc.is_null() {
                let err = GetLastError();
                CloseServiceHandle(scm);
                return Err(format!("OpenServiceW('{}') failed: error {}", service_name, err));
            }
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut st);
            let ok = DeleteService(svc);
            let err = GetLastError();
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
            if ok == 0 {
                return Err(format!("DeleteService failed: error {}", err));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use win_scm::{install_service, run_service, uninstall_service};
