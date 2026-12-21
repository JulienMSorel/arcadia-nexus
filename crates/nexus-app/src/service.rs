//! The Windows service `ArcadiaNexus`: `service install|uninstall|start|stop`
//! (administrator), and `service run`, the command line Windows starts the
//! service with. The service runs as LocalSystem, starts with Windows and
//! runs the same agent loop as `ArcadiaNexus.exe run`; it has no console,
//! so what `run` prints goes to `agent.log` in the data folder.
//!
//! Pure parts (service name, its command line, Windows error codes to
//! texts) are tested here; talking to the Service Control Manager is
//! Windows-only I/O.

use std::path::Path;

use crate::cli::Common;
use crate::i18n::Texts;

/// The service's name (`sc query ArcadiaNexus`).
pub const SERVICE_NAME: &str = "ArcadiaNexus";

/// The arguments Windows starts the service with.
pub fn launch_arguments(common: &Common) -> Vec<String> {
    let mut args = vec!["service".to_string(), "run".to_string()];
    if let Some(dir) = &common.data_dir {
        args.push("--data-dir".into());
        args.push(dir.display().to_string());
    }
    if let Some(lang) = common.lang {
        args.push("--lang".into());
        args.push(lang.code().into());
    }
    args
}

/// The whole command line, as `sc qc` shows it.
pub fn command_line(exe: &Path, common: &Common) -> String {
    std::iter::once(exe.display().to_string())
        .chain(launch_arguments(common))
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The text for a Windows error code from the service manager, when there
/// is a specific one.
pub fn error_key(os_code: Option<i32>) -> Option<&'static str> {
    match os_code? {
        5 => Some("service.needs_admin"),        // ERROR_ACCESS_DENIED
        1056 => Some("service.already_running"), // ERROR_SERVICE_ALREADY_RUNNING
        1060 => Some("service.missing"),         // ERROR_SERVICE_DOES_NOT_EXIST
        1062 => Some("service.not_running"),     // ERROR_SERVICE_NOT_ACTIVE
        1072 => Some("service.being_removed"),   // ERROR_SERVICE_MARKED_FOR_DELETE
        1073 => Some("service.exists"),          // ERROR_SERVICE_EXISTS
        1063 => Some("service.run_by_windows"),  // ERROR_FAILED_SERVICE_CONTROLLER_CONNECT
        _ => None,
    }
}

/// A sentence for an OS error.
pub fn error_text(t: &Texts, os_code: Option<i32>, detail: &str) -> String {
    match error_key(os_code) {
        Some(key) => t.t(key),
        None => t.tf("service.error", &[("detail", detail)]),
    }
}

#[cfg(windows)]
pub use windows_impl::{dispatch, install, start, stop, uninstall};

#[cfg(not(windows))]
mod other {
    use super::*;

    pub fn install(t: &Texts, _: &Common, _: bool) -> Result<Vec<String>, String> {
        Err(t.t("service.not_windows"))
    }
    pub fn uninstall(t: &Texts) -> Result<Vec<String>, String> {
        Err(t.t("service.not_windows"))
    }
    pub fn start(t: &Texts) -> Result<Vec<String>, String> {
        Err(t.t("service.not_windows"))
    }
    pub fn stop(t: &Texts) -> Result<Vec<String>, String> {
        Err(t.t("service.not_windows"))
    }
    pub fn dispatch(t: &Texts) -> Result<(), String> {
        Err(t.t("service.not_windows"))
    }
}
#[cfg(not(windows))]
pub use other::{dispatch, install, start, stop, uninstall};

