//! The friend installer (P2-05): one `ArcadiaNexus.exe` that a friend runs,
//! pastes an invite code into, and is joined after a single administrator
//! prompt; and the uninstall offered in Settings.
//!
//! How it fits together:
//!
//! 1. Started with no arguments on a PC without a joined device, the exe
//!    opens the "Join a network" window ([`crate::gui::join`]) instead of
//!    the normal window ([`decide`]).
//! 2. "Join and install" writes the code and the name into a **handover
//!    file** in the user's temp folder that only this user,
//!    Administrators and SYSTEM may read ([`handover_path`],
//!    [`Handover`]), and starts the same exe again elevated
//!    (`ShellExecute "runas"`) with `install-elevated --handover <file>
//!    --result <file>` ([`Internal`]). The code is never on a command line,
//!    never printed, never logged.
//! 3. The elevated step reads and deletes the handover file at once, then
//!    runs the [`install_plan`]: join (the same code as `join --code`),
//!    stop the service if it runs (updates), copy the exe to
//!    `%ProgramFiles%\Arcadia Nexus`, extract the embedded `wintun.dll`
//!    unchanged (SHA-256 checked) or copy one found next to the exe,
//!    `service install` and `service start` (run from the installed copy),
//!    and a Start menu shortcut. It reports each stage and the outcome in
//!    the **result file** ([`Progress`]), which the window shows. The
//!    window then starts the installed app as the user (not elevated).
//! 4. Uninstall (Settings, only in the installed copy) starts
//!    `uninstall-elevated [--delete-data] --result <file>`, which runs the
//!    [`uninstall_plan`]. The running exe cannot delete itself: it is
//!    marked for deletion at the next restart (`MoveFileEx`
//!    `MOVEFILE_DELAY_UNTIL_REBOOT`) and a short-lived hidden PowerShell
//!    ([`cleanup_command`]) deletes it, and the folder, as soon as the
//!    app's processes have exited (it gives up after 60 s; the restart
//!    then does it).
//!
//! Everything in this file is pure and unit-tested; the I/O is in
//! [`exec`] (files, service, shortcut, child processes) and
//! `elevate` (Windows: `ShellExecuteExW`, `MoveFileExW`).

#[cfg(windows)]
pub mod elevate;
pub mod exec;

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use nexus_core::invite::{InviteCode, InviteCodeError};
use nexus_core::proto::ErrorCode;
use nexus_net::CoordError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::i18n::Lang;

/// Folder under `%ProgramFiles%` and under `%ProgramData%`.
pub const APP_DIR: &str = "Arcadia Nexus";
/// The installed exe's file name.
pub const EXE_NAME: &str = "ArcadiaNexus.exe";
/// The Start menu shortcut (all users).
pub const SHORTCUT_NAME: &str = "Arcadia Nexus.lnk";
/// Start of every handover file name.
pub const HANDOVER_PREFIX: &str = "ArcadiaNexus-join-";
/// Start of every result file name.
pub const RESULT_PREFIX: &str = "ArcadiaNexus-result-";
/// The elevated install step's first argument.
pub const INSTALL_COMMAND: &str = "install-elevated";
/// The elevated uninstall step's first argument.
pub const UNINSTALL_COMMAND: &str = "uninstall-elevated";
/// Exit code of an elevated step that did everything.
pub const EXIT_OK: u32 = 0;
/// Exit code of an elevated step that failed (details in the result file).
pub const EXIT_FAILED: u32 = 1;

// ------------------------------------------------------------ embedded DLL

/// The `wintun.dll` built into this exe, when `NEXUS_WINTUN_DLL` was set at
/// build time (see `build.rs`).
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedWintun {
    pub bytes: &'static [u8],
    /// Lowercase hex SHA-256 of `bytes`, computed by `build.rs`.
    pub sha256: &'static str,
}

#[cfg(nexus_wintun)]
pub const WINTUN: Option<EmbeddedWintun> = Some(EmbeddedWintun {
    bytes: include_bytes!(env!("NEXUS_WINTUN_PATH")),
    sha256: env!("NEXUS_WINTUN_SHA256"),
});

