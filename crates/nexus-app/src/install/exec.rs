//! The installer's I/O: what the first start finds, the handover and
//! result files, starting the elevated steps, and the steps themselves
//! (join, copy, `wintun.dll`, service, shortcut, uninstall). The decisions
//! are in the pure parent module.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nexus_core::config::Config;

use super::{
    cleanup_command, coord_fail_kind, decide, install_plan, is_own_dir, paths, same_path,
    sha256_hex, shortcut_command, uninstall_plan, wintun_source, Elevated, FailKind, Failure,
    Handover, InstallFacts, Internal, Launch, LaunchFacts, Paths, PlanError, Progress,
    ServiceState, Spawn, Stage, Step, UninstallFacts, UninstallStep, EXIT_FAILED, EXIT_OK, WINTUN,
};
use crate::cli::{self, Command};
use crate::i18n::{Lang, Texts};
use crate::store::DataDir;

/// `CREATE_NO_WINDOW`: child consoles stay hidden.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The install paths on this PC.
pub fn this_pc_paths() -> Option<Paths> {
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let pd = std::env::var_os("ProgramData").map(PathBuf::from);
    paths(pf.as_deref(), pd.as_deref())
}

/// The path with links resolved, or as given when it does not exist.
pub fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Whether `a` and `b` are the same file on this PC.
pub fn same_file(a: &Path, b: &Path) -> bool {
    same_path(&canonical(a), &canonical(b))
}

/// A `Command` for a helper process: no console window.
fn command(program: &Path) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Starts `exe` with `args` as a separate program (not waited for).
pub fn launch(exe: &Path, args: &[&str]) -> std::io::Result<()> {
    std::process::Command::new(exe)
        .args(args)
        .current_dir(exe.parent().unwrap_or(Path::new(".")))
        .spawn()
        .map(drop)
}

/// The `ArcadiaNexus` service on this PC.
#[cfg(windows)]
pub fn service_state() -> ServiceState {
    use windows_service::service::{ServiceAccess, ServiceState as Win};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    let Ok(manager) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
    else {
        return ServiceState::Missing;
    };
    let Ok(service) =
        manager.open_service(crate::service::SERVICE_NAME, ServiceAccess::QUERY_STATUS)
    else {
        return ServiceState::Missing;
    };
    match service.query_status() {
        Ok(s) if s.current_state == Win::Stopped => ServiceState::Stopped,
        Ok(_) => ServiceState::Running,
        Err(_) => ServiceState::Stopped,
    }
}

#[cfg(not(windows))]
pub fn service_state() -> ServiceState {
    ServiceState::Missing
}

/// What `<exe> version` prints (the installed copy's version).
pub fn installed_version(exe: &Path) -> Option<String> {
    let out = command(exe).arg("version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

// --------------------------------------------------------------- first run

/// The first-run decision for a start without arguments (P2-05). `None`:
/// open the normal window. `Some`: this start was handled (the join
/// window ran, or the installed copy was started).
pub fn first_run(no_args: bool, data: &DataDir, lang: Lang, config: &Config) -> Option<ExitCode> {
    if !no_args {
        return None;
    }
    let pc = this_pc_paths();
    let exe = std::env::current_exe().ok();
    let installed = pc.as_ref().is_some_and(|p| p.exe.exists());
    let running_installed = match (&pc, &exe) {
        (Some(p), Some(e)) => installed && same_file(e, &p.exe),
        _ => false,
    };
    let joined = data.device_path().exists();
    let mut facts = LaunchFacts {
        no_args,
        joined,
        installed,
        running_installed,
        service_exists: service_state() != ServiceState::Missing,
        installed_version: None,
    };
    if installed && joined && !running_installed {
        facts.installed_version = pc.as_ref().and_then(|p| installed_version(&p.exe));
    }
    let mode = match decide(&facts, nexus_core::version()) {
        Launch::Normal => return None,
        Launch::OpenInstalled => {
            let p = pc?;
            return match launch(&p.exe, &[]) {
                Ok(()) => Some(ExitCode::SUCCESS),
                // Could not start it: show this copy's window instead.
                Err(_) => None,
            };
        }
        Launch::Join => crate::gui::join::Mode::Join,
        Launch::Reinstall => crate::gui::join::Mode::Reinstall,
        Launch::OfferUpdate { installed } => crate::gui::join::Mode::Update { installed },
    };
    #[cfg(windows)]
    crate::platform::detach_own_console();
    let result = crate::gui::join::run(crate::gui::join::Options {
        mode,
        lang,
        theme: crate::theme::ThemeId::from_config(&config.theme),
        computer_name: std::env::var("COMPUTERNAME").ok(),
    });
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(detail) => {
            eprintln!(
                "{}",
                Texts::new(lang).tf("app.window.error", &[("detail", &detail)])
            );
            ExitCode::FAILURE
        }
    })
}