#[cfg(windows)]
mod windows_impl {
    use std::ffi::{OsStr, OsString};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
        ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{
        self, ServiceControlHandlerResult, ServiceStatusHandle,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    use super::*;

    fn os_error(t: &Texts, e: &windows_service::Error) -> String {
        let code = match e {
            windows_service::Error::Winapi(io) => io.raw_os_error(),
            _ => None,
        };
        let detail = match e {
            windows_service::Error::Winapi(io) => io.to_string(),
            other => other.to_string(),
        };
        error_text(t, code, &detail)
    }

    fn manager(t: &Texts, access: ServiceManagerAccess) -> Result<ServiceManager, String> {
        ServiceManager::local_computer(None::<&str>, access).map_err(|e| os_error(t, &e))
    }

    /// Installs the service (auto start, LocalSystem, restart on failure).
    /// `joined` says whether this data folder already has a device.
    pub fn install(t: &Texts, common: &Common, joined: bool) -> Result<Vec<String>, String> {
        let exe = std::env::current_exe()
            .map_err(|e| t.tf("service.error", &[("detail", &e.to_string())]))?;
        let manager = manager(
            t,
            ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        )?;
        let info = ServiceInfo {
            name: OsString::from(SERVICE_NAME),
            display_name: OsString::from(t.t("service.display_name")),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.clone(),
            launch_arguments: launch_arguments(common)
                .into_iter()
                .map(OsString::from)
                .collect(),
            dependencies: vec![],
            account_name: None,
            account_password: None,
        };
        let service = manager
            .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
            .map_err(|e| os_error(t, &e))?;
        let _ = service.set_description(t.t("service.description"));
        let restart = |secs| ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: Duration::from_secs(secs),
        };
        let _ = service.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(10), restart(30), restart(60)]),
        });
        let mut lines = vec![
            t.tf("service.installed", &[("name", SERVICE_NAME)]),
            t.tf(
                "service.command",
                &[("command", &command_line(&exe, common))],
            ),
        ];
        // Shared folders need an inbound rule: Windows never asks for a
        // service. Not worth failing the install over.
        lines.push(match crate::files::firewall::allow(&exe) {
            Ok(()) => t.t("service.firewall.added"),
            Err(e) => t.tf("service.firewall.failed", &[("detail", &e)]),
        });
        if !joined {
            lines.push(t.t("service.not_joined"));
        }
        Ok(lines)
    }

    pub fn uninstall(t: &Texts) -> Result<Vec<String>, String> {
        let manager = manager(t, ServiceManagerAccess::CONNECT)?;
        let service = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
            )
            .map_err(|e| os_error(t, &e))?;
        let status = service.query_status().map_err(|e| os_error(t, &e))?;
        if status.current_state != ServiceState::Stopped {
            let _ = service.stop();
            wait_for(&service, ServiceState::Stopped);
        }
        service.delete().map_err(|e| os_error(t, &e))?;
        crate::files::firewall::remove();
        Ok(vec![
            t.t("service.uninstalled"),
            t.t("service.firewall.removed"),
        ])
    }

    pub fn start(t: &Texts) -> Result<Vec<String>, String> {
        let manager = manager(t, ServiceManagerAccess::CONNECT)?;
        let service = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::START | ServiceAccess::QUERY_STATUS,
            )
            .map_err(|e| os_error(t, &e))?;
        service
            .start(&[] as &[&OsStr])
            .map_err(|e| os_error(t, &e))?;
        wait_for(&service, ServiceState::Running);
        Ok(vec![t.t("service.started")])
    }

    pub fn stop(t: &Texts) -> Result<Vec<String>, String> {
        let manager = manager(t, ServiceManagerAccess::CONNECT)?;
        let service = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::STOP | ServiceAccess::QUERY_STATUS,
            )
            .map_err(|e| os_error(t, &e))?;
        service.stop().map_err(|e| os_error(t, &e))?;
        wait_for(&service, ServiceState::Stopped);
        Ok(vec![t.t("service.stopped")])
    }

    fn wait_for(service: &windows_service::service::Service, state: ServiceState) {
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until {
            match service.query_status() {
                Ok(s) if s.current_state == state => return,
                Ok(_) => std::thread::sleep(Duration::from_millis(250)),
                Err(_) => return,
            }
        }
    }

    // ------------------------------------------------- inside the service

    static STATUS: OnceLock<ServiceStatusHandle> = OnceLock::new();

    define_windows_service!(ffi_service_main, service_main);

    /// Hands this process to the Service Control Manager; returns when the
    /// service ends. Fails when not started by Windows.
    pub fn dispatch(t: &Texts) -> Result<(), String> {
        service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|e| os_error(t, &e))
    }

    fn set_state(state: ServiceState, exit_code: u32) {
        if let Some(handle) = STATUS.get() {
            let _ = handle.set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: state,
                controls_accepted: if state == ServiceState::Running {
                    ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
                } else {
                    ServiceControlAccept::empty()
                },
                exit_code: ServiceExitCode::Win32(exit_code),
                checkpoint: 0,
                wait_hint: Duration::from_secs(5),
                process_id: None,
            });
        }
    }

    fn service_main(_arguments: Vec<OsString>) {
        let handler = |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                crate::service_stopping();
                set_state(ServiceState::Stopped, 0);
                // The tunnels and the adapter go away with the process.
                std::process::exit(0);
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let Ok(handle) = service_control_handler::register(SERVICE_NAME, handler) else {
            return;
        };
        let _ = STATUS.set(handle);
        set_state(ServiceState::Running, 0);
        // Runs until the agent fails (or the handler above exits).
        let failed = crate::service_agent();
        set_state(ServiceState::Stopped, if failed { 1 } else { 0 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use std::path::PathBuf;

    #[test]
    fn windows_starts_the_service_with_its_folder_and_language() {
        assert_eq!(launch_arguments(&Common::default()), ["service", "run"]);
        let common = Common {
            data_dir: Some(PathBuf::from("D:\\Nexus data")),
            lang: Some(Lang::Es),
        };
        assert_eq!(
            launch_arguments(&common),
            [
                "service",
                "run",
                "--data-dir",
                "D:\\Nexus data",
                "--lang",
                "es"
            ]
        );
        assert_eq!(
            command_line(
                Path::new("C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe"),
                &common
            ),
            "\"C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe\" service run --data-dir \
             \"D:\\Nexus data\" --lang es"
        );
    }

    #[test]
    fn windows_errors_become_clear_sentences() {
        let t = Texts::new(Lang::Es);
        assert!(error_text(&t, Some(5), "denied").contains("administrador"));
        assert!(error_text(&t, Some(1073), "").contains("service uninstall"));
        assert!(error_text(&t, Some(1060), "").contains("service install"));
        assert_eq!(error_key(Some(1056)), Some("service.already_running"));
        assert_eq!(error_key(Some(1062)), Some("service.not_running"));
        assert_eq!(error_key(Some(1072)), Some("service.being_removed"));
        assert_eq!(error_key(Some(1063)), Some("service.run_by_windows"));
        assert_eq!(error_key(Some(2)), None);
        assert_eq!(error_key(None), None);
        let en = Texts::new(Lang::En);
        assert_eq!(
            error_text(&en, Some(2), "file not found"),
            "Windows service error: file not found"
        );
        assert!(error_text(&en, Some(5), "").contains("administrator"));
    }
}