#[cfg(not(nexus_wintun))]
pub const WINTUN: Option<EmbeddedWintun> = None;

/// Lowercase hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `IMAGE_FILE_MACHINE_AMD64`.
#[cfg_attr(not(test), allow(dead_code))]
pub const MACHINE_AMD64: u16 = 0x8664;

/// The machine field of a PE file's COFF header (`0x8664` for amd64), if
/// `bytes` is a PE file. `build.rs` refuses anything but amd64.
#[cfg_attr(not(test), allow(dead_code))]
pub fn pe_machine(bytes: &[u8]) -> Option<u16> {
    if bytes.get(..2)? != b"MZ" {
        return None;
    }
    let at = u32::from_le_bytes(bytes.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if bytes.get(at..at.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let m = bytes.get(at + 4..at + 6)?;
    Some(u16::from_le_bytes([m[0], m[1]]))
}

// ------------------------------------------------------------------- paths

/// Where an installed Arcadia Nexus lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `%ProgramFiles%\Arcadia Nexus`.
    pub dir: PathBuf,
    /// `...\ArcadiaNexus.exe`.
    pub exe: PathBuf,
    /// `...\wintun.dll`.
    pub wintun: PathBuf,
    /// `...\ArcadiaNexus.exe.old`: an exe replaced while it was running.
    pub old_exe: PathBuf,
    /// `%ProgramData%\Microsoft\Windows\Start Menu\Programs\Arcadia Nexus.lnk`.
    pub shortcut: PathBuf,
    /// The agent's data folder, `%ProgramData%\Arcadia Nexus\Agent`.
    pub data: PathBuf,
    /// `%ProgramData%\Arcadia Nexus` (removed when empty).
    pub data_parent: PathBuf,
}

/// The install paths from `%ProgramFiles%` and `%ProgramData%`; `None`
/// when either is unknown (not Windows).
pub fn paths(program_files: Option<&Path>, program_data: Option<&Path>) -> Option<Paths> {
    let (pf, pd) = (program_files?, program_data?);
    let dir = pf.join(APP_DIR);
    Some(Paths {
        exe: dir.join(EXE_NAME),
        wintun: dir.join(nexus_net::adapter::WINTUN_DLL),
        old_exe: dir.join(format!("{EXE_NAME}.old")),
        dir,
        shortcut: pd
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join(SHORTCUT_NAME),
        data: crate::cli::default_data_dir(Some(pd), None),
        data_parent: pd.join(APP_DIR),
    })
}

/// Whether two paths name the same file, the way Windows compares them:
/// case-insensitive, `/` and `\` alike, without a `\\?\` prefix.
pub fn same_path(a: &Path, b: &Path) -> bool {
    fn norm(p: &Path) -> String {
        let s = p.display().to_string().replace('/', "\\");
        let s = s.strip_prefix("\\\\?\\").unwrap_or(&s);
        s.trim_end_matches('\\').to_lowercase()
    }
    norm(a) == norm(b)
}

// --------------------------------------------------------------- first run

/// What the start of the exe found on this PC.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchFacts {
    /// Started with no arguments at all (a double click).
    pub no_args: bool,
    /// The data folder has a `device.toml` (this PC joined a network).
    pub joined: bool,
    /// `%ProgramFiles%\Arcadia Nexus\ArcadiaNexus.exe` exists.
    pub installed: bool,
    /// This process is that installed exe.
    pub running_installed: bool,
    /// The `ArcadiaNexus` service exists.
    pub service_exists: bool,
    /// What `ArcadiaNexus.exe version` of the installed copy printed.
    pub installed_version: Option<String>,
}

/// What a start of the exe should open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// The normal window, or the command line as typed.
    Normal,
    /// "Join a network": no device here yet.
    Join,
    /// Joined, but neither installed nor a service: offer to install again
    /// without a code (after an uninstall that kept the data).
    Reinstall,
    /// Already installed: start that copy instead.
    OpenInstalled,
    /// Already installed, and this file is newer: offer to update it.
    OfferUpdate { installed: String },
}

