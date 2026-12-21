//! `ArcadiaNexus.exe shares add|set|remove|repair`: the elevated helper
//! that changes `shares.toml`. The window starts it with the `runas` verb,
//! so Windows asks for permission every time; started without
//! administrator rights it does nothing.
//!
//! It trusts nothing it is told: the data folder is the one the installed
//! service uses, the folder to share is resolved and checked against the
//! policy again, the list is read only if it is protected, and the id is
//! made here. Its answer is its exit code ([`Outcome`]), so there is no
//! file for another program to tamper with.

use std::path::PathBuf;
use std::process::ExitCode;

use super::acl::Guard;
use super::list::{self, ChangeError, ListProblem};
use super::policy::{KnownFolders, NameProblem, Refusal};
use super::system;

/// The helper's first argument.
pub const COMMAND: &str = "shares";

/// One change to the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Add {
        path: String,
        name: String,
        read_only: bool,
    },
    Set {
        id: String,
        name: String,
        read_only: bool,
    },
    Remove {
        id: String,
    },
    /// Move a file with problems aside and keep the entries that work (none
    /// of a file that anybody could have written).
    Repair,
}

const READ_ONLY: &str = "read-only";
const READ_WRITE: &str = "read-write";

impl Change {
    /// The arguments to start the helper with. They show in Windows'
    /// permission prompt under "Show more details".
    pub fn args(&self) -> Vec<String> {
        let mode = |read_only: &bool| if *read_only { READ_ONLY } else { READ_WRITE };
        let args: Vec<&str> = match self {
            Change::Add {
                path,
                name,
                read_only,
            } => vec![
                "add",
                "--path",
                path,
                "--name",
                name,
                "--mode",
                mode(read_only),
            ],
            Change::Set {
                id,
                name,
                read_only,
            } => vec!["set", "--id", id, "--name", name, "--mode", mode(read_only)],
            Change::Remove { id } => vec!["remove", "--id", id],
            Change::Repair => vec!["repair"],
        };
        std::iter::once(COMMAND)
            .chain(args)
            .map(str::to_string)
            .collect()
    }
}

/// `None` when `args` is not this command; `Some(Err)` when it is, but
/// malformed.
pub fn parse(args: &[String]) -> Option<Result<Change, ()>> {
    let (first, rest) = args.split_first()?;
    (first == COMMAND).then(|| parse_change(rest).ok_or(()))
}

fn parse_change(args: &[String]) -> Option<Change> {
    let (verb, rest) = args.split_first()?;
    let (mut id, mut path, mut name, mut mode) = (None, None, None, None);
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let value = it.next()?.clone();
        let slot = match flag.as_str() {
            "--id" => &mut id,
            "--path" => &mut path,
            "--name" => &mut name,
            "--mode" => &mut mode,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    let read_only = match mode.as_deref() {
        None => None,
        Some(READ_ONLY) => Some(true),
        Some(READ_WRITE) => Some(false),
        Some(_) => return None,
    };
    match (verb.as_str(), id, path, name, read_only) {
        ("add", None, Some(path), Some(name), Some(read_only)) => Some(Change::Add {
            path,
            name,
            read_only,
        }),
        ("set", Some(id), None, Some(name), Some(read_only)) => Some(Change::Set {
            id,
            name,
            read_only,
        }),
        ("remove", Some(id), None, None, None) => Some(Change::Remove { id }),
        ("repair", None, None, None, None) => Some(Change::Repair),
        _ => None,
    }
}

/// How a change ended, as an exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// A malformed command line.
    BadArguments,
    /// Started without administrator rights: nothing was touched.
    NotAdmin,
    /// This PC has no device yet.
    NotJoined,
    /// Windows did not say its folders, or the data folder could not be
    /// locked.
    Unprotected,
    /// The list has a problem: only [`Change::Repair`] may write it.
    NeedsRepair,
    /// The file could not be written.
    NotWritten,
    /// No such share any more.
    Gone,
    Name(NameProblem),
    Folder(Refusal),
    /// Any other exit code.
    Unknown(u32),
}

const NAME_CODES: u32 = 30;
const FOLDER_CODES: u32 = 50;