/// Whether an install from this exe can find a `wintun.dll` (checked in
/// the window before asking for administrator rights).
pub fn wintun_available() -> bool {
    let next = next_to_exe_wintun();
    let installed = this_pc_paths().is_some_and(|p| p.wintun.exists());
    wintun_source(WINTUN.is_some(), next, installed) != super::WintunSource::Missing
}

/// A `wintun.dll` next to the running exe.
fn next_to_exe_wintun() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dll = nexus_net::adapter::wintun_dll_path(&exe);
    dll.is_file().then_some(dll)
}

// ------------------------------------------------------ handover / result

fn nonce() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos() as u64;
    nanos ^ (u64::from(std::process::id()) << 32)
}

/// Creates a new empty file (never an existing one or a link).
fn create_new(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Writes the handover file: created empty, limited to this user,
/// Administrators and SYSTEM, and only then filled with the code.
fn write_handover(path: &Path, handover: &Handover) -> Result<(), String> {
    create_new(path).map_err(|e| e.to_string())?;
    if let Err(e) = crate::store::restrict_access(path) {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    if let Err(e) = file.write_all(handover.to_text().as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e.to_string());
    }
    Ok(())
}

/// Prepares an elevated install: the handover file (when joining) and an
/// empty result file. Remove them with [`finish`].
pub fn prepare_install(handover: Option<&Handover>, lang: Lang) -> Result<Internal, String> {
    let temp = std::env::temp_dir();
    let (pid, n) = (std::process::id(), nonce());
    let result = super::result_path(&temp, pid, n);
    create_new(&result).map_err(|e| e.to_string())?;
    let handover_path = match handover {
        Some(h) => {
            let p = super::handover_path(&temp, pid, n);
            if let Err(e) = write_handover(&p, h) {
                let _ = std::fs::remove_file(&result);
                return Err(e);
            }
            Some(p)
        }
        None => None,
    };
    Ok(Internal::Install {
        handover: handover_path,
        result,
        lang: Some(lang),
    })
}

/// Prepares an elevated uninstall (an empty result file).
pub fn prepare_uninstall(delete_data: bool, lang: Lang) -> Result<Internal, String> {
    let result = super::result_path(&std::env::temp_dir(), std::process::id(), nonce());
    create_new(&result).map_err(|e| e.to_string())?;
    Ok(Internal::Uninstall {
        delete_data,
        result,
        lang: Some(lang),
    })
}

/// Starts the elevated step and waits for it (blocks: use a thread).
pub fn run_elevated(internal: &Internal) -> Elevated {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => return Elevated::NotStarted(e.to_string()),
    };
    #[cfg(windows)]
    {
        super::elevate::run_as_admin(&exe, &super::command_line(&internal.args()))
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, internal);
        Elevated::NotStarted("Windows only".into())
    }
}

/// The last progress the elevated step wrote.
pub fn read_progress(internal: &Internal) -> Option<Progress> {
    let text = std::fs::read_to_string(internal.result()).ok()?;
    Progress::parse(&text)
}

/// Removes what [`prepare_install`] created: the handover file, if the
/// elevated step did not get to it (UAC refused: nothing is left behind),
/// and the result file.
pub fn finish(internal: &Internal) {
    if let Internal::Install {
        handover: Some(h), ..
    } = internal
    {
        let _ = std::fs::remove_file(h);
    }
    let _ = std::fs::remove_file(internal.result());
}