/// The first-run decision. A start with arguments always does what they
/// say; so does the installed copy. A PC with a device but no installed
/// copy and a service (a developer's or Greg's own deploy folder) gets the
/// normal window.
pub fn decide(facts: &LaunchFacts, this_version: &str) -> Launch {
    if !facts.no_args || facts.running_installed {
        return Launch::Normal;
    }
    if !facts.joined {
        return Launch::Join;
    }
    if facts.installed {
        return match facts.installed_version.as_deref() {
            Some(v) if compare_versions(this_version, v) == Some(Ordering::Greater) => {
                Launch::OfferUpdate {
                    installed: v.trim().to_string(),
                }
            }
            _ => Launch::OpenInstalled,
        };
    }
    if facts.service_exists {
        Launch::Normal
    } else {
        Launch::Reinstall
    }
}

/// Compares two versions such as `0.1.0`, `1.2` or `0.2.0-beta.1` (numbers
/// part by part, missing parts are 0; a pre-release is older than the
/// release). `None` when either is not a version.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    fn parse(v: &str) -> Option<(Vec<u64>, Option<String>)> {
        let v = v.trim().trim_start_matches(['v', 'V']);
        let (core, pre) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (v, None),
        };
        let core = core.split('+').next()?;
        if core.is_empty() {
            return None;
        }
        let parts = core
            .split('.')
            .map(|p| p.parse::<u64>().ok())
            .collect::<Option<Vec<u64>>>()?;
        Some((parts, pre))
    }
    let (pa, prea) = parse(a)?;
    let (pb, preb) = parse(b)?;
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let (x, y) = (
            pa.get(i).copied().unwrap_or(0),
            pb.get(i).copied().unwrap_or(0),
        );
        match x.cmp(&y) {
            Ordering::Equal => {}
            other => return Some(other),
        }
    }
    Some(match (prea, preb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    })
}

// ------------------------------------------------------------- code field

/// What is wrong with a pasted code, for the line under the field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeProblem {
    NotACode,
    /// `nexus2:` or later.
    OtherVersion,
    CutOff,
    /// Extra characters after the code.
    TooLong,
    Damaged,
}

impl CodeProblem {
    pub fn key(self) -> &'static str {
        match self {
            CodeProblem::NotACode => "join.code.not_a_code",
            CodeProblem::OtherVersion => "join.code.version",
            CodeProblem::CutOff => "join.code.short",
            CodeProblem::TooLong => "join.code.long",
            CodeProblem::Damaged => "join.code.damaged",
        }
    }
}

/// The code field's state, recomputed on every change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeState {
    /// Nothing typed yet: no message.
    Empty,
    /// A good code for the network at `host`.
    Valid {
        host: String,
    },
    Invalid(CodeProblem),
}

/// Reads the code field with [`InviteCode::parse`] (tolerant of spaces,
/// line breaks, quotes). Never keeps or shows the code itself.
pub fn code_state(text: &str) -> CodeState {
    if text.trim().is_empty() {
        return CodeState::Empty;
    }
    match InviteCode::parse(text) {
        Ok(code) => CodeState::Valid {
            host: code.host.to_string(),
        },
        Err(e) => CodeState::Invalid(match e {
            InviteCodeError::Empty | InviteCodeError::NotACode => CodeProblem::NotACode,
            InviteCodeError::UnsupportedVersion(_) => CodeProblem::OtherVersion,
            InviteCodeError::TooShort => CodeProblem::CutOff,
            InviteCodeError::TooLong => CodeProblem::TooLong,
            InviteCodeError::BadCharacter
            | InviteCodeError::Damaged
            | InviteCodeError::BadAddress
            | InviteCodeError::BadFingerprint
            | InviteCodeError::BadToken => CodeProblem::Damaged,
        }),
    }
}

/// The name field's default: the computer name, as `join` picks it.
pub fn default_name(computer_name: Option<&str>) -> String {
    crate::cli::device_name(None, computer_name)
}

