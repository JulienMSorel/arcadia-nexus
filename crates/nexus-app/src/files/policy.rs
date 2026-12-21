//! Which folders may be shared. Pure: the facts about the folder
//! ([`Facts`]) and this PC's known folders ([`KnownFolders`]) are passed
//! in (`super::system` reads them), so every rule is unit tested. The
//! elevated helper runs this check before writing `shares.toml`, and the
//! service runs it again on every entry it loads: the service is SYSTEM,
//! so nothing it is told to share is taken on trust.

use std::path::{Path, PathBuf};

use nexus_core::files::Share;
use serde::{Deserialize, Serialize};

/// Longest share name.
pub const MAX_NAME_CHARS: usize = 64;

/// Folders at the root of every drive that belong to Windows.
const DRIVE_SYSTEM_DIRS: [&str; 3] = ["$recycle.bin", "system volume information", "recovery"];

/// Why a folder is not shared. The names go to `status.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Not a full local path (`X:\...`).
    BadPath,
    /// A network path or a mapped network drive.
    Network,
    /// It does not exist (now).
    Missing,
    NotAFolder,
    /// The folder, or one on the way to it, is a link or a junction.
    Link,
    DriveRoot,
    /// The Windows folder and the like.
    Windows,
    ProgramFiles,
    ProgramData,
    /// Arcadia Nexus's own folders.
    App,
    /// `C:\Users`, or somebody's whole profile folder.
    Profile,
    AppData,
    /// A folder that holds one of the above.
    ContainsForbidden,
    /// Already shared (the same folder).
    Duplicate,
    /// A reason from a newer version.
    #[serde(other)]
    Other,
}

impl Refusal {
    pub const ALL: [Refusal; 15] = [
        Refusal::BadPath,
        Refusal::Network,
        Refusal::Missing,
        Refusal::NotAFolder,
        Refusal::Link,
        Refusal::DriveRoot,
        Refusal::Windows,
        Refusal::ProgramFiles,
        Refusal::ProgramData,
        Refusal::App,
        Refusal::Profile,
        Refusal::AppData,
        Refusal::ContainsForbidden,
        Refusal::Duplicate,
        Refusal::Other,
    ];

    /// The sentence for it.
    pub fn key(self) -> &'static str {
        match self {
            Refusal::BadPath => "files.refused.bad_path",
            Refusal::Network => "files.refused.network",
            Refusal::Missing => "files.refused.missing",
            Refusal::NotAFolder => "files.refused.not_a_folder",
            Refusal::Link => "files.refused.link",
            Refusal::DriveRoot => "files.refused.drive_root",
            Refusal::Windows => "files.refused.windows",
            Refusal::ProgramFiles => "files.refused.program_files",
            Refusal::ProgramData => "files.refused.program_data",
            Refusal::App => "files.refused.app",
            Refusal::Profile => "files.refused.profile",
            Refusal::AppData => "files.refused.app_data",
            Refusal::ContainsForbidden => "files.refused.contains",
            Refusal::Duplicate => "files.refused.duplicate",
            Refusal::Other => "files.refused.other",
        }
    }
}

/// This PC's folders that must never be shared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownFolders {
    /// `C:\Windows`.
    pub windows: PathBuf,
    /// `C:\Program Files`, `C:\Program Files (x86)`.
    pub program_files: Vec<PathBuf>,
    /// `C:\ProgramData`.
    pub program_data: PathBuf,
    /// `C:\Users`.
    pub users: PathBuf,
    /// Every profile folder Windows lists (also those moved out of
    /// `C:\Users`).
    pub profiles: Vec<PathBuf>,
    /// The app's own: the agent data folder, the coordinator's, the
    /// install folder, the folder of the running exe.
    pub app: Vec<PathBuf>,
}

impl KnownFolders {
    /// The folders the file server must refuse on every request, whatever
    /// a share says: nothing in them can ever belong to a share.
    pub fn never_served(&self) -> Vec<PathBuf> {
        self.app
            .iter()
            .chain(&self.program_files)
            .chain([&self.windows, &self.program_data])
            .cloned()
            .chain(self.profiles.iter().map(|p| p.join("AppData")))
            .collect()
    }
}