impl Outcome {
    pub fn code(self) -> u32 {
        let at = |base: u32, i: Option<usize>| base + i.unwrap_or(0) as u32;
        match self {
            Outcome::Done => 0,
            Outcome::BadArguments => 2,
            Outcome::NotAdmin => 20,
            Outcome::NotJoined => 21,
            Outcome::Unprotected => 22,
            Outcome::NeedsRepair => 23,
            Outcome::NotWritten => 24,
            Outcome::Gone => 25,
            Outcome::Name(p) => at(NAME_CODES, NameProblem::ALL.iter().position(|x| *x == p)),
            Outcome::Folder(r) => at(FOLDER_CODES, Refusal::ALL.iter().position(|x| *x == r)),
            Outcome::Unknown(code) => code,
        }
    }

    pub fn from_code(code: u32) -> Outcome {
        let fixed = [
            Outcome::Done,
            Outcome::BadArguments,
            Outcome::NotAdmin,
            Outcome::NotJoined,
            Outcome::Unprotected,
            Outcome::NeedsRepair,
            Outcome::NotWritten,
            Outcome::Gone,
        ];
        fixed
            .into_iter()
            .chain(NameProblem::ALL.into_iter().map(Outcome::Name))
            .chain(Refusal::ALL.into_iter().map(Outcome::Folder))
            .find(|o| o.code() == code)
            .unwrap_or(Outcome::Unknown(code))
    }

    /// The sentence for it.
    pub fn key(self) -> &'static str {
        match self {
            Outcome::Done => "files.done.changed",
            Outcome::NotJoined => "agent.not_joined",
            Outcome::Unprotected => "files.error.unprotected",
            Outcome::NeedsRepair => "files.error.needs_repair",
            Outcome::NotWritten => "files.error.not_written",
            Outcome::Gone => "files.error.gone",
            Outcome::Name(p) => p.key(),
            Outcome::Folder(r) => r.key(),
            Outcome::BadArguments | Outcome::NotAdmin | Outcome::Unknown(_) => "files.error.other",
        }
    }
}

impl From<ChangeError> for Outcome {
    fn from(e: ChangeError) -> Self {
        match e {
            ChangeError::Name(p) => Outcome::Name(p),
            ChangeError::Folder(r) => Outcome::Folder(r),
            ChangeError::Gone => Outcome::Gone,
        }
    }
}

/// Where the helper works (a temporary folder in tests).
pub struct Place {
    pub data: PathBuf,
    pub guard: Guard,
    pub known: KnownFolders,
}

/// Runs the helper: only elevated, only on the service's own folder.
pub fn run(change: Result<Change, ()>) -> ExitCode {
    #[cfg(windows)]
    crate::platform::detach_own_console();
    let outcome = match change {
        Err(()) => Outcome::BadArguments,
        Ok(_) if !system::is_elevated() => Outcome::NotAdmin,
        Ok(change) => match real_place() {
            Some(place) => apply(&place, &change, crate::store::unix_now()),
            None => Outcome::Unprotected,
        },
    };
    ExitCode::from(outcome.code() as u8)
}

fn real_place() -> Option<Place> {
    let data = system::service_data_dir()?;
    Some(Place {
        known: system::known_folders(&data)?,
        guard: Guard::system(),
        data,
    })
}

/// Makes the change, or says why not. Nothing is written unless every
/// check passes.
pub fn apply(place: &Place, change: &Change, now: u64) -> Outcome {
    let Place { data, guard, known } = place;
    if !data.join(crate::store::DEVICE_FILE).exists() {
        return Outcome::NotJoined;
    }
    if list::lock(data, guard).is_err() {
        return Outcome::Unprotected;
    }
    let read = list::read(data, guard);
    if *change == Change::Repair {
        return repair(place, read, now);
    }
    let mut config = match read {
        Ok(l) if l.dropped.is_empty() => l.config,
        _ => return Outcome::NeedsRepair,
    };
    let changed = match change {
        Change::Add {
            path,
            name,
            read_only,
        } => system::check_folder(path, known)
            .map_err(ChangeError::Folder)
            .and_then(|folder| {
                let id = list::fresh_id(
                    &config,
                    &list::trash_ids(data),
                    name,
                    &mut list::random_suffix,
                );
                list::add(&mut config, id, name, &folder, *read_only)
            }),
        Change::Set {
            id,
            name,
            read_only,
        } => check_opening(&config, id, *read_only, known)
            .and_then(|()| list::set(&mut config, id, name, *read_only)),
        Change::Remove { id } => list::remove(&mut config, id),
        Change::Repair => unreachable!("handled above"),
    };
    match changed.map(|()| list::write(data, &config, guard)) {
        Ok(Ok(())) => Outcome::Done,
        Ok(Err(_)) => Outcome::NotWritten,
        Err(e) => e.into(),
    }
}