/// Whether the name field holds a name the coordinator accepts (the same
/// rule as `join --name`).
pub fn name_ok(name: &str) -> bool {
    crate::cli::valid_name(name)
}

// ---------------------------------------------------------------- handover

/// The handover file for this attempt: in the user's temp folder (only
/// this user, Administrators and SYSTEM can open it, and the file itself
/// is limited to them with `icacls`).
pub fn handover_path(temp: &Path, pid: u32, nonce: u64) -> PathBuf {
    temp.join(format!("{HANDOVER_PREFIX}{pid}-{nonce:016x}.toml"))
}

/// The result file the elevated step writes its progress into.
pub fn result_path(temp: &Path, pid: u32, nonce: u64) -> PathBuf {
    temp.join(format!("{RESULT_PREFIX}{pid}-{nonce:016x}.json"))
}

fn named_like(path: &Path, prefix: &str, ext: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(prefix))
        .and_then(|rest| rest.strip_suffix(ext))
        .is_some_and(|middle| {
            !middle.is_empty()
                && middle
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c.is_ascii_digit() || c == '-')
        })
}

/// The elevated step only reads and deletes files named like a handover
/// file: a mistyped or hostile `--handover` cannot make it delete
/// anything else.
pub fn is_handover_file(path: &Path) -> bool {
    named_like(path, HANDOVER_PREFIX, ".toml")
}

/// The same for the result file it writes.
pub fn is_result_file(path: &Path) -> bool {
    named_like(path, RESULT_PREFIX, ".json")
}

/// `icacls` arguments for the handover file: only `user`, Administrators
/// and SYSTEM (the same rule as `device.toml`). The window applies them
/// through `store::restrict_access`, the helper `device.toml` uses, on the
/// empty file before the code is written into it.
#[cfg_attr(not(test), allow(dead_code))]
pub fn handover_acl_args(path: &Path, user: &str) -> Vec<String> {
    crate::store::icacls_args(path, user)
}

/// What the window hands to the elevated step. `Debug` hides the code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handover {
    pub code: String,
    pub name: String,
}

impl std::fmt::Debug for Handover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handover")
            .field("code", &"<redacted>")
            .field("name", &self.name)
            .finish()
    }
}

impl Handover {
    pub fn to_text(&self) -> String {
        toml::to_string(self).expect("two strings serialize")
    }

    /// The handover from its file. The error never contains the code.
    pub fn parse(text: &str) -> Result<Handover, String> {
        let h: Handover =
            toml::from_str(text).map_err(|_| "unreadable handover file".to_string())?;
        if h.code.trim().is_empty() {
            return Err("empty handover file".into());
        }
        Ok(h)
    }
}

// ------------------------------------------------- internal command line

/// The command lines the window starts elevated. Not in `help`: only the
/// app starts them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Internal {
    Install {
        handover: Option<PathBuf>,
        result: PathBuf,
        lang: Option<Lang>,
    },
    Uninstall {
        delete_data: bool,
        result: PathBuf,
        lang: Option<Lang>,
    },
}

/// `None` when `args` is not an internal command (then `cli::parse` reads
/// it); `Some(Err)` when it is one but malformed.
pub fn parse_internal(args: &[String]) -> Option<Result<Internal, ()>> {
    let (first, rest) = args.split_first()?;
    let install = match first.as_str() {
        INSTALL_COMMAND => true,
        UNINSTALL_COMMAND => false,
        _ => return None,
    };
    let mut handover = None;
    let mut result = None;
    let mut lang = None;
    let mut delete_data = false;
    let mut it = rest.iter();
    while let Some(arg) = it.next() {
        let flag = arg.as_str();
        if flag == "--delete-data" && !install {
            delete_data = true;
            continue;
        }
        let Some(value) = it.next() else {
            return Some(Err(()));
        };
        match flag {
            "--handover" if install => handover = Some(PathBuf::from(value)),
            "--result" => result = Some(PathBuf::from(value)),
            "--lang" => lang = Some(Lang::parse(value)),
            _ => return Some(Err(())),
        }
    }
    let Some(result) = result else {
        return Some(Err(()));
    };
    if !is_result_file(&result) || handover.as_deref().is_some_and(|h| !is_handover_file(h)) {
        return Some(Err(()));
    }
    let lang = match lang {
        Some(None) => return Some(Err(())),
        Some(l) => l,
        None => None,
    };
    Some(Ok(if install {
        Internal::Install {
            handover,
            result,
            lang,
        }
    } else {
        Internal::Uninstall {
            delete_data,
            result,
            lang,
        }
    }))
}