// ---------------------------------------------------------- elevated side

/// Writes the result file the window reads. Only an existing regular file
/// named like a result file is written (the window created it).
fn report(result: &Path, progress: &Progress) {
    let regular = std::fs::symlink_metadata(result).is_ok_and(|m| m.file_type().is_file());
    if !regular || !super::is_result_file(result) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(result)
    {
        let _ = f.write_all(progress.to_json().as_bytes());
    }
}

/// Runs an elevated step (`install-elevated` / `uninstall-elevated`).
pub fn run_internal(env: &crate::Env, internal: Result<Internal, ()>) -> ExitCode {
    let Ok(internal) = internal else {
        // Only the app starts these; a wrong one is refused quietly.
        return ExitCode::from(2);
    };
    // Started hidden; if a console appeared anyway, let it go.
    #[cfg(windows)]
    crate::platform::detach_own_console();
    let lang = match &internal {
        Internal::Install { lang, .. } | Internal::Uninstall { lang, .. } => *lang,
    };
    let lang = env.lang(lang, "");
    let t = Texts::new(lang);
    let result = internal.result().to_path_buf();
    let outcome = match &internal {
        Internal::Install { handover, .. } => install(&t, lang, handover.as_deref(), &result),
        Internal::Uninstall { delete_data, .. } => uninstall(&t, *delete_data, &result),
    };
    match outcome {
        Ok(()) => {
            report(
                &result,
                &Progress {
                    stage: Stage::Done,
                    failure: None,
                },
            );
            ExitCode::from(EXIT_OK as u8)
        }
        Err((stage, failure)) => {
            report(
                &result,
                &Progress {
                    stage,
                    failure: Some(failure),
                },
            );
            ExitCode::from(EXIT_FAILED as u8)
        }
    }
}

type StepResult = Result<(), (Stage, Failure)>;

fn other(stage: Stage, detail: impl Into<String>) -> (Stage, Failure) {
    (
        stage,
        Failure {
            kind: FailKind::Other,
            detail: detail.into(),
        },
    )
}

/// Reads and deletes the handover file at once.
fn take_handover(path: &Path) -> Result<Handover, String> {
    let text = std::fs::read_to_string(path);
    let _ = std::fs::remove_file(path);
    Handover::parse(&text.map_err(|e| e.to_string())?)
}

fn install(t: &Texts, lang: Lang, handover: Option<&Path>, result: &Path) -> StepResult {
    let stage = Stage::Starting;
    report(
        result,
        &Progress {
            stage,
            failure: None,
        },
    );
    let handover = match handover {
        Some(p) => Some(take_handover(p).map_err(|e| other(stage, e))?),
        None => None,
    };
    let pc =
        this_pc_paths().ok_or_else(|| other(stage, "ProgramFiles or ProgramData is not set"))?;
    let source = std::env::current_exe().map_err(|e| other(stage, e.to_string()))?;
    let data = crate::data_dir(&cli::Common::default());
    let next = next_to_exe_wintun().filter(|p| !same_file(p, &pc.wintun));
    let facts = InstallFacts {
        source_exe: canonical(&source),
        with_code: handover.is_some(),
        joined: data.device_path().exists(),
        service: service_state(),
        wintun: wintun_source(WINTUN.is_some(), next, pc.wintun.exists()),
        paths: pc.clone(),
    };
    let steps = install_plan(&facts).map_err(|e| match e {
        PlanError::NoWintun => (
            stage,
            Failure {
                kind: FailKind::NoWintun,
                detail: String::new(),
            },
        ),
        PlanError::NoCode => other(stage, t.t("agent.not_joined")),
    })?;
    for step in &steps {
        let stage = step.stage();
        report(
            result,
            &Progress {
                stage,
                failure: None,
            },
        );
        run_step(t, lang, step, handover.as_ref(), &data, &pc).map_err(|f| (stage, f))?;
    }
    Ok(())
}

