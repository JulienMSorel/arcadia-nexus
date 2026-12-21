//! What the "This computer shares" screen shows, as pure functions: the
//! rows from `shares.toml` and the service's status, the notices above
//! them, the form's checks and the sentence for each outcome.

use std::path::{Path, PathBuf};

use nexus_core::device::Role;
use nexus_core::files::Share;

use super::helper::{Change, Outcome};
use super::list::Loaded;
use super::policy::{check_name, overlap, relation, NameProblem, Overlap, Refusal, Relation};
use super::state::{FilesState, Running, ShareState};
use super::worker::{Ended, Local};
use crate::i18n::Texts;
use crate::invites_view::join_names;
use crate::status::StatusFile;
use crate::view::{AgentState, Dot};

/// What the service does with a share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    Served,
    /// In the list, but the service has not said anything about it (it was
    /// just added, or the service does not run).
    Waiting,
    Refused(Refusal),
}

/// One share on the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub name: String,
    /// `None` when this Windows account may not see the folders.
    pub path: Option<String>,
    pub read_only: bool,
    pub state: RowState,
}

fn row_state(state: Option<&ShareState>) -> RowState {
    match state {
        None => RowState::Waiting,
        Some(ShareState { refused: None, .. }) => RowState::Served,
        Some(ShareState {
            refused: Some(why), ..
        }) => RowState::Refused(*why),
    }
}

/// The rows: from the list when this account may read it, else from the
/// service's status (names only).
pub fn rows(local: Option<&Local>, status: Option<&FilesState>) -> Vec<Row> {
    let states = status.map(|s| s.shares.as_slice()).unwrap_or_default();
    match local {
        Some(Local::Read(l)) => l
            .config
            .shares
            .iter()
            .map(|s| Row {
                id: s.id.clone(),
                name: s.name.clone(),
                path: Some(s.path.clone()),
                read_only: s.read_only,
                state: row_state(states.iter().find(|x| x.id == s.id)),
            })
            .collect(),
        _ => states
            .iter()
            .map(|s| Row {
                id: s.id.clone(),
                name: s.name.clone(),
                path: None,
                read_only: s.read_only,
                state: row_state(Some(s)),
            })
            .collect(),
    }
}

/// The line under a row's folder when it is not simply being shared.
pub fn row_note(t: &Texts, row: &Row, service_runs: bool) -> Option<String> {
    match row.state {
        RowState::Served => None,
        RowState::Waiting if service_runs => Some(t.t("files.row.waiting")),
        RowState::Waiting => None,
        RowState::Refused(Refusal::Missing) => Some(t.t("files.row.missing")),
        RowState::Refused(why) => Some(t.tf("files.row.refused", &[("detail", &t.t(why.key()))])),
    }
}

/// The band under the tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub dot: Dot,
    /// Runs of text; `true` is highlighted.
    pub runs: Vec<(String, bool)>,
}

pub fn banner(
    t: &Texts,
    device: &str,
    agent: AgentState,
    status: Option<&FilesState>,
    rows: &[Row],
) -> Banner {
    let warn = |text: String| Banner {
        dot: Dot::Warn,
        runs: vec![(text, false)],
    };
    if agent != AgentState::Running {
        return Banner {
            dot: Dot::Offline,
            runs: vec![(t.t("files.banner.stopped"), false)],
        };
    }
    let running = status.map_or(Running::Unknown, |s| s.running);
    let detail = status.map(|s| s.detail.as_str()).unwrap_or_default();
    match running {
        Running::Yes => {}
        Running::BindFailed => {
            return warn(t.tf("files.banner.bind_failed", &[("detail", detail)]))
        }
        Running::Unprotected => {
            return warn(t.tf("files.banner.unprotected", &[("detail", detail)]))
        }
        Running::Waiting | Running::Guest => return warn(t.t("files.banner.waiting")),
        Running::Unknown => return warn(t.t("files.banner.old_service")),
    }
    let served = rows.iter().filter(|r| r.state == RowState::Served).count();
    if served == 0 {
        return Banner {
            dot: Dot::Offline,
            runs: vec![(t.tf("files.banner.none", &[("name", device)]), false)],
        };
    }
    let count = served.to_string();
    let args = [("name", device), ("count", count.as_str())];
    let key = if served == 1 {
        "files.banner.one"
    } else {
        "files.banner.many"
    };
    Banner {
        dot: Dot::Ok,
        runs: vec![
            (t.tf(key, &args), true),
            (format!(" · {}", t.t("files.banner.who")), false),
        ],
    }
}