impl Internal {
    /// The arguments to start the elevated step with.
    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let lang = match self {
            Internal::Install {
                handover,
                result,
                lang,
            } => {
                args.push(INSTALL_COMMAND.to_string());
                if let Some(h) = handover {
                    args.push("--handover".into());
                    args.push(h.display().to_string());
                }
                args.push("--result".into());
                args.push(result.display().to_string());
                lang
            }
            Internal::Uninstall {
                delete_data,
                result,
                lang,
            } => {
                args.push(UNINSTALL_COMMAND.to_string());
                if *delete_data {
                    args.push("--delete-data".into());
                }
                args.push("--result".into());
                args.push(result.display().to_string());
                lang
            }
        };
        if let Some(l) = lang {
            args.push("--lang".into());
            args.push(l.code().into());
        }
        args
    }

    pub fn result(&self) -> &Path {
        match self {
            Internal::Install { result, .. } | Internal::Uninstall { result, .. } => result,
        }
    }
}

/// One argument quoted for a Windows command line (the rules
/// `CommandLineToArgvW` and the Rust runtime read back).
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_string();
    }
    let mut out = String::from('"');
    let mut backslashes = 0;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            other => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(other);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// `lpParameters` for `ShellExecuteExW`.
pub fn command_line(args: &[String]) -> String {
    args.iter()
        .map(|a| quote_arg(a))
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------------ install plan

/// The `ArcadiaNexus` service, as the Service Control Manager reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Missing,
    Stopped,
    Running,
}

/// Where the installed `wintun.dll` comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WintunSource {
    /// Built into this exe.
    Embedded,
    /// A `wintun.dll` next to the exe being installed (builds without the
    /// embedded DLL, as before P2-05).
    File(PathBuf),
    /// Already in the install folder (an update or a repair).
    Installed,
    /// None of these: the install cannot work.
    Missing,
}

/// Picks the DLL: embedded first, then a file next to the running exe,
/// then the one already installed.
pub fn wintun_source(
    embedded: bool,
    next_to_exe: Option<PathBuf>,
    installed: bool,
) -> WintunSource {
    if embedded {
        WintunSource::Embedded
    } else if let Some(p) = next_to_exe {
        WintunSource::File(p)
    } else if installed {
        WintunSource::Installed
    } else {
        WintunSource::Missing
    }
}

/// What the elevated install step found before doing anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFacts {
    pub paths: Paths,
    /// The exe being run (the downloaded file).
    pub source_exe: PathBuf,
    /// A code was handed over (join); `false` for an update or reinstall.
    pub with_code: bool,
    /// The data folder already has a device.
    pub joined: bool,
    pub service: ServiceState,
    pub wintun: WintunSource,
}

/// One thing the elevated install step does, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// `join --code` with the handed-over code and name.
    Join,
    StopService,
    /// Copy the running exe into Program Files (an exe in use is renamed to
    /// `.old` first and deleted at the next restart).
    CopyExe {
        from: PathBuf,
        to: PathBuf,
    },
    /// Write the embedded DLL unchanged and check its SHA-256.
    ExtractWintun {
        to: PathBuf,
    },
    CopyWintun {
        from: PathBuf,
        to: PathBuf,
    },
    /// `<exe> service install` (as the installed copy, so the service runs
    /// from Program Files).
    InstallService {
        exe: PathBuf,
    },
    /// The Windows Firewall rule for shared folders, when the service was
    /// installed by a version without it (`service install` adds it too).
    AllowFiles {
        exe: PathBuf,
    },
    StartService {
        exe: PathBuf,
    },
    Shortcut {
        link: PathBuf,
        target: PathBuf,
    },
}