fn run_step(
    t: &Texts,
    lang: Lang,
    step: &Step,
    handover: Option<&Handover>,
    data: &DataDir,
    pc: &Paths,
) -> Result<(), Failure> {
    let fail = |detail: String| Failure {
        kind: FailKind::Other,
        detail,
    };
    match step {
        Step::Join => join(t, handover, data),
        Step::StopService => crate::service::stop(t).map(drop).map_err(fail),
        Step::CopyExe { from, to } => copy_exe(from, to, &pc.old_exe).map_err(|e| {
            fail(t.tf(
                "join.error.copy",
                &[("path", &to.display().to_string()), ("detail", &e)],
            ))
        }),
        Step::ExtractWintun { to } => extract_wintun(to).map_err(|e| {
            fail(t.tf(
                "join.error.copy",
                &[("path", &to.display().to_string()), ("detail", &e)],
            ))
        }),
        Step::CopyWintun { from, to } => std::fs::copy(from, to).map(drop).map_err(|e| {
            fail(t.tf(
                "join.error.copy",
                &[
                    ("path", &to.display().to_string()),
                    ("detail", &e.to_string()),
                ],
            ))
        }),
        Step::InstallService { exe } => {
            run_installed(exe, &["service", "install"], lang).map_err(fail)
        }
        Step::AllowFiles { exe } => {
            // Without it only the shared folders are out of reach, and the
            // Files screen says so.
            let _ = crate::files::firewall::allow(exe);
            Ok(())
        }
        Step::StartService { exe } => run_installed(exe, &["service", "start"], lang).map_err(fail),
        Step::Shortcut { link, target } => {
            // Not worth failing an install that works: the app is in
            // Program Files and starts with Windows either way.
            let _ = shortcut(link, target);
            Ok(())
        }
    }
}

/// `join --code <code> --name <name>`, the same code path as the command
/// line. On a refused invite, a data folder this step created is removed
/// again, so nothing is left behind.
fn join(t: &Texts, handover: Option<&Handover>, data: &DataDir) -> Result<(), Failure> {
    let Some(h) = handover else {
        return Err(Failure {
            kind: FailKind::Other,
            detail: t.t("agent.not_joined"),
        });
    };
    let args = [
        "join".to_string(),
        "--code".to_string(),
        h.code.clone(),
        "--name".to_string(),
        h.name.trim().to_string(),
    ];
    let join = match cli::parse(&args) {
        Ok(Command::Join(j)) => j,
        Ok(_) => unreachable!("join arguments parse as join"),
        Err(e) => {
            let kind = if e.key == "agent.cli.bad_name" {
                FailKind::NameRefused
            } else {
                FailKind::InviteUnknown
            };
            // `e.value` is empty for code errors: the code is never echoed.
            return Err(Failure {
                kind,
                detail: t.tf(e.key, &[("value", &e.value)]),
            });
        }
    };
    let existed = data.path.exists();
    let outcome = crate::join_device(t, &join, data, &mut |_| {});
    if outcome.is_err() && !existed && is_own_dir(&data.path) {
        let _ = std::fs::remove_dir_all(&data.path);
        if let Some(parent) = data.path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
    match outcome {
        Ok(_) => Ok(()),
        Err(crate::JoinError::Coord(e)) => Err(Failure {
            kind: coord_fail_kind(&e),
            detail: crate::console::coord_error(t, &e),
        }),
        Err(crate::JoinError::Other(detail)) => Err(Failure {
            kind: FailKind::Other,
            detail,
        }),
    }
}

/// Copies the exe into place. An exe in use (the app's window from an
/// older install) cannot be overwritten but can be renamed: it moves to
/// `.old` and is deleted at the next restart.
fn copy_exe(from: &Path, to: &Path, old: &Path) -> Result<(), String> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if to.exists() && std::fs::remove_file(to).is_err() {
        let _ = std::fs::remove_file(old);
        std::fs::rename(to, old).map_err(|e| e.to_string())?;
        delete_later(old);
    }
    let tmp = to.with_extension("exe.new");
    std::fs::copy(from, &tmp).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, to).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Writes the embedded `wintun.dll` unchanged and checks its SHA-256