/// Something about the list the person should know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// Offers to put the list in order ([`Change::Repair`]).
    pub repair: bool,
}

/// How many entries were left out, from whoever could read the list.
fn dropped(local: Option<&Local>, status: Option<&FilesState>) -> usize {
    match local {
        Some(Local::Read(Loaded { dropped, .. })) => dropped.len(),
        _ => status.map_or(0, |s| s.dropped as usize),
    }
}

pub fn notices(t: &Texts, local: Option<&Local>, status: Option<&FilesState>) -> Vec<Notice> {
    let mut list = Vec::new();
    if let Some(problem) = status.and_then(|s| s.problem) {
        list.push(Notice {
            title: t.t("files.list.title"),
            body: t.t(problem.key()),
            repair: true,
        });
    } else {
        let count = dropped(local, status);
        if count > 0 {
            list.push(Notice {
                title: if count == 1 {
                    t.t("files.dropped.one")
                } else {
                    t.tf("files.dropped.many", &[("count", &count.to_string())])
                },
                body: t.t("files.dropped.body"),
                repair: true,
            });
        }
    }
    if status.is_some_and(|s| s.running == Running::Yes && s.firewall == Some(false)) {
        list.push(Notice {
            title: t.t("files.firewall.title"),
            body: t.t("files.firewall.body"),
            repair: false,
        });
    }
    list
}

/// Are changes possible? Not while the list needs to be put in order, so
/// nothing is lost without the person knowing.
pub fn can_change(local: Option<&Local>, status: Option<&FilesState>) -> bool {
    dropped(local, status) == 0 && status.is_none_or(|s| s.problem.is_none())
}

/// "Your devices that will see it", by name.
pub fn viewers(t: &Texts, status: Option<&StatusFile>) -> String {
    let mut names: Vec<String> = status
        .map(|s| {
            s.peers
                .iter()
                .filter(|p| p.role == Some(Role::Owner))
                .map(|p| p.name.clone())
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|n| n.to_lowercase());
    if names.is_empty() {
        t.t("files.form.viewers.none")
    } else {
        t.tf("files.form.viewers", &[("names", &join_names(t, &names))])
    }
}

// --------------------------------------------------------------- the form

/// "Share a folder", as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub path: String,
    pub name: String,
    /// The name was typed, so choosing another folder keeps it.
    pub name_typed: bool,
    pub read_only: bool,
    /// The last answer about a folder, and the text it was for.
    pub checked: Option<(String, Result<PathBuf, Refusal>)>,
}

impl Default for Form {
    fn default() -> Self {
        Form {
            path: String::new(),
            name: String::new(),
            name_typed: false,
            // CLAUDE.md rule 3: read-only unless chosen otherwise.
            read_only: true,
            checked: None,
        }
    }
}

/// The folder's own name, as the share's first name.
pub fn suggested_name(path: &str) -> String {
    Path::new(path.trim())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Form {
    /// A folder was typed or picked.
    pub fn set_path(&mut self, path: &str) {
        self.path = path.to_string();
        if !self.name_typed {
            self.name = suggested_name(path);
        }
    }

    pub fn set_name(&mut self, name: &str) {
        self.name = name.to_string();
        // Emptying the field asks for the folder's name again.
        self.name_typed = !name.trim().is_empty();
    }

    /// The change to ask for.
    pub fn change(&self) -> Change {
        Change::Add {
            path: self.path.trim().to_string(),
            name: self.name.trim().to_string(),
            read_only: self.read_only,
        }
    }
}

/// What the form says under its fields. Empty fields are not errors yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormView {
    pub folder_error: Option<String>,
    /// Allowed, but worth knowing.
    pub folder_warning: Option<String>,
    pub name_error: Option<String>,
    pub ready: bool,
}