impl Step {
    /// The stage the window shows while this step runs.
    pub fn stage(&self) -> Stage {
        match self {
            Step::Join => Stage::Joining,
            Step::StopService | Step::CopyExe { .. } => Stage::Copying,
            Step::ExtractWintun { .. } | Step::CopyWintun { .. } => Stage::Wintun,
            Step::InstallService { .. } | Step::AllowFiles { .. } | Step::StartService { .. } => {
                Stage::Service
            }
            Step::Shortcut { .. } => Stage::Shortcut,
        }
    }
}

/// Why there is no plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// No `wintun.dll` anywhere: nothing is done (the code is not spent).
    NoWintun,
    /// Not joined, and no code to join with.
    NoCode,
}

/// The install steps. Every step is safe to repeat, so after a failure
/// "Try again" continues where it stopped (a device that joined is not
/// joined again). Joining comes first: a refused invite leaves nothing
/// installed, and a missing DLL is caught before the one-time code is
/// spent.
pub fn install_plan(f: &InstallFacts) -> Result<Vec<Step>, PlanError> {
    if f.wintun == WintunSource::Missing {
        return Err(PlanError::NoWintun);
    }
    let mut steps = Vec::new();
    if !f.joined {
        if !f.with_code {
            return Err(PlanError::NoCode);
        }
        steps.push(Step::Join);
    }
    if f.service == ServiceState::Running {
        steps.push(Step::StopService);
    }
    if !same_path(&f.source_exe, &f.paths.exe) {
        steps.push(Step::CopyExe {
            from: f.source_exe.clone(),
            to: f.paths.exe.clone(),
        });
    }
    match &f.wintun {
        WintunSource::Embedded => steps.push(Step::ExtractWintun {
            to: f.paths.wintun.clone(),
        }),
        WintunSource::File(from) if !same_path(from, &f.paths.wintun) => {
            steps.push(Step::CopyWintun {
                from: from.clone(),
                to: f.paths.wintun.clone(),
            })
        }
        _ => {}
    }
    if f.service == ServiceState::Missing {
        steps.push(Step::InstallService {
            exe: f.paths.exe.clone(),
        });
    } else {
        steps.push(Step::AllowFiles {
            exe: f.paths.exe.clone(),
        });
    }
    steps.push(Step::StartService {
        exe: f.paths.exe.clone(),
    });
    steps.push(Step::Shortcut {
        link: f.paths.shortcut.clone(),
        target: f.paths.exe.clone(),
    });
    Ok(steps)
}

// ---------------------------------------------------------- uninstall plan

/// What the elevated uninstall step found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallFacts {
    pub paths: Paths,
    /// The exe being run (normally the installed one).
    pub running_exe: PathBuf,
    pub service: ServiceState,
    pub delete_data: bool,
}

/// One thing the uninstall does, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UninstallStep {
    /// Stop and delete the service, and remove its firewall rule (the
    /// wintun adapter goes away with the service's process; nexus-net has
    /// no separate "remove adapter").
    RemoveService,
    /// Delete a file if it exists (retried; else at the next restart).
    DeleteFile(PathBuf),
    /// Delete the data folder (device key, config, logs) and its parent if
    /// that is then empty.
    DeleteData { data: PathBuf, parent: PathBuf },
    /// Delete the folder now (the exe is not running from it).
    DeleteDir(PathBuf),
    /// The running exe: delete at the next restart, and from a short-lived
    /// cleanup process once the app has exited; then its folder.
    DeleteRunningExe { exe: PathBuf, dir: PathBuf },
}

