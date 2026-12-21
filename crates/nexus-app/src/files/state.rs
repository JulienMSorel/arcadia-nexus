//! The file service's block in `status.json`. That file is readable by
//! every local user, so it holds **no local folder paths**: a path can
//! tell another account of this PC about private folders (names of
//! people, projects). The window reads the paths from `shares.toml`, which
//! only the accounts that can read `device.toml` may open; any other
//! account sees the share names, as the owner's other devices do.

use nexus_core::files::Share;
use serde::{Deserialize, Serialize};

use super::list::ListProblem;
use super::policy::Refusal;

/// What the file service is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Running {
    /// Listening on the virtual IP.
    Yes,
    /// This device is a guest: it never shares folders.
    Guest,
    /// Waiting for the network adapter, or to learn this device's role.
    Waiting,
    /// The port could not be opened; tried again every few seconds.
    BindFailed,
    /// The agent data folder could not be locked down, so nothing is
    /// served.
    Unprotected,
    /// Not said (an older or newer agent).
    #[default]
    #[serde(other)]
    Unknown,
}

/// One entry of the list, without its folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareState {
    pub id: String,
    pub name: String,
    #[serde(default = "yes")]
    pub read_only: bool,
    /// `None`: being served. Otherwise why not.
    #[serde(default)]
    pub refused: Option<Refusal>,
}

fn yes() -> bool {
    true
}

impl ShareState {
    pub fn new(share: &Share, refused: Option<Refusal>) -> ShareState {
        ShareState {
            id: share.id.clone(),
            name: share.name.clone(),
            read_only: share.read_only,
            refused,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesState {
    pub running: Running,
    /// Technical detail of a failure (never a path of the user's).
    pub detail: String,
    /// `shares.toml` could not be used: nothing is shared.
    pub problem: Option<ListProblem>,
    /// Entries of `shares.toml` that were left out.
    pub dropped: u32,
    /// Whether Windows Firewall has this app's rule; `None`: not known.
    pub firewall: Option<bool>,
    pub shares: Vec<ShareState>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_and_newer_files_load() {
        let empty: FilesState = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, FilesState::default());
        assert_eq!(empty.running, Running::Unknown);
        let newer: FilesState = serde_json::from_str(
            r#"{"running": "paused", "problem": "eaten", "extra": 1,
                "shares": [{"id": "a", "name": "A", "refused": "cursed"}]}"#,
        )
        .unwrap();
        assert_eq!(newer.running, Running::Unknown);
        assert_eq!(newer.problem, Some(ListProblem::Other));
        assert_eq!(newer.shares[0].refused, Some(Refusal::Other));
        assert!(newer.shares[0].read_only);
    }

    #[test]
    fn local_folders_never_reach_the_status() {
        let share = Share::new("fotos", "Fotos", "D:\\Privado\\Fotos");
        let state = FilesState {
            running: Running::Yes,
            shares: vec![ShareState::new(&share, Some(Refusal::Missing))],
            ..FilesState::default()
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(!json.contains("Privado"), "{json}");
        assert_eq!(serde_json::from_str::<FilesState>(&json).unwrap(), state);
    }
}
