//! The sentences of the explorer: one for every error code of the file
//! client and the transfer queue, the questions before deleting, and how a
//! change ended. The device's own messages are never shown: they are for
//! logs, and they come from another device.

use nexus_core::files::{same_name, validate_name, EntryKind, PathError, RelPath, TrashItem};
use nexus_files::transfer::{AddError, FailCode};
use nexus_files::{ClientError, NetworkError};

use super::names;
use super::worker::{Change, Changed};
use crate::i18n::Texts;
use crate::view::{bytes_text, relative_time};

fn code(t: &Texts, code: &str) -> String {
    t.t(&format!("files.code.{code}"))
}

pub fn client_error(t: &Texts, e: &ClientError) -> String {
    match e {
        ClientError::InvalidPath(why) => name_problem(t, why),
        e => code(t, e.as_str()),
    }
}

pub fn fail_code(t: &Texts, e: FailCode) -> String {
    code(t, e.as_str())
}

pub fn add_error(t: &Texts, e: &AddError) -> String {
    match e {
        AddError::InvalidPath(why) => name_problem(t, why),
        AddError::NoName => code(t, "no_name"),
    }
}

/// Why a name or path is not allowed.
pub fn name_problem(t: &Texts, e: &PathError) -> String {
    t.t(match e {
        PathError::Empty => "files.name.empty",
        PathError::Colon
        | PathError::InvalidChar(_)
        | PathError::Separator
        | PathError::Absolute => "files.path.characters",
        PathError::Control => "files.name.bad",
        PathError::DeviceName(_) | PathError::Parent | PathError::CurrentDir => {
            "files.path.reserved"
        }
        PathError::TrailingDotOrSpace => "files.path.ending",
        PathError::PartialName => "files.path.partial",
        PathError::TooLong => "files.path.long",
        PathError::TooDeep => "files.path.deep",
    })
}

/// What is wrong with a new name in a folder with these entries. `but`:
/// the entry being renamed, which may only change its capitals.
pub fn new_name_problem<'a>(
    t: &Texts,
    name: &str,
    entries: impl IntoIterator<Item = &'a str>,
    but: Option<&str>,
) -> Option<String> {
    if let Err(e) = validate_name(name) {
        return Some(name_problem(t, &e));
    }
    entries
        .into_iter()
        .filter(|e| Some(*e) != but)
        .any(|e| same_name(e, name))
        .then(|| t.t("files.path.taken"))
}

/// A folder or device that cannot be shown: title and explanation.
pub fn cannot_show(t: &Texts, e: &ClientError, device: &str) -> (String, String) {
    let with = |key: &str| t.tf(key, &[("device", device)]);
    match e {
        ClientError::Network(NetworkError::NotAccepted) => (
            with("files.explore.not_accepted.title"),
            with("files.explore.not_accepted.body"),
        ),
        ClientError::Network(_) => (with("files.explore.no_answer.title"), client_error(t, e)),
        _ => (t.t("files.explore.failed.title"), client_error(t, e)),
    }
}

/// How many: "1 elemento", "3 elementos".
pub fn items(t: &Texts, n: usize) -> String {
    if n == 1 {
        t.t("files.items.one")
    } else {
        t.tf("files.items.many", &[("n", &n.to_string())])
    }
}

fn quoted(name: &str) -> String {
    names::short(name, 60)
}

/// Text with parts that stand out.
pub type Runs = Vec<(String, bool)>;