pub fn uninstall_plan(f: &UninstallFacts) -> Vec<UninstallStep> {
    let p = &f.paths;
    let mut steps = Vec::new();
    if f.service != ServiceState::Missing {
        steps.push(UninstallStep::RemoveService);
    }
    steps.push(UninstallStep::DeleteFile(p.shortcut.clone()));
    steps.push(UninstallStep::DeleteFile(p.wintun.clone()));
    steps.push(UninstallStep::DeleteFile(p.old_exe.clone()));
    if f.delete_data {
        steps.push(UninstallStep::DeleteData {
            data: p.data.clone(),
            parent: p.data_parent.clone(),
        });
    }
    if same_path(&f.running_exe, &p.exe) {
        steps.push(UninstallStep::DeleteRunningExe {
            exe: p.exe.clone(),
            dir: p.dir.clone(),
        });
    } else {
        steps.push(UninstallStep::DeleteFile(p.exe.clone()));
        steps.push(UninstallStep::DeleteDir(p.dir.clone()));
    }
    steps
}

/// Settings offers "Uninstall" only in the installed copy, so a developer
/// build (Greg's deploy folder) never removes the service it did not
/// install.
pub fn uninstall_offered(running_exe: Option<&Path>, installed_exe: Option<&Path>) -> bool {
    matches!((running_exe, installed_exe), (Some(r), Some(i)) if same_path(r, i))
}

/// A folder this app may delete recursively: its own name, never a drive
/// root or a system folder.
pub fn is_own_dir(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| n == APP_DIR)
        || (dir.file_name().is_some_and(|n| n == "Agent")
            && dir
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n == APP_DIR))
}

// ------------------------------------------------- PowerShell side helpers

/// `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe` (a full
/// path: an elevated process must not pick a `powershell.exe` from the
/// current folder or `PATH`).
pub fn powershell(system_root: &Path) -> PathBuf {
    system_root
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

/// A program, its arguments and extra environment variables. Paths go in
/// variables, so no quoting can break the script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spawn {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

fn powershell_spawn(system_root: &Path, script: &str, env: Vec<(String, String)>) -> Spawn {
    Spawn {
        program: powershell(system_root),
        args: vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-Command".into(),
            script.into(),
        ],
        env,
    }
}

/// Creates the Start menu shortcut (`WScript.Shell`; no COM code here).
pub fn shortcut_command(system_root: &Path, link: &Path, target: &Path) -> Spawn {
    let dir = target.parent().unwrap_or(Path::new(""));
    powershell_spawn(
        system_root,
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:NEXUS_LNK); \
         $s.TargetPath = $env:NEXUS_TARGET; $s.WorkingDirectory = $env:NEXUS_DIR; \
         $s.Description = 'Arcadia Nexus'; $s.Save()",
        vec![
            ("NEXUS_LNK".into(), link.display().to_string()),
            ("NEXUS_TARGET".into(), target.display().to_string()),
            ("NEXUS_DIR".into(), dir.display().to_string()),
        ],
    )
}

/// The short-lived cleanup after an uninstall: retries deleting the exe for
/// up to 60 s (it is in use until the window and the elevated step exit),
/// then deletes its folder. `MoveFileEx` covers the case it gives up.
pub fn cleanup_command(system_root: &Path, exe: &Path, dir: &Path) -> Spawn {
    powershell_spawn(
        system_root,
        "$f = $env:NEXUS_CLEANUP_FILE; $d = $env:NEXUS_CLEANUP_DIR; \
         for ($i = 0; $i -lt 120; $i++) { \
           Remove-Item -LiteralPath $f -Force -ErrorAction SilentlyContinue; \
           if (-not (Test-Path -LiteralPath $f)) { break }; Start-Sleep -Milliseconds 500 }; \
         if (-not (Test-Path -LiteralPath $f)) { \
           Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue }",
        vec![
            ("NEXUS_CLEANUP_FILE".into(), exe.display().to_string()),
            ("NEXUS_CLEANUP_DIR".into(), dir.display().to_string()),
        ],
    )
}

// ------------------------------------------------------- progress / result

/// Where the elevated step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Starting,
    Joining,
    Copying,
    Wintun,
    Service,
    Shortcut,
    Removing,
    Done,
}

impl Stage {
    /// The window's line for this stage.
    pub fn key(self) -> &'static str {
        match self {
            Stage::Starting => "join.progress.starting",
            Stage::Joining => "join.progress.joining",
            Stage::Copying => "join.progress.copying",
            Stage::Wintun => "join.progress.wintun",
            Stage::Service => "join.progress.service",
            Stage::Shortcut => "join.progress.shortcut",
            Stage::Removing => "uninstall.working",
            Stage::Done => "join.progress.done",
        }
    }
}