/// What the disk says about a path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// The path as resolved by Windows; `None` when it does not exist or
    /// cannot be opened.
    pub canonical: Option<PathBuf>,
    pub is_dir: bool,
    /// A symbolic link, junction or mount point is somewhere in the path.
    pub through_link: bool,
    /// The drive is a mapped network drive.
    pub remote: bool,
}

/// A local path as lowercase names under a drive letter: `C:\Users\Ana` is
/// `("c", ["users", "ana"])`. `Err` for anything that is not a full local
/// path.
fn split(path: &str) -> Result<(char, Vec<String>), Refusal> {
    let text = path.replace('/', "\\");
    let text = match text.strip_prefix("\\\\?\\") {
        Some(rest) if rest.to_lowercase().starts_with("unc\\") => return Err(Refusal::Network),
        Some(rest) => rest,
        None if text.starts_with("\\\\.\\") => return Err(Refusal::BadPath),
        None if text.starts_with("\\\\") => return Err(Refusal::Network),
        None => &text,
    };
    let mut chars = text.chars();
    let (drive, colon, slash) = (chars.next(), chars.next(), chars.next());
    let drive = match (drive, colon, slash) {
        (Some(d), Some(':'), Some('\\')) if d.is_ascii_alphabetic() => d.to_ascii_lowercase(),
        _ => return Err(Refusal::BadPath),
    };
    let mut names = Vec::new();
    for name in text[3..].split('\\').filter(|n| !n.is_empty()) {
        let odd = name == "."
            || name == ".."
            || name
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'));
        if odd {
            return Err(Refusal::BadPath);
        }
        names.push(name.to_lowercase());
    }
    Ok((drive, names))
}

/// Is this a full local path, by its text alone?
pub fn check_text(path: &str) -> Result<(), Refusal> {
    split(path).map(drop)
}

/// How two local paths relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Same,
    /// The first is inside the second.
    Inside,
    /// The first holds the second.
    Holds,
    Apart,
}

/// Compares two paths the way Windows does (case-insensitive, with or
/// without the `\\?\` prefix).
pub fn relation(a: &Path, b: &Path) -> Relation {
    let (Ok(a), Ok(b)) = (split(&a.to_string_lossy()), split(&b.to_string_lossy())) else {
        return Relation::Apart;
    };
    if a.0 != b.0 {
        return Relation::Apart;
    }
    match (a.1.starts_with(&b.1), b.1.starts_with(&a.1)) {
        (true, true) => Relation::Same,
        (true, false) => Relation::Inside,
        (false, true) => Relation::Holds,
        (false, false) => Relation::Apart,
    }
}

fn within(a: &Path, b: &Path) -> bool {
    matches!(relation(a, b), Relation::Same | Relation::Inside)
}