/// "boceto.psd y la carpeta música salen de Proyectos › Arcadia y quedan
/// en la papelera de ArcadiaPC...", with the names standing out.
pub fn delete_question(
    t: &Texts,
    chosen: &[(String, EntryKind)],
    trail: &str,
    device: &str,
) -> (String, Runs) {
    const NAMED: usize = 3;
    let title = match chosen {
        [(name, _)] => t.tf("files.delete.title.one", &[("name", &quoted(name))]),
        many => t.tf("files.delete.title", &[("items", &items(t, many.len()))]),
    };
    let named = if chosen.len() > NAMED + 1 {
        NAMED
    } else {
        chosen.len()
    };
    let more = chosen.len() - named;
    let mut runs: Runs = Vec::new();
    for (n, (name, kind)) in chosen[..named].iter().enumerate() {
        if n > 0 {
            let last = n == named - 1 && more == 0;
            let and = format!(" {} ", t.t("invites.and"));
            runs.push((if last { and } else { ", ".into() }, false));
        }
        if *kind == EntryKind::Dir {
            let mut words = t.t("files.delete.the_folder");
            if n == 0 {
                // It starts the sentence.
                words[..1].make_ascii_uppercase();
            }
            runs.push((format!("{words} "), false));
        }
        runs.push((quoted(name), true));
    }
    if more > 0 {
        let more = t.tf("files.delete.more", &[("n", &more.to_string())]);
        runs.push((format!(" {} {more}", t.t("invites.and")), false));
    }
    let key = if chosen.len() == 1 {
        "files.delete.body.one"
    } else {
        "files.delete.body"
    };
    let rest = t.tf(key, &[("trail", trail), ("device", device)]);
    runs.push((format!(" {rest}"), false));
    (title, runs)
}

/// The question before deleting for good: title, text, button.
pub fn purge_question(t: &Texts, item: Option<&TrashItem>, count: usize) -> [String; 3] {
    match item {
        Some(item) => {
            let name = item.path.rsplit('/').next().unwrap_or_default();
            [
                t.tf("files.purge.title.one", &[("name", &quoted(name))]),
                t.t("files.purge.body.one"),
                t.t("files.purge.confirm.one"),
            ]
        }
        None => [
            t.t("files.purge.title"),
            t.tf("files.purge.body", &[("items", &items(t, count))]),
            t.t("files.trash.empty"),
        ],
    }
}

/// A trashed item: its name, and where it was, its size and its time.
pub fn trash_row(t: &Texts, item: &TrashItem, share: &str, now: u64) -> (String, String) {
    let path = RelPath::parse(&item.path).unwrap_or_default();
    let name = names::show(path.name().unwrap_or_default());
    let parts = path.parts();
    let place = match parts.split_last() {
        Some((_, [])) | None => names::show(share),
        Some((_, folders)) => folders
            .iter()
            .map(|f| names::show(f))
            .collect::<Vec<_>>()
            .join(names::STEP),
    };
    let folder = item.kind == EntryKind::Dir;
    let from = t.tf(
        if folder {
            "files.trash.folder_from"
        } else {
            "files.trash.from"
        },
        &[("place", &names::short(&place, 60))],
    );
    let ago = now.saturating_sub(item.deleted_at.max(0) as u64);
    let time = if ago < 86_400 {
        let when = relative_time(t, ago);
        let key = match (folder, &item.deleted_by) {
            (false, Some(_)) => "files.trash.deleted_by",
            (true, Some(_)) => "files.trash.folder_deleted_by",
            (false, None) => "files.trash.deleted",
            (true, None) => "files.trash.folder_deleted",
        };
        let by = item.deleted_by.as_ref();
        let by = by.map(|c| names::short(&c.name, 40)).unwrap_or_default();
        t.tf(key, &[("when", &when), ("device", &by)])
    } else {
        let left = item.expires_at.saturating_sub(now as i64).max(0);
        match (left + 86_399) / 86_400 {
            0 | 1 => t.t("files.trash.left.one"),
            n => t.tf("files.trash.left", &[("n", &n.to_string())]),
        }
    };
    let size = bytes_text(t, item.size);
    (name, format!("{from} · {size} · {time}"))
}

/// What to tell when a change ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// A short note that goes away.
    Note(String),
    /// Title and text; stays until it is closed.
    Problem(String, String),
}

/// The line while a change runs.
pub fn working(t: &Texts, change: &Change) -> String {
    let (key, n) = match change {
        Change::Mkdir { .. } | Change::Rename { .. } => ("files.work.saving", 1),
        Change::Move { items } => ("files.work.moving", items.len()),
        Change::Delete { paths } => ("files.work.deleting", paths.len()),
        Change::Restore { .. } => ("files.work.restoring", 1),
        Change::Purge { .. } => ("files.work.purging", 1),
    };
    t.tf(key, &[("items", &items(t, n))])
}

