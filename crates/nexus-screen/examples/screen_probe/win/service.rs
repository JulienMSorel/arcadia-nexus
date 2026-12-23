//! The temporary service: installed by the terminal, it starts the helper
//! in the session on the screen with a copy of its own LocalSystem token,
//! watches over it, and ends when the terminal says so, goes away, or
//! takes too long.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{Owned, Result as WinResult, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
    TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, OpenProcess, OpenProcessToken, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, PROCESS_INFORMATION,
    PROCESS_SYNCHRONIZE, STARTUPINFOW,
};
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use super::{code, system, wide, Shared, LONGEST_RUN};
use crate::cli::{self, Command};
use crate::facts::Facts;

/// Not the real service's name (`ArcadiaNexus`), which stays untouched.
pub const NAME: &str = "ArcadiaNexusScreenProbe";

const MISSING: i32 = 1060; // ERROR_SERVICE_DOES_NOT_EXIST
const BEING_REMOVED: i32 = 1072; // ERROR_SERVICE_MARKED_FOR_DELETE

fn os_code(e: &windows_service::Error) -> Option<i32> {
    match e {
        windows_service::Error::Winapi(io) => io.raw_os_error(),
        _ => None,
    }
}

fn describe(e: &windows_service::Error) -> String {
    match os_code(e) {
        Some(code) => format!("service manager, error {code}"),
        None => "service manager".into(),
    }
}

// ---------------------------------------------------- from the terminal

/// Creates and starts the service. It never starts by itself.
pub fn install(exe: &Path, folder: &Path) -> Result<(), String> {
    let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, access).map_err(|e| describe(&e))?;
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: "Arcadia Nexus screen probe (temporary)".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::OnDemand,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_path_buf(),
        launch_arguments: vec![
            "service".into(),
            "--folder".into(),
            folder.into(),
            "--parent".into(),
            std::process::id().to_string().into(),
        ],
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };
    let service = manager
        .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
        .map_err(|e| describe(&e))?;
    let _ = service
        .set_description("Temporary test of Arcadia Nexus. Remove it with: screen_probe clean");
    service.start(&[] as &[&OsStr]).map_err(|e| describe(&e))
}

/// Stops and deletes the service. Fine when there is none.
pub fn remove() -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| describe(&e))?;
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let service = match manager.open_service(NAME, access) {
        Ok(service) => service,
        Err(e) if matches!(os_code(&e), Some(MISSING)) => return Ok(()),
        Err(e) => return Err(describe(&e)),
    };
    let until = Instant::now() + Duration::from_secs(15);
    let mut stopped = false;
    while !stopped && Instant::now() < until {
        match service.query_status() {
            Ok(s) if s.current_state == ServiceState::Stopped => stopped = true,
            Ok(_) => {
                let _ = service.stop();
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(_) => break,
        }
    }
    let deleted = match service.delete() {
        Ok(()) => Ok(()),
        // The service already asked for it itself.
        Err(e) if matches!(os_code(&e), Some(BEING_REMOVED)) => Ok(()),
        Err(e) => Err(describe(&e)),
    };
    drop(service);
    if !stopped {
        return Err("the service did not stop".into());
    }
    deleted?;
    // Windows forgets it when the last handle to it closes.
    while Instant::now() < until {
        match manager.open_service(NAME, ServiceAccess::QUERY_STATUS) {
            Err(e) if matches!(os_code(&e), Some(MISSING)) => return Ok(()),
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    Err("the service is still being removed".into())
}

// --------------------------------------------------- inside the service

static STATUS: OnceLock<ServiceStatusHandle> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);

define_windows_service!(ffi_service_main, service_main);

/// Hands this process to Windows' service manager. Fails (exit code 1)
/// when a person starts it by hand.
pub fn dispatch() -> i32 {
    service_dispatcher::start(NAME, ffi_service_main)
        .is_err()
        .into()
}

fn set_state(state: ServiceState) {
    if let Some(handle) = STATUS.get() {
        let _ = handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(5),
            process_id: None,
        });
    }
}

fn service_main(_: Vec<OsString>) {
    let handler = |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            STOP.store(true, SeqCst);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(NAME, handler) else {
        return;
    };
    let _ = STATUS.set(handle);
    set_state(ServiceState::Running);
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(Command::Service { folder, parent }) = cli::parse(&args).map(|c| c.command) {
        watch(&Shared(folder), parent);
    }
    set_state(ServiceState::Stopped);
}

/// Starts the helper and stays until something ends the test.
fn watch(shared: &Shared, parent: u32) {
    let begin = Instant::now();
    let terminal = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent) }
        .map(|h| unsafe { Owned::new(h) });
    let helper = match start_helper(shared.path()) {
        Ok(helper) => helper,
        Err(e) => {
            let mut facts = Facts::default();
            facts.set("error", code(&e));
            let _ = shared.write("failed", &facts);
            return;
        }
    };
    let ended = |process: HANDLE| unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0;
    let terminal_gone = || terminal.as_ref().map_or(true, |t| ended(**t));
    while !STOP.load(SeqCst)
        && begin.elapsed() < LONGEST_RUN
        && !ended(*helper.process)
        && !terminal_gone()
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    // The helper gets a moment to finish; closing the job ends it anyway.
    let _ = shared.write("stop", &Facts::default());
    unsafe { WaitForSingleObject(*helper.process, 1500) };
    drop(helper);
    if terminal_gone() {
        // Nobody is left to clean up: remove the pictures and the service.
        // This running program itself stays until `screen_probe clean`.
        let entries = std::fs::read_dir(shared.path()).into_iter().flatten();
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
        if let Ok(manager) =
            ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        {
            if let Ok(service) = manager.open_service(NAME, ServiceAccess::DELETE) {
                let _ = service.delete();
            }
        }
    }
}

struct Helper {
    process: Owned<HANDLE>,
    /// Closing it ends the helper, also when this service crashes.
    _job: Owned<HANDLE>,
}

fn start_helper(folder: &Path) -> WinResult<Helper> {
    unsafe {
        let mut own = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
            &mut own,
        )?;
        let own = Owned::new(own);
        let mut token = HANDLE::default();
        DuplicateTokenEx(
            *own,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        )?;
        let token = Owned::new(token);
        let session = system::console_session();
        SetTokenInformation(
            *token,
            TokenSessionId,
            (&raw const session).cast(),
            size_of::<u32>() as u32,
        )?;

        let job = Owned::new(CreateJobObjectW(None, PCWSTR::null())?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            *job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )?;

        let exe = std::env::current_exe().map_err(|_| windows::core::Error::from_thread())?;
        let mut command = wide(&format!(
            "\"{}\" helper --folder \"{}\"",
            exe.display(),
            folder.display()
        ));
        let mut desktop = wide("winsta0\\default");
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            Some(*token),
            PCWSTR(wide(&exe.display().to_string()).as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_SUSPENDED,
            None,
            PCWSTR::null(),
            &startup,
            &mut started,
        )?;
        let process = Owned::new(started.hProcess);
        let thread = Owned::new(started.hThread);
        // Suspended until it is in the job, so it cannot escape it.
        if let Err(e) = AssignProcessToJobObject(*job, *process) {
            let _ = TerminateProcess(*process, 1);
            return Err(e);
        }
        ResumeThread(*thread);
        Ok(Helper { process, _job: job })
    }
}