/// The shares to compare with: the list, or what the status says of it.
pub fn known_shares(local: Option<&Local>, status: Option<&FilesState>) -> Vec<Share> {
    match local {
        Some(Local::Read(l)) => l.config.shares.clone(),
        _ => status
            .map(|s| {
                s.shares
                    .iter()
                    .map(|x| Share::new(x.id.clone(), x.name.clone(), ""))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

pub fn form_view(t: &Texts, form: &Form, shares: &[Share]) -> FormView {
    let mut view = FormView::default();
    let path = form.path.trim();
    let mut folder_ok = false;
    if let Some((_, result)) = form.checked.as_ref().filter(|(p, _)| p == path) {
        let judged = result
            .clone()
            .and_then(|real| overlap(&real, shares, None).map(|o| (real, o)));
        match judged {
            Ok((_, around)) => {
                folder_ok = true;
                view.folder_warning = match around {
                    Overlap::None => None,
                    Overlap::Inside(name) => Some(t.tf("files.form.inside", &[("name", &name)])),
                    Overlap::Holds(name) => Some(t.tf("files.form.holds", &[("name", &name)])),
                };
            }
            Err(why) if !path.is_empty() => view.folder_error = Some(t.t(why.key())),
            Err(_) => {}
        }
    }
    let name = check_name(&form.name, shares, None);
    match name {
        Ok(_) | Err(NameProblem::Empty) => {}
        Err(p) => view.name_error = Some(t.t(p.key())),
    }
    view.ready = folder_ok && name.is_ok();
    view
}

/// "Change" on a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub id: String,
    pub name: String,
    pub read_only: bool,
    /// The question about write access is on screen.
    pub asking: bool,
}

impl Edit {
    pub fn new(row: &Row) -> Edit {
        Edit {
            id: row.id.clone(),
            name: row.name.clone(),
            read_only: row.read_only,
            asking: false,
        }
    }

    pub fn change(&self) -> Change {
        Change::Set {
            id: self.id.clone(),
            name: self.name.trim().to_string(),
            read_only: self.read_only,
        }
    }

    /// Going from read-only to read-write is asked first.
    pub fn opens(&self, row: &Row) -> bool {
        row.read_only && !self.read_only
    }

    /// The line under the name, and whether there is something to save.
    pub fn check(&self, t: &Texts, row: &Row, shares: &[Share]) -> (Option<String>, bool) {
        match check_name(&self.name, shares, Some(&self.id)) {
            Err(p) => (Some(t.t(p.key())), false),
            Ok(name) => (None, name != row.name || self.read_only != row.read_only),
        }
    }
}

/// The share this one is inside of, for the text that asks about write
/// access: opening an outer folder opens the inner one through it.
pub fn shares_inside(row: &Row, rows: &[Row]) -> Vec<String> {
    let Some(path) = &row.path else {
        return Vec::new();
    };
    rows.iter()
        .filter(|r| r.id != row.id && r.read_only)
        .filter(|r| {
            r.path
                .as_ref()
                .is_some_and(|p| relation(Path::new(p), Path::new(path)) == Relation::Inside)
        })
        .map(|r| r.name.clone())
        .collect()
}

/// What to say when a change ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// It worked, or the person changed their mind: a short note.
    Note(String),
    /// It did not work: stays on screen.
    Error(String),
}

pub fn said(t: &Texts, change: &Change, ended: &Ended) -> Said {
    match ended {
        Ended::Declined => Said::Note(t.t("files.done.declined")),
        Ended::NotStarted(detail) => {
            Said::Error(t.tf("files.error.not_started", &[("detail", detail)]))
        }
        Ended::Finished(Outcome::Done) => Said::Note(match change {
            Change::Add { name, .. } => t.tf("files.done.added", &[("name", name)]),
            Change::Set { .. } => t.t("files.done.changed"),
            Change::Remove { .. } => t.t("files.done.removed"),
            Change::Repair => t.t("files.done.repaired"),
        }),
        Ended::Finished(outcome) => Said::Error(match outcome {
            Outcome::BadArguments | Outcome::NotAdmin | Outcome::Unknown(_) => t.tf(
                "files.error.other",
                &[("code", &outcome.code().to_string())],
            ),
            o => t.t(o.key()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::super::list::ListProblem;
    use super::*;
    use crate::i18n::Lang;
    use nexus_core::files::SharesConfig;

    fn t() -> Texts {
        Texts::new(Lang::Es)
    }

    fn shares() -> Vec<Share> {
        let mut p = Share::new("proyectos-b", "Proyectos", "D:\\Proyectos");
        p.read_only = false;
        vec![Share::new("fotos-a", "Fotos", "D:\\Fotos"), p]
    }

    fn local(dropped: usize) -> Local {
        Local::Read(Loaded {
            config: SharesConfig {
                shares: shares(),
                ..SharesConfig::default()
            },
            upgraded: false,
            dropped: vec!["shares[2]: missing path".into(); dropped],
        })
    }

    fn status() -> FilesState {
        FilesState {
            running: Running::Yes,
            firewall: Some(true),
            shares: shares().iter().map(|s| ShareState::new(s, None)).collect(),
            ..FilesState::default()
        }
    }

    #[test]
    fn rows_join_the_list_and_the_service() {
        let mut s = status();
        s.shares[1].refused = Some(Refusal::Missing);
        let list = rows(Some(&local(0)), Some(&s));
        assert_eq!(list[0].path.as_deref(), Some("D:\\Fotos"));
        assert_eq!(list[0].state, RowState::Served);
        assert!(!list[1].read_only);
        assert_eq!(row_note(&t(), &list[0], true), None);
        assert_eq!(
            row_note(&t(), &list[1], true),
            Some(t().t("files.row.missing"))
        );
        // Just added: the service has not looked yet.
        s.shares.pop();
        let list = rows(Some(&local(0)), Some(&s));
        assert_eq!(list[1].state, RowState::Waiting);
        assert!(row_note(&t(), &list[1], true).is_some());
        assert!(row_note(&t(), &list[1], false).is_none());
        // Another Windows account: names, no folders.
        let list = rows(Some(&Local::Hidden), Some(&status()));
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|r| r.path.is_none()));
        assert!(rows(None, None).is_empty());
        let refused = Row {
            state: RowState::Refused(Refusal::Windows),
            ..list[0].clone()
        };
        assert!(row_note(&t(), &refused, true).unwrap().contains("Windows"));
    }

    #[test]
    fn the_banner_says_who_sees_what() {
        let say = |agent, s: Option<&FilesState>, rows: &[Row]| {
            let b = banner(&t(), "ArcadiaPC", agent, s, rows);
            (
                b.dot,
                b.runs.iter().map(|r| r.0.as_str()).collect::<String>(),
            )
        };
        let s = status();
        let list = rows(Some(&local(0)), Some(&s));
        assert_eq!(
            say(AgentState::Running, Some(&s), &list),
            (
                Dot::Ok,
                "ArcadiaPC comparte 2 carpetas · solo tus equipos las ven · las personas \
                 invitadas no"
                    .to_string()
            )
        );
        let (_, one) = say(AgentState::Running, Some(&s), &list[..1]);
        assert!(one.starts_with("ArcadiaPC comparte 1 carpeta "));
        assert_eq!(say(AgentState::Running, Some(&s), &[]).0, Dot::Offline);
        assert_eq!(say(AgentState::Stale, Some(&s), &list).0, Dot::Offline);
        assert_eq!(say(AgentState::Running, None, &[]).0, Dot::Warn);
        let failed = FilesState {
            running: Running::BindFailed,
            detail: "en uso".into(),
            ..status()
        };
        let (dot, text) = say(AgentState::Running, Some(&failed), &list);
        assert_eq!(dot, Dot::Warn);
        assert!(text.contains("en uso"));
    }

    #[test]
    fn a_list_with_problems_is_never_changed_silently() {
        let s = status();
        assert!(notices(&t(), Some(&local(0)), Some(&s)).is_empty());
        assert!(can_change(Some(&local(0)), Some(&s)));
        let n = notices(&t(), Some(&local(2)), Some(&s));
        assert_eq!(n.len(), 1);
        assert!(n[0].repair && n[0].title.contains('2'));
        assert!(!can_change(Some(&local(2)), Some(&s)));
        let mut hidden = status();
        hidden.dropped = 1;
        assert!(!can_change(Some(&Local::Hidden), Some(&hidden)));

        for problem in ListProblem::ALL {
            let mut s = status();
            s.problem = Some(problem);
            assert!(!can_change(Some(&Local::Hidden), Some(&s)));
            assert!(notices(&t(), None, Some(&s))[0].repair);
        }
        let mut blocked = status();
        blocked.firewall = Some(false);
        let n = notices(&t(), Some(&local(0)), Some(&blocked));
        assert!(n.len() == 1 && !n[0].repair);
        assert!(can_change(Some(&local(0)), Some(&blocked)));
    }

    #[test]
    fn the_form_checks_the_folder_and_the_name() {
        let shares = shares();
        let mut f = Form::default();
        assert!(f.read_only, "read-only unless chosen otherwise");
        assert_eq!(form_view(&t(), &f, &shares), FormView::default());
        f.set_path("D:\\Fotos\\2024");
        assert_eq!(f.name, "2024");
        // Not answered yet: nothing to say, nothing to send.
        let v = form_view(&t(), &f, &shares);
        assert!(!v.ready && v.folder_error.is_none());
        f.checked = Some((f.path.clone(), Ok(PathBuf::from("D:\\Fotos\\2024"))));
        let v = form_view(&t(), &f, &shares);
        assert!(v.ready);
        assert!(v.folder_warning.unwrap().contains("Fotos"));
        // An answer about another text does not count.
        f.set_path("D:\\Fotos");
        assert!(!form_view(&t(), &f, &shares).ready);
        f.checked = Some((f.path.clone(), Ok(PathBuf::from("d:\\fotos"))));
        let v = form_view(&t(), &f, &shares);
        assert_eq!(v.folder_error, Some(t().t("files.refused.duplicate")));
        assert!(v.name_error.is_some(), "the name is taken too");
        f.set_path("C:\\Windows");
        f.checked = Some((f.path.clone(), Err(Refusal::Windows)));
        let v = form_view(&t(), &f, &shares);
        assert_eq!(v.folder_error, Some(t().t("files.refused.windows")));
        assert!(!v.ready);
        // A typed name survives another folder; an emptied one does not.
        f.set_name("Mío");
        f.set_path("D:\\Otra");
        assert_eq!(f.name, "Mío");
        f.set_name("");
        f.set_path("D:\\Otra más");
        assert_eq!(f.name, "Otra más");
        assert_eq!(
            f.change(),
            Change::Add {
                path: "D:\\Otra más".into(),
                name: "Otra más".into(),
                read_only: true
            }
        );
        assert_eq!(suggested_name("D:\\"), "");
        assert_eq!(suggested_name("D:\\Fotos\\"), "Fotos");
    }

    #[test]
    fn changing_a_share() {
        let list = rows(Some(&local(0)), Some(&status()));
        let shares = shares();
        let mut e = Edit::new(&list[0]);
        assert_eq!(e.check(&t(), &list[0], &shares), (None, false));
        e.read_only = false;
        assert!(e.opens(&list[0]));
        assert_eq!(e.check(&t(), &list[0], &shares), (None, true));
        e.name = "proyectos".into();
        assert!(e.check(&t(), &list[0], &shares).0.is_some());
        let mut close = Edit::new(&list[1]);
        close.read_only = true;
        assert!(!close.opens(&list[1]), "taking write access away is safe");

        let inner = Row {
            id: "x".into(),
            name: "Privadas".into(),
            path: Some("D:\\Fotos\\Privadas".into()),
            read_only: true,
            state: RowState::Served,
        };
        let all = [list[0].clone(), list[1].clone(), inner];
        assert_eq!(shares_inside(&all[0], &all), ["Privadas"]);
        assert!(shares_inside(&all[2], &all).is_empty());
    }

    #[test]
    fn every_ending_has_its_sentence() {
        let t = t();
        let add = Change::Add {
            path: "D:\\x".into(),
            name: "Fotos".into(),
            read_only: true,
        };
        assert_eq!(
            said(&t, &add, &Ended::Declined),
            Said::Note(t.t("files.done.declined")),
            "a declined prompt is not an error"
        );
        let done = Ended::Finished(Outcome::Done);
        for c in [
            add.clone(),
            Change::Set {
                id: "a".into(),
                name: "A".into(),
                read_only: true,
            },
            Change::Remove { id: "a".into() },
            Change::Repair,
        ] {
            assert!(matches!(said(&t, &c, &done), Said::Note(_)));
        }
        let mut outcomes = vec![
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
            let Said::Error(text) = said(&t, &add, &Ended::Finished(o)) else {
                panic!("{o:?}");
            };
            assert!(!text.contains("files.") && !text.contains('{'), "{text}");
        }
    }

    #[test]
    fn only_owner_devices_are_named() {
        assert_eq!(viewers(&t(), None), t().t("files.form.viewers.none"));
        let peer = |name: &str, role: &str| {
            format!(
                r#"{{"device_id": 2, "name": "{name}", "virtual_ip": "100.64.0.2", "role": {role}}}"#
            )
        };
        let json = format!(
            r#"{{"peers": [{}, {}, {}]}}"#,
            peer("Laptop", r#"{"kind": "owner"}"#),
            peer("PC de otra persona", "null"),
            peer("ArcadiaPC", r#"{"kind": "owner"}"#),
        );
        let status = StatusFile::parse(&json).unwrap();
        let text = viewers(&t(), Some(&status));
        assert!(text.contains("ArcadiaPC y Laptop"), "{text}");
        assert!(!text.contains("otra persona"));
    }
}