/// The path without the `\\?\` prefix `canonicalize` adds, for the file
/// and the screen.
pub fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix("\\\\?\\") {
        Some(rest) if !rest.to_lowercase().starts_with("unc\\") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// May `path` be shared? The answer is the real folder to store (resolved
/// by Windows, without prefix), or why not. Whatever the text says, the
/// rules look at the resolved path.
pub fn check_folder(path: &str, facts: &Facts, known: &KnownFolders) -> Result<PathBuf, Refusal> {
    split(path)?;
    if facts.remote {
        return Err(Refusal::Network);
    }
    // A link is refused even when its target is gone.
    if facts.through_link {
        return Err(Refusal::Link);
    }
    let real = facts.canonical.as_deref().ok_or(Refusal::Missing)?;
    if !facts.is_dir {
        return Err(Refusal::NotAFolder);
    }
    let (_, names) = split(&real.to_string_lossy())?;
    let Some(first) = names.first() else {
        return Err(Refusal::DriveRoot);
    };
    if DRIVE_SYSTEM_DIRS.contains(&first.as_str()) || within(real, &known.windows) {
        return Err(Refusal::Windows);
    }
    // Before ProgramData and Program Files: the clearer reason.
    if known.app.iter().any(|d| within(real, d)) {
        return Err(Refusal::App);
    }
    if known.program_files.iter().any(|d| within(real, d)) {
        return Err(Refusal::ProgramFiles);
    }
    if within(real, &known.program_data) {
        return Err(Refusal::ProgramData);
    }
    if relation(real, &known.users) == Relation::Same {
        return Err(Refusal::Profile);
    }
    let child_of_users = real
        .parent()
        .is_some_and(|p| relation(p, &known.users) == Relation::Same);
    if child_of_users
        || known
            .profiles
            .iter()
            .any(|p| relation(real, p) == Relation::Same)
    {
        return Err(Refusal::Profile);
    }
    if in_app_data(real, known) {
        return Err(Refusal::AppData);
    }
    let holds = |d: &Path| relation(real, d) == Relation::Holds;
    let mut forbidden = known
        .app
        .iter()
        .chain(&known.program_files)
        .chain(&known.profiles)
        .chain([&known.windows, &known.program_data, &known.users]);
    if forbidden.any(|d| holds(d)) {
        return Err(Refusal::ContainsForbidden);
    }
    Ok(plain(real))
}

/// `<profile>\AppData` or something in it, for any user of this PC.
fn in_app_data(real: &Path, known: &KnownFolders) -> bool {
    if known
        .profiles
        .iter()
        .any(|p| within(real, &p.join("AppData")))
    {
        return true;
    }
    // Profiles Windows does not list (a deleted account's folder).
    match (
        split(&real.to_string_lossy()),
        split(&known.users.to_string_lossy()),
    ) {
        (Ok((d, names)), Ok((ud, users))) => {
            d == ud
                && names.starts_with(&users)
                && names.get(users.len() + 1).is_some_and(|n| n == "appdata")
        }
        _ => false,
    }
}

/// The new folder next to the ones already shared (`real` is what
/// [`check_folder`] answered). `skip` is the share being changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlap {
    None,
    /// Allowed, with a warning: files are then reachable through both, and
    /// the wider share's mode applies to them too.
    Inside(String),
    Holds(String),
}

pub fn overlap(real: &Path, shares: &[Share], skip: Option<&str>) -> Result<Overlap, Refusal> {
    let mut found = Overlap::None;
    for s in shares.iter().filter(|s| Some(s.id.as_str()) != skip) {
        match relation(real, Path::new(&s.path)) {
            Relation::Same => return Err(Refusal::Duplicate),
            Relation::Inside if found == Overlap::None => found = Overlap::Inside(s.name.clone()),
            Relation::Holds if found == Overlap::None => found = Overlap::Holds(s.name.clone()),
            _ => {}
        }
    }
    Ok(found)
}

/// Why a share name is not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    /// Over [`MAX_NAME_CHARS`].
    TooLong,
    /// Control or invisible formatting characters.
    BadCharacter,
    /// Another share has this name.
    Taken,
}

impl NameProblem {
    pub const ALL: [NameProblem; 4] = [
        NameProblem::Empty,
        NameProblem::TooLong,
        NameProblem::BadCharacter,
        NameProblem::Taken,
    ];

    pub fn key(self) -> &'static str {
        match self {
            NameProblem::Empty => "files.name.empty",
            NameProblem::TooLong => "files.name.long",
            NameProblem::BadCharacter => "files.name.bad",
            NameProblem::Taken => "files.name.taken",
        }
    }
}