pub fn said(t: &Texts, change: &Change, result: &Changed) -> Said {
    let done = items(t, result.done as usize);
    let Some((name, error)) = result.failed.first() else {
        let last = |p: &RelPath| quoted(p.name().unwrap_or_default());
        return Said::Note(match change {
            Change::Mkdir { path } => t.tf("files.said.folder", &[("name", &last(path))]),
            Change::Rename { name, .. } => t.tf("files.said.renamed", &[("name", &quoted(name))]),
            Change::Move { .. } => t.tf("files.said.moved", &[("items", &done)]),
            Change::Delete { .. } => t.tf("files.said.deleted", &[("items", &done)]),
            Change::Restore { item, to } => {
                let old = RelPath::parse(&item.path).unwrap_or_default();
                let at = to.as_ref().unwrap_or(&old);
                t.tf("files.said.restored", &[("name", &last(at))])
            }
            Change::Purge { id: Some(_) } => t.t("files.said.purged"),
            Change::Purge { id: None } => t.t("files.said.emptied"),
        });
    };
    let title = t.t(match change {
        Change::Mkdir { .. } => "files.failed.folder",
        Change::Rename { .. } => "files.failed.rename",
        Change::Move { .. } => "files.failed.move",
        Change::Delete { .. } => "files.failed.delete",
        Change::Restore { .. } => "files.failed.restore",
        Change::Purge { .. } => "files.failed.purge",
    });
    let why = client_error(t, error);
    let mut body = if name.is_empty() {
        why
    } else {
        format!("{}: {why}", quoted(name))
    };
    let others = result.failed.len() - 1 + result.left as usize;
    if result.done > 0 || others > 0 {
        body.push(' ');
        body.push_str(&t.tf(
            "files.failed.counts",
            &[
                ("done", &result.done.to_string()),
                ("failed", &(others + 1).to_string()),
            ],
        ));
    }
    Said::Problem(title, body)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::i18n::Lang;
    use nexus_core::device::DeviceId;
    use nexus_core::files::{Caller, ErrorCode};
    use nexus_files::{LocalError, ProtocolError};

    /// Every code there is. The `match`es below do not compile when a new
    /// one appears, so it cannot be forgotten here.
    fn server_codes() -> Vec<ErrorCode> {
        use ErrorCode::*;
        let all = vec![
            BadRequest,
            InvalidPath,
            UnknownShare,
            ShareMissing,
            NotFound,
            AlreadyExists,
            NotADirectory,
            IsADirectory,
            ReadOnly,
            LinkRefused,
            OffsetMismatch,
            HashMismatch,
            Busy,
            RateLimited,
            TooLarge,
            Protected,
            Io,
        ];
        for c in &all {
            match c {
                BadRequest | InvalidPath | UnknownShare | ShareMissing | NotFound
                | AlreadyExists | NotADirectory | IsADirectory | ReadOnly | LinkRefused
                | OffsetMismatch | HashMismatch | Busy | RateLimited | TooLarge | Protected
                | Io => {}
            }
        }
        all
    }

    fn network_codes() -> Vec<NetworkError> {
        use NetworkError::*;
        let all = vec![Connect, NotAccepted, TimedOut, Closed];
        for c in &all {
            match c {
                Connect | NotAccepted | TimedOut | Closed => {}
            }
        }
        all
    }

    fn protocol_codes() -> Vec<ProtocolError> {
        use ProtocolError::*;
        let all = vec![Greeting, BadFrame, Unexpected, BadName, TooManyEntries];
        for c in &all {
            match c {
                Greeting | BadFrame | Unexpected | BadName | TooManyEntries => {}
            }
        }
        all
    }

    fn local_codes() -> Vec<LocalError> {
        use LocalError::*;
        let all = vec![
            NotFound,
            AccessDenied,
            DiskFull,
            FileTooLarge,
            InUse,
            WrongKind,
            Other,
        ];
        for c in &all {
            match c {
                NotFound | AccessDenied | DiskFull | FileTooLarge | InUse | WrongKind | Other => {}
            }
        }
        all
    }

    fn path_errors() -> Vec<PathError> {
        use PathError::*;
        let all = vec![
            Absolute,
            Parent,
            CurrentDir,
            Colon,
            InvalidChar('?'),
            Control,
            DeviceName("CON".into()),
            TrailingDotOrSpace,
            PartialName,
            Empty,
            Separator,
            TooLong,
            TooDeep,
        ];
        for c in &all {
            match c {
                Absolute | Parent | CurrentDir | Colon | InvalidChar(_) | Control
                | DeviceName(_) | TrailingDotOrSpace | PartialName | Empty | Separator
                | TooLong | TooDeep => {}
            }
        }
        all
    }

    pub fn client_errors() -> Vec<ClientError> {
        let mut all: Vec<ClientError> = server_codes()
            .into_iter()
            .map(|code| ClientError::Server {
                code,
                message: "C:\\secreto".into(),
            })
            .collect();
        all.extend(network_codes().into_iter().map(ClientError::Network));
        all.extend(protocol_codes().into_iter().map(ClientError::Protocol));
        all.extend(local_codes().into_iter().map(ClientError::Local));
        all.extend(path_errors().into_iter().map(ClientError::InvalidPath));
        all.extend([ClientError::SourceTooShort, ClientError::Cancelled]);
        for e in &all {
            match e {
                ClientError::Server { .. }
                | ClientError::Network(_)
                | ClientError::Protocol(_)
                | ClientError::InvalidPath(_)
                | ClientError::Local(_)
                | ClientError::SourceTooShort
                | ClientError::Cancelled => {}
            }
        }
        all
    }

    pub fn fail_codes() -> Vec<FailCode> {
        let mut all = vec![
            FailCode::AlreadyExists,
            FailCode::HashMismatch,
            FailCode::RemoteChanging,
            FailCode::LocalChanging,
            FailCode::TooManyFiles,
            FailCode::Internal,
        ];
        all.extend(server_codes().into_iter().map(FailCode::Server));
        all.extend(network_codes().into_iter().map(FailCode::Network));
        all.extend(protocol_codes().into_iter().map(FailCode::Protocol));
        all.extend(local_codes().into_iter().map(FailCode::Local));
        for e in &all {
            match e {
                FailCode::AlreadyExists
                | FailCode::HashMismatch
                | FailCode::RemoteChanging
                | FailCode::LocalChanging
                | FailCode::TooManyFiles
                | FailCode::Server(_)
                | FailCode::Network(_)
                | FailCode::Protocol(_)
                | FailCode::Local(_)
                | FailCode::Internal => {}
            }
        }
        all
    }

    fn add_errors() -> Vec<AddError> {
        let mut all: Vec<AddError> = path_errors()
            .into_iter()
            .map(AddError::InvalidPath)
            .collect();
        all.push(AddError::NoName);
        for e in &all {
            match e {
                AddError::InvalidPath(_) | AddError::NoName => {}
            }
        }
        all
    }

    /// A sentence in this language: not a key, not English shown for a
    /// missing Spanish text, no code inside.
    fn is_sentence(text: &str) -> bool {
        text.contains(' ') && text.ends_with('.') && !text.contains("files.") && !text.contains('{')
    }

    #[test]
    fn every_code_has_a_sentence_in_both_languages() {
        let (es, en) = (Texts::new(Lang::Es), Texts::new(Lang::En));
        let check = |what: String, tell: &dyn Fn(&Texts) -> String| {
            let (a, b) = (tell(&es), tell(&en));
            assert!(is_sentence(&a), "es {what}: {a}");
            assert!(is_sentence(&b), "en {what}: {b}");
            assert_ne!(a, b, "{what} is not translated");
            assert!(!a.contains("secreto"), "the device's own message");
        };
        for e in client_errors() {
            check(format!("{e:?}"), &|t| client_error(t, &e));
            check(format!("{e:?}"), &|t| cannot_show(t, &e, "PC").1);
            assert!(!cannot_show(&es, &e, "PC").0.contains("files."));
        }
        for e in fail_codes() {
            check(format!("{e:?}"), &|t| fail_code(t, e));
        }
        for e in add_errors() {
            check(format!("{e:?}"), &|t| add_error(t, &e));
        }
    }

    #[test]
    fn a_device_that_does_not_know_this_one_is_no_plain_error() {
        let t = Texts::new(Lang::Es);
        let not = cannot_show(
            &t,
            &ClientError::Network(NetworkError::NotAccepted),
            "Laptop",
        );
        assert!(not.0.contains("Laptop"));
        let off = cannot_show(&t, &ClientError::Network(NetworkError::Connect), "Laptop");
        assert_ne!(not, off);
    }

    #[test]
    fn new_names_are_checked_before_asking_the_device() {
        let t = Texts::new(Lang::Es);
        let there = ["Notas.txt", "música"];
        let check = |name: &str, but| new_name_problem(&t, name, there, but);
        assert_eq!(check("fotos", None), None);
        assert_eq!(check("notas.TXT", None), Some(t.t("files.path.taken")));
        assert_eq!(check("notas.txt", Some("Notas.txt")), None);
        assert_eq!(
            check("Música", Some("Notas.txt")),
            Some(t.t("files.path.taken"))
        );
        assert_eq!(check("", None), Some(t.t("files.name.empty")));
        assert_eq!(check("a/b", None), Some(t.t("files.path.characters")));
        assert_eq!(check("con.txt", None), Some(t.t("files.path.reserved")));
        assert_eq!(check("fin.", None), Some(t.t("files.path.ending")));
    }

    fn plain(runs: &Runs) -> String {
        runs.iter().map(|(s, _)| s.as_str()).collect()
    }

    #[test]
    fn the_question_before_deleting_reads_like_the_mockup() {
        let t = Texts::new(Lang::Es);
        let two = [
            ("boceto-v2.psd".to_string(), EntryKind::File),
            ("música".to_string(), EntryKind::Dir),
        ];
        let (title, body) = delete_question(&t, &two, "Proyectos › Arcadia", "ArcadiaPC");
        assert_eq!(title, "¿Mover 2 elementos a la papelera?");
        assert_eq!(
            plain(&body),
            "boceto-v2.psd y la carpeta música salen de Proyectos › Arcadia y quedan en la \
             papelera de ArcadiaPC. Puedes restaurarlos durante 30 días."
        );
        let strong: Vec<&str> = body.iter().filter(|r| r.1).map(|r| r.0.as_str()).collect();
        assert_eq!(strong, ["boceto-v2.psd", "música"]);

        let folder = delete_question(&t, &two[1..], "Proyectos", "ArcadiaPC").1;
        assert!(plain(&folder).starts_with("La carpeta música sale de Proyectos"));

        let (title, body) = delete_question(&t, &two[..1], "Proyectos", "ArcadiaPC");
        assert_eq!(title, "¿Mover «boceto-v2.psd» a la papelera?");
        assert!(plain(&body).starts_with("boceto-v2.psd sale de Proyectos"));

        let many: Vec<_> = (0..9).map(|n| (format!("f{n}"), EntryKind::File)).collect();
        let (_, body) = delete_question(&t, &many, "P", "PC");
        assert!(plain(&body).starts_with("f0, f1, f2 y 6 más salen de P"));
        // Names from the other device cannot disguise themselves here.
        let bad = [("a\u{202e}gpj.exe".to_string(), EntryKind::File)];
        let (title, body) = delete_question(&t, &bad, "P", "PC");
        assert!(!title.contains('\u{202e}') && !plain(&body).contains('\u{202e}'));
    }

    fn trashed(path: &str, kind: EntryKind, ago: i64) -> TrashItem {
        const NOW: i64 = 10_000_000;
        TrashItem {
            id: "x".into(),
            path: path.into(),
            kind,
            size: 184 << 20,
            deleted_at: NOW - ago,
            expires_at: NOW - ago + 30 * 86_400,
            deleted_by: Some(Caller {
                device_id: DeviceId(2),
                name: "Laptop".into(),
            }),
        }
    }

    #[test]
    fn trash_rows_read_like_the_mockup() {
        let t = Texts::new(Lang::Es);
        let row = |i: &TrashItem| trash_row(&t, i, "Proyectos", 10_000_000);
        assert_eq!(
            row(&trashed("Arcadia/boceto-v2.psd", EntryKind::File, 60)),
            (
                "boceto-v2.psd".into(),
                "de Arcadia · 184 MB · borrado hace 1 min desde Laptop".into()
            )
        );
        assert_eq!(
            row(&trashed("Arcadia/música", EntryKind::Dir, 60)).1,
            "carpeta de Arcadia · 184 MB · borrada hace 1 min desde Laptop"
        );
        assert_eq!(
            row(&trashed(
                "Arcadia/salida/r.mp4",
                EntryKind::File,
                4 * 86_400
            ))
            .1,
            "de Arcadia › salida · 184 MB · quedan 26 días"
        );
        assert_eq!(
            row(&trashed("r.mp4", EntryKind::File, 29 * 86_400 + 9)).1,
            "de Proyectos · 184 MB · queda 1 día"
        );
        let mut unknown = trashed("r.mp4", EntryKind::File, 60);
        unknown.deleted_by = None;
        assert!(row(&unknown).1.ends_with("borrado hace 1 min"));
    }

    #[test]
    fn deleting_for_good_says_so() {
        for lang in [Lang::Es, Lang::En] {
            let t = Texts::new(lang);
            let item = trashed("Arcadia/a.txt", EntryKind::File, 60);
            for texts in [
                purge_question(&t, Some(&item), 0),
                purge_question(&t, None, 3),
                purge_question(&t, None, 1),
            ] {
                for text in texts {
                    assert!(!text.contains("files.") && !text.contains('{'), "{text}");
                }
            }
            assert!(purge_question(&t, Some(&item), 0)[0].contains("a.txt"));
            assert!(purge_question(&t, None, 3)[1].contains('3'));
        }
    }

    #[test]
    fn every_change_says_how_it_ended() {
        let path = |p: &str| RelPath::parse(p).unwrap();
        let item = trashed("Arcadia/a.txt", EntryKind::File, 60);
        let changes = [
            Change::Mkdir { path: path("n") },
            Change::Rename {
                path: path("a"),
                name: "b".into(),
            },
            Change::Move {
                items: vec![(path("a"), path("b/a"))],
            },
            Change::Delete {
                paths: vec![path("a")],
            },
            Change::Restore {
                item: item.clone(),
                to: None,
            },
            Change::Restore {
                item,
                to: Some(path("Arcadia/a (restaurado).txt")),
            },
            Change::Purge {
                id: Some("x".into()),
            },
            Change::Purge { id: None },
        ];
        let t = Texts::new(Lang::Es);
        let good = Changed {
            done: 1,
            ..Changed::default()
        };
        let bad = Changed {
            done: 2,
            failed: vec![(
                "a.txt".into(),
                ClientError::Server {
                    code: ErrorCode::ReadOnly,
                    message: String::new(),
                },
            )],
            left: 3,
        };
        for change in &changes {
            let Said::Note(note) = said(&t, change, &good) else {
                panic!("{change:?}");
            };
            let Said::Problem(title, body) = said(&t, change, &bad) else {
                panic!("{change:?}");
            };
            assert!(body.starts_with("a.txt: ") && body.contains("4"), "{body}");
            for text in [note, title, body, working(&t, change)] {
                assert!(!text.contains("files.") && !text.contains('{'), "{text}");
            }
        }
        let Said::Note(note) = said(&t, &changes[5], &good) else {
            panic!();
        };
        assert!(note.contains("a (restaurado).txt"), "{note}");
    }
}