/// Why an install or uninstall failed, for a clear sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailKind {
    /// Windows did not give administrator rights (UAC refused).
    Uac,
    NoWintun,
    InviteUsed,
    InviteExpired,
    InviteRevoked,
    InviteUnknown,
    /// The coordinator could not be reached.
    Unreachable,
    WrongCertificate,
    NameRefused,
    Other,
}

impl FailKind {
    pub fn key(self) -> &'static str {
        match self {
            FailKind::Uac => "join.error.uac",
            FailKind::NoWintun => "join.error.no_wintun",
            FailKind::InviteUsed => "join.error.invite_used",
            FailKind::InviteExpired => "join.error.invite_expired",
            FailKind::InviteRevoked => "join.error.invite_revoked",
            FailKind::InviteUnknown => "join.error.invite_unknown",
            FailKind::Unreachable => "join.error.unreachable",
            FailKind::WrongCertificate => "join.error.certificate",
            FailKind::NameRefused => "join.error.name",
            FailKind::Other => "join.error.other",
        }
    }

    /// Whether trying again with the same code can help. An invite that was
    /// used, expired, revoked or unknown needs a new code.
    pub fn retry_helps(self) -> bool {
        !matches!(
            self,
            FailKind::InviteUsed
                | FailKind::InviteExpired
                | FailKind::InviteRevoked
                | FailKind::InviteUnknown
                | FailKind::WrongCertificate
        )
    }
}

/// The failure kind for a coordinator error during the join.
pub fn coord_fail_kind(e: &CoordError) -> FailKind {
    match e {
        CoordError::Resolve { .. } | CoordError::Connect { .. } | CoordError::Io(_) => {
            FailKind::Unreachable
        }
        CoordError::WrongCertificate => FailKind::WrongCertificate,
        CoordError::Refused { code, .. } => match code {
            ErrorCode::InviteUsed => FailKind::InviteUsed,
            ErrorCode::InviteExpired => FailKind::InviteExpired,
            ErrorCode::InviteRevoked => FailKind::InviteRevoked,
            ErrorCode::InviteUnknown | ErrorCode::InvalidInvite => FailKind::InviteUnknown,
            ErrorCode::InvalidName => FailKind::NameRefused,
            _ => FailKind::Other,
        },
        _ => FailKind::Other,
    }
}

/// A failure with a technical detail (already a sentence, never the code).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub kind: FailKind,
    #[serde(default)]
    pub detail: String,
}

/// The result file: the elevated step rewrites it at every stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    #[serde(default)]
    pub failure: Option<Failure>,
}

impl Progress {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("plain data serializes")
    }

    pub fn parse(text: &str) -> Option<Progress> {
        serde_json::from_str(text).ok()
    }
}

/// How starting an elevated step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Elevated {
    /// The administrator prompt was refused (or closed): nothing ran.
    Refused,
    /// Windows could not start it (detail from the OS).
    NotStarted(String),
    /// It ran and exited with this code.
    Exited(u32),
}

/// The outcome of an elevated step from how it ended and the last result
/// file it wrote.
pub fn outcome(ended: &Elevated, last: Option<&Progress>) -> Result<(), Failure> {
    match (ended, last) {
        (Elevated::Refused, _) => Err(Failure {
            kind: FailKind::Uac,
            detail: String::new(),
        }),
        (Elevated::NotStarted(detail), _) => Err(Failure {
            kind: FailKind::Other,
            detail: detail.clone(),
        }),
        (Elevated::Exited(EXIT_OK), _) => Ok(()),
        (
            Elevated::Exited(_),
            Some(Progress {
                failure: Some(f), ..
            }),
        ) => Err(f.clone()),
        (Elevated::Exited(code), _) => Err(Failure {
            kind: FailKind::Other,
            detail: format!("exit code {code}"),
        }),
    }
}

#[cfg(test)]
mod tests;