/// The name to store (trimmed), or what is wrong with it.
pub fn check_name(name: &str, shares: &[Share], skip: Option<&str>) -> Result<String, NameProblem> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(NameProblem::TooLong);
    }
    // Direction marks and zero-width characters could make a name look
    // like another one.
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    if name.chars().any(hidden) {
        return Err(NameProblem::BadCharacter);
    }
    let taken = shares
        .iter()
        .filter(|s| Some(s.id.as_str()) != skip)
        .any(|s| s.name.trim().to_lowercase() == name.to_lowercase());
    if taken {
        return Err(NameProblem::Taken);
    }
    Ok(name.to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn pc() -> KnownFolders {
        let p = PathBuf::from;
        KnownFolders {
            windows: p("C:\\Windows"),
            program_files: vec![p("C:\\Program Files"), p("C:\\Program Files (x86)")],
            program_data: p("C:\\ProgramData"),
            users: p("C:\\Users"),
            profiles: vec![p("C:\\Users\\Ana"), p("E:\\Perfiles\\Beto")],
            app: vec![
                p("C:\\ProgramData\\Arcadia Nexus"),
                p("C:\\Program Files\\Arcadia Nexus"),
                p("D:\\Nexus\\App"),
            ],
        }
    }

    /// A folder that exists as written.
    fn there(path: &str) -> Facts {
        Facts {
            canonical: Some(PathBuf::from(format!("\\\\?\\{path}"))),
            is_dir: true,
            ..Facts::default()
        }
    }

    fn check(path: &str) -> Result<PathBuf, Refusal> {
        check_folder(path, &there(path), &pc())
    }

    #[test]
    fn normal_folders_are_fine() {
        for path in [
            "C:\\Users\\Ana\\Documents",
            "C:\\Users\\Ana\\Pictures\\2024",
            "C:\\Users\\Ana\\Desktop",
            "C:\\Users\\Ana\\OneDrive\\Documentos",
            "C:\\Users\\Public\\Documents",
            "E:\\Perfiles\\Beto\\Music",
            "D:\\Proyectos",
            "D:\\Nexus\\Otra",
            "C:\\WindowsBackup",
            "C:\\Program Files Extra",
            "D:\\Windows",
        ] {
            assert_eq!(check(path), Ok(PathBuf::from(path)), "{path}");
        }
    }

    #[test]
    fn forbidden_folders_are_refused() {
        for (path, why) in [
            ("C:\\", Refusal::DriveRoot),
            ("D:\\", Refusal::DriveRoot),
            ("C:\\Windows", Refusal::Windows),
            ("c:\\windows\\System32\\config", Refusal::Windows),
            ("D:\\$Recycle.Bin\\S-1-5-18", Refusal::Windows),
            ("D:\\System Volume Information", Refusal::Windows),
            ("C:\\Program Files", Refusal::ProgramFiles),
            ("C:\\PROGRAM FILES (X86)\\Juego", Refusal::ProgramFiles),
            ("C:\\ProgramData", Refusal::ProgramData),
            ("C:\\ProgramData\\Otro", Refusal::ProgramData),
            ("C:\\ProgramData\\Arcadia Nexus\\Agent", Refusal::App),
            ("C:\\ProgramData\\Arcadia Nexus\\Coordinator", Refusal::App),
            ("C:\\Program Files\\Arcadia Nexus", Refusal::App),
            ("D:\\Nexus\\App\\sub", Refusal::App),
            ("C:\\Users", Refusal::Profile),
            ("C:\\Users\\Ana", Refusal::Profile),
            ("C:\\Users\\Cuenta borrada", Refusal::Profile),
            ("C:\\Users\\Public", Refusal::Profile),
            ("E:\\Perfiles\\Beto", Refusal::Profile),
            ("C:\\Users\\Ana\\AppData", Refusal::AppData),
            ("C:\\Users\\Ana\\appdata\\Roaming\\X", Refusal::AppData),
            (
                "C:\\Users\\Cuenta borrada\\AppData\\Local",
                Refusal::AppData,
            ),
            ("E:\\Perfiles\\Beto\\AppData\\Local", Refusal::AppData),
            ("E:\\Perfiles", Refusal::ContainsForbidden),
            ("D:\\Nexus", Refusal::ContainsForbidden),
        ] {
            assert_eq!(check(path), Err(why), "{path}");
        }
    }

    #[test]
    fn only_full_local_paths() {
        for (path, why) in [
            ("", Refusal::BadPath),
            ("Fotos", Refusal::BadPath),
            ("\\Fotos", Refusal::BadPath),
            ("C:Fotos", Refusal::BadPath),
            ("C:", Refusal::BadPath),
            ("C:\\Fotos\\..\\Windows", Refusal::BadPath),
            ("C:\\Fotos:oculto", Refusal::BadPath),
            ("\\\\.\\PhysicalDrive0", Refusal::BadPath),
            ("\\\\servidor\\fotos", Refusal::Network),
            ("//servidor/fotos", Refusal::Network),
            ("\\\\?\\UNC\\servidor\\fotos", Refusal::Network),
        ] {
            assert_eq!(check(path), Err(why), "{path}");
        }
        let mapped = Facts {
            remote: true,
            ..there("Z:\\Fotos")
        };
        assert_eq!(
            check_folder("Z:\\Fotos", &mapped, &pc()),
            Err(Refusal::Network)
        );
        // A drive letter that turns out to be a network path.
        let net = Facts {
            canonical: Some(PathBuf::from("\\\\?\\UNC\\servidor\\fotos")),
            is_dir: true,
            ..Facts::default()
        };
        assert_eq!(
            check_folder("Z:\\Fotos", &net, &pc()),
            Err(Refusal::Network)
        );
    }

    #[test]
    fn the_real_path_decides_not_the_text() {
        // A short (8.3) name, or a drive made with `subst`.
        let to_windows = Facts {
            canonical: Some(PathBuf::from("\\\\?\\C:\\Windows\\System32")),
            is_dir: true,
            ..Facts::default()
        };
        assert_eq!(
            check_folder("X:\\", &to_windows, &pc()),
            Err(Refusal::Windows)
        );
        let subst = there("C:\\Users\\Ana\\Documents");
        assert_eq!(
            check_folder("X:\\", &subst, &pc()),
            Ok(PathBuf::from("C:\\Users\\Ana\\Documents"))
        );
    }

    #[test]
    fn links_files_and_missing_folders_are_refused() {
        let link = Facts {
            through_link: true,
            ..there("D:\\Fotos")
        };
        assert_eq!(check_folder("D:\\Enlace", &link, &pc()), Err(Refusal::Link));
        let broken = Facts {
            through_link: true,
            ..Facts::default()
        };
        assert_eq!(
            check_folder("D:\\Enlace", &broken, &pc()),
            Err(Refusal::Link)
        );
        assert_eq!(
            check_folder("D:\\Nada", &Facts::default(), &pc()),
            Err(Refusal::Missing)
        );
        let file = Facts {
            is_dir: false,
            ..there("D:\\a.txt")
        };
        assert_eq!(
            check_folder("D:\\a.txt", &file, &pc()),
            Err(Refusal::NotAFolder)
        );
    }

    #[test]
    fn overlapping_shares() {
        let shares = [
            Share::new("fotos", "Fotos", "D:\\Fotos"),
            Share::new("docs", "Docs", "D:\\Docs\\Trabajo"),
        ];
        let at = |p: &str| overlap(Path::new(p), &shares, None);
        assert_eq!(at("d:\\FOTOS"), Err(Refusal::Duplicate));
        assert_eq!(at("D:\\Fotos\\2024"), Ok(Overlap::Inside("Fotos".into())));
        assert_eq!(at("D:\\Docs"), Ok(Overlap::Holds("Docs".into())));
        assert_eq!(at("D:\\Fotos2"), Ok(Overlap::None));
        assert_eq!(at("E:\\Fotos"), Ok(Overlap::None));
        assert_eq!(
            overlap(Path::new("D:\\Fotos"), &shares, Some("fotos")),
            Ok(Overlap::None),
            "a share does not clash with itself"
        );
    }

    #[test]
    fn names() {
        let shares = [Share::new("fotos", "Fotos", "D:\\Fotos")];
        assert_eq!(check_name("  Música ", &shares, None), Ok("Música".into()));
        assert_eq!(check_name(" ", &shares, None), Err(NameProblem::Empty));
        assert_eq!(check_name("fotos", &shares, None), Err(NameProblem::Taken));
        assert_eq!(
            check_name("FOTOS", &shares, Some("fotos")),
            Ok("FOTOS".into())
        );
        assert_eq!(
            check_name(&"x".repeat(65), &shares, None),
            Err(NameProblem::TooLong)
        );
        for bad in ["a\nb", "a\u{202e}b", "a\u{200b}"] {
            assert_eq!(
                check_name(bad, &shares, None),
                Err(NameProblem::BadCharacter)
            );
        }
    }

    #[test]
    fn plain_paths_and_status_names() {
        assert_eq!(
            plain(Path::new("\\\\?\\D:\\Fotos")),
            PathBuf::from("D:\\Fotos")
        );
        assert_eq!(plain(Path::new("D:\\Fotos")), PathBuf::from("D:\\Fotos"));
        for r in Refusal::ALL {
            let json = serde_json::to_string(&r).unwrap();
            assert_eq!(serde_json::from_str::<Refusal>(&json).unwrap(), r);
        }
        assert_eq!(
            serde_json::from_str::<Refusal>("\"from_the_future\"").unwrap(),
            Refusal::Other
        );
    }
}