/// Giving write access checks the folder once more. A missing one (an
/// unplugged drive) may still change: the service checks it when it is
/// back.
fn check_opening(
    config: &nexus_core::files::SharesConfig,
    id: &str,
    read_only: bool,
    known: &KnownFolders,
) -> Result<(), ChangeError> {
    let share = config.find(id).ok_or(ChangeError::Gone)?;
    if read_only || !share.read_only {
        return Ok(());
    }
    match system::check_folder(&share.path, known) {
        Ok(_) | Err(Refusal::Missing) => Ok(()),
        Err(r) => Err(ChangeError::Folder(r)),
    }
}

/// Moves the old file aside, then writes the entries that can be kept.
fn repair(place: &Place, read: Result<list::Loaded, ListProblem>, now: u64) -> Outcome {
    let keep = match read {
        Ok(l) if l.dropped.is_empty() => return Outcome::Done,
        Ok(l) => l.config,
        // Whoever wrote that file, it was not certainly an administrator.
        Err(_) => Default::default(),
    };
    let path = nexus_files::shares_file::path_in(&place.data);
    if std::fs::rename(&path, list::backup_path(&place.data, now)).is_err() {
        return Outcome::NotWritten;
    }
    match list::write(&place.data, &keep, &place.guard) {
        Ok(()) => Outcome::Done,
        Err(_) => Outcome::NotWritten,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_round_trip() {
        let all = [
            Change::Add {
                path: "D:\\Mis \"fotos\"\\".into(),
                name: "Año 2024 --id x".into(),
                read_only: true,
            },
            Change::Set {
                id: "fotos-aaaaaa".into(),
                name: "Fotos".into(),
                read_only: false,
            },
            Change::Remove {
                id: "fotos-aaaaaa".into(),
            },
            Change::Repair,
        ];
        for change in all {
            assert_eq!(parse(&change.args()), Some(Ok(change)));
        }
        let args = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(parse(&args("service install")), None);
        for bad in [
            "shares",
            "shares list",
            "shares add --path D:\\x --name X",
            "shares add --path D:\\x --name X --mode all",
            "shares add --path D:\\x --name X --mode read-only --data-dir D:\\y",
            "shares set --id a --name X --mode read-only --path D:\\x",
            "shares remove",
            "shares remove --id a --id b",
            "shares repair --id a",
            "shares remove --id",
        ] {
            assert_eq!(parse(&args(bad)), Some(Err(())), "{bad}");
        }
    }

    #[test]
    fn exit_codes_round_trip() {
        let mut outcomes = vec![
            Outcome::Done,
            Outcome::BadArguments,
            Outcome::NotAdmin,
            Outcome::NotJoined,
            Outcome::Unprotected,
            Outcome::NeedsRepair,
            Outcome::NotWritten,
            Outcome::Gone,
            Outcome::Unknown(101),
        ];
        outcomes.extend(NameProblem::ALL.map(Outcome::Name));
        outcomes.extend(Refusal::ALL.map(Outcome::Folder));
        for o in outcomes {
            assert_eq!(Outcome::from_code(o.code()), o);
            assert!(o.code() < 256, "fits an exit code");
        }
    }

    #[cfg(windows)]
    mod on_disk {
        use std::path::Path;

        use super::*;
        use crate::files::acl::disk::tests::{set_list, test_guard};
        use crate::files::policy;
        use nexus_files::shares_file::path_in;

        /// A joined PC in a temporary folder, with a folder to share. The
        /// temp folder is inside AppData, so the known folders here are of
        /// a made-up PC whose app folder is the test's data folder.
        fn place(dir: &Path) -> (Place, PathBuf) {
            let root = policy::plain(&std::fs::canonicalize(dir).unwrap());
            let data = root.join("Agent");
            std::fs::create_dir(&data).unwrap();
            std::fs::write(data.join("device.toml"), "x").unwrap();
            let shared = root.join("Fotos");
            std::fs::create_dir_all(shared.join("2024")).unwrap();
            let known = KnownFolders {
                windows: "C:\\Windows".into(),
                program_data: "C:\\ProgramData".into(),
                users: "Q:\\Users".into(),
                app: vec![data.clone()],
                ..KnownFolders::default()
            };
            let guard = test_guard().0;
            (Place { data, guard, known }, shared)
        }

        fn add(path: &Path, name: &str) -> Change {
            Change::Add {
                path: path.display().to_string(),
                name: name.into(),
                read_only: true,
            }
        }

        #[test]
        fn changes_go_through_every_check() {
            let dir = tempfile::tempdir().unwrap();
            let (place, fotos) = place(dir.path());
            assert_eq!(apply(&place, &add(&fotos, "Fotos"), 1), Outcome::Done);
            let config = list::read(&place.data, &place.guard).unwrap().config;
            let id = config.shares[0].id.clone();
            assert!(id.starts_with("fotos-"));
            assert_eq!(config.shares[0].path, fotos.display().to_string());
            assert!(config.shares[0].read_only);

            for (change, why) in [
                (add(&fotos, "Otra"), Outcome::Folder(Refusal::Duplicate)),
                (
                    add(&fotos.join("2024"), "fotos"),
                    Outcome::Name(NameProblem::Taken),
                ),
                (add(&place.data, "Datos"), Outcome::Folder(Refusal::App)),
                (
                    add(Path::new("C:\\Windows"), "W"),
                    Outcome::Folder(Refusal::Windows),
                ),
                (
                    add(Path::new("\\\\pc\\x"), "N"),
                    Outcome::Folder(Refusal::Network),
                ),
                (Change::Remove { id: "no".into() }, Outcome::Gone),
            ] {
                assert_eq!(apply(&place, &change, 1), why, "{change:?}");
            }
            let after = list::read(&place.data, &place.guard).unwrap().config;
            assert_eq!(after, config, "nothing written");

            let open = Change::Set {
                id: id.clone(),
                name: "Fotos".into(),
                read_only: false,
            };
            assert_eq!(apply(&place, &open, 1), Outcome::Done);
            // A new share with the old name never gets the old id.
            let remove = Change::Remove { id: id.clone() };
            assert_eq!(apply(&place, &remove, 1), Outcome::Done);
            assert_eq!(apply(&place, &add(&fotos, "Fotos"), 1), Outcome::Done);
            let again = list::read(&place.data, &place.guard).unwrap().config;
            assert_ne!(again.shares[0].id, id);
        }

        #[test]
        fn a_list_anybody_could_write_is_never_used() {
            let dir = tempfile::tempdir().unwrap();
            let (place, fotos) = place(dir.path());
            let me = crate::files::system::own_sid().unwrap();
            set_list(
                &place.data,
                &format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;BU)"),
            );
            let planted = "[[shares]]\nid = \"c\"\npath = \"C:/\"\nread_only = false\n";
            let path = path_in(&place.data);
            std::fs::write(&path, planted).unwrap();
            // Locking the folder does not make the old file trusted.
            assert_eq!(
                apply(&place, &add(&fotos, "Fotos"), 5),
                Outcome::NeedsRepair
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), planted);
            assert_eq!(apply(&place, &Change::Repair, 5), Outcome::Done);
            let clean = list::read(&place.data, &place.guard).unwrap();
            assert!(clean.config.shares.is_empty(), "nothing of it is kept");
            assert_eq!(
                std::fs::read_to_string(list::backup_path(&place.data, 5)).unwrap(),
                planted
            );
        }

        #[test]
        fn entries_left_out_are_not_lost_silently() {
            let dir = tempfile::tempdir().unwrap();
            let (place, fotos) = place(dir.path());
            assert_eq!(apply(&place, &add(&fotos, "Fotos"), 1), Outcome::Done);
            let path = path_in(&place.data);
            let text = std::fs::read_to_string(&path).unwrap()
                + "\n[[shares]]\nid = \"Bad Id\"\npath = \"D:/x\"\n";
            let sddl = place.guard.file_sddl(&[]);
            crate::files::acl::disk::write_locked(&path, &text, &sddl).unwrap();
            assert_eq!(
                apply(&place, &add(&fotos.join("2024"), "2024"), 2),
                Outcome::NeedsRepair
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            assert_eq!(apply(&place, &Change::Repair, 2), Outcome::Done);
            let kept = list::read(&place.data, &place.guard).unwrap();
            assert_eq!(kept.config.shares.len(), 1, "the good entry stays");
            assert!(kept.dropped.is_empty());
            assert!(list::backup_path(&place.data, 2).exists());
        }

        #[test]
        fn without_a_device_nothing_is_created() {
            let dir = tempfile::tempdir().unwrap();
            let (place, fotos) = place(dir.path());
            std::fs::remove_file(place.data.join("device.toml")).unwrap();
            assert_eq!(apply(&place, &add(&fotos, "F"), 1), Outcome::NotJoined);
            assert!(!path_in(&place.data).exists());
        }
    }
}