/// against the one recorded at build time. An identical file is kept.
fn extract_wintun(to: &Path) -> Result<(), String> {
    let Some(dll) = WINTUN else {
        return Err("no embedded wintun.dll".into());
    };
    if sha256_hex(dll.bytes) != dll.sha256 {
        return Err("the embedded wintun.dll does not match its recorded SHA-256".into());
    }
    if std::fs::read(to).is_ok_and(|b| sha256_hex(&b) == dll.sha256) {
        return Ok(());
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = to.with_extension("dll.new");
    std::fs::write(&tmp, dll.bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, to).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    let written = std::fs::read(to).map_err(|e| e.to_string())?;
    if sha256_hex(&written) != dll.sha256 {
        let _ = std::fs::remove_file(to);
        return Err("wintun.dll changed while it was written".into());
    }
    Ok(())
}

/// Runs the installed copy (`service install`, `service start`), so the
/// service is registered with the Program Files path. Its error sentence
/// is the detail.
fn run_installed(exe: &Path, args: &[&str], lang: Lang) -> Result<(), String> {
    let out = command(exe)
        .args(args)
        .args(["--lang", lang.code()])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if text.is_empty() {
            format!("{} {}", exe.display(), args.join(" "))
        } else {
            text
        })
    }
}

fn spawn_hidden(spawn: &Spawn) -> std::io::Result<std::process::Child> {
    let mut c = command(&spawn.program);
    c.args(&spawn.args);
    for (k, v) in &spawn.env {
        c.env(k, v);
    }
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
}

fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Windows"))
}

fn shortcut(link: &Path, target: &Path) -> Result<(), String> {
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let status = spawn_hidden(&shortcut_command(&system_root(), link, target))
        .and_then(|mut c| c.wait())
        .map_err(|e| e.to_string())?;
    if status.success() && link.exists() {
        Ok(())
    } else {
        Err(format!("shortcut not created ({status})"))
    }
}

/// Marks a file or an empty folder for deletion at the next restart.
fn delete_later(path: &Path) {
    #[cfg(windows)]
    let _ = super::elevate::delete_at_restart(path);
    #[cfg(not(windows))]
    let _ = path;
}

/// Deletes a file, retrying a little (a service that just stopped may
/// still hold it); else at the next restart.
fn delete_file(path: &Path) {
    for _ in 0..10 {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    }
    delete_later(path);
}

fn uninstall(t: &Texts, delete_data: bool, result: &Path) -> StepResult {
    let stage = Stage::Removing;
    report(
        result,
        &Progress {
            stage,
            failure: None,
        },
    );
    let pc =
        this_pc_paths().ok_or_else(|| other(stage, "ProgramFiles or ProgramData is not set"))?;
    let running = std::env::current_exe().map_err(|e| other(stage, e.to_string()))?;
    let facts = UninstallFacts {
        running_exe: canonical(&running),
        service: service_state(),
        delete_data,
        paths: pc,
    };
    // Also when the service was removed by hand.
    crate::files::firewall::remove();
    for step in uninstall_plan(&facts) {
        match step {
            UninstallStep::RemoveService => {
                crate::service::uninstall(t).map_err(|e| other(stage, e))?;
            }
            UninstallStep::DeleteFile(p) => delete_file(&p),
            UninstallStep::DeleteData { data, parent } => {
                if is_own_dir(&data) && data.exists() {
                    std::fs::remove_dir_all(&data).map_err(|e| {
                        other(
                            stage,
                            t.tf(
                                "uninstall.error.data",
                                &[
                                    ("path", &data.display().to_string()),
                                    ("detail", &e.to_string()),
                                ],
                            ),
                        )
                    })?;
                }
                if is_own_dir(&parent) {
                    // Only when empty (the window's own folders stay).
                    let _ = std::fs::remove_dir(&parent);
                }
            }
            UninstallStep::DeleteDir(dir) => {
                if is_own_dir(&dir) {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
            UninstallStep::DeleteRunningExe { exe, dir } => {
                // Order matters at restart: the file first, then its folder.
                delete_later(&exe);
                if is_own_dir(&dir) {
                    delete_later(&dir);
                    let _ = spawn_hidden(&cleanup_command(&system_root(), &exe, &dir));
                }
            }
        }
    }
    Ok(())
}
