//! The file service inside the agent: keeps the server of `nexus-files`
//! running on this device's virtual IP while everything it needs holds,
//! and serves exactly what `shares.toml` says, checked again here.
//!
//! One thread calls [`Runner::tick`] twice a second:
//!
//! - Only an owner device serves; a guest never opens the port.
//! - The data folder is locked before the list is read ([`super::acl`]).
//!   If that fails, nothing is served.
//! - A change in `shares.toml` counts at once: the server asks for its
//!   list again on every request and on every block of a transfer.
//! - Every couple of seconds each folder is checked against the policy
//!   again, so one that disappears, or turns into a link, stops.
//! - A failed bind (the address may take a moment after the adapter is up)
//!   is tried again; nothing here ever stops the agent.
//!
//! A share's folder could still be swapped for a link between two checks.
//! The server therefore also gets every folder that must never be shared
//! as "protected" ([`KnownFolders::never_served`]) and refuses those on
//! each request by their real path.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_core::device::Role;
use nexus_core::files::{allowed_callers, Caller, Share};
use nexus_core::proto::{DeviceRecord, Peer, Reach};
use nexus_files::server::{self, AllowedCallers, FileServer, ServerOptions, SharedShares};
use nexus_files::{Limits, ServerEvent};
use nexus_net::KnownPeer;

use super::acl::{Guard, ReadError, Untrusted};
use super::list::{self, ListProblem, Loaded};
use super::policy::{overlap, KnownFolders, Refusal};
use super::state::{FilesState, Running, ShareState};
use super::system;
use crate::i18n::Texts;

/// How often the thread looks.
const POLL: Duration = Duration::from_millis(500);
/// The folders are checked again after this long without a change.
const RECHECK: Duration = Duration::from_secs(2);
/// The data folder's lock is checked again after this long.
const RELOCK: Duration = Duration::from_secs(30);
/// Wait between two tries to lock the folder or open the port.
const RETRY: Duration = Duration::from_secs(3);

/// Is this device an owner? A guest reaches others on some ports only, so
/// one such peer settles it even if an older answer said otherwise; before
/// the coordinator has said the role, a cached peer this device may reach
/// in full can only belong to an owner. `None`: not known yet.
pub fn is_owner(said: Option<&Role>, peers: &[KnownPeer]) -> Option<bool> {
    if peers
        .iter()
        .any(|p| matches!(p.reach, Some(Reach::Ports { .. })))
    {
        return Some(false);
    }
    if let Some(role) = said {
        return Some(*role == Role::Owner);
    }
    peers
        .iter()
        .any(|p| p.reach == Some(Reach::All))
        .then_some(true)
}

/// Who may call, from the peers the agent knows: owner devices only. A
/// peer without a stored role (an older `peers.json`) is nobody. `me`'s
/// role comes from [`is_owner`].
pub fn callers(
    me: &DeviceRecord,
    owner: Option<bool>,
    peers: &[KnownPeer],
) -> BTreeMap<Ipv4Addr, Caller> {
    if owner != Some(true) {
        return BTreeMap::new();
    }
    let me = DeviceRecord {
        role: Role::Owner,
        ..me.clone()
    };
    let peers: Vec<Peer> = peers
        .iter()
        .filter_map(|p| {
            Some(Peer {
                device: DeviceRecord {
                    device_id: p.device_id,
                    name: p.name.clone(),
                    public_key: p.public_key,
                    virtual_ip: p.virtual_ip,
                    role: p.role.clone()?,
                    endpoint: None,
                    endpoint_updated: None,
                },
                reach: Reach::All,
            })
        })
        .collect();
    allowed_callers(&me, &peers)
}

/// The list as served: each folder checked now. The first of two entries
/// for the same folder counts.
fn judge(
    shares: &[Share],
    check: &dyn Fn(&str) -> Result<PathBuf, Refusal>,
) -> (Vec<Share>, Vec<ShareState>) {
    let mut served: Vec<Share> = Vec::new();
    let mut states = Vec::new();
    for share in shares {
        let real = check(&share.path).and_then(|real| overlap(&real, &served, None).map(|_| real));
        states.push(ShareState::new(share, real.as_ref().err().copied()));
        if let Ok(real) = real {
            served.push(Share {
                path: real.to_string_lossy().into_owned(),
                ..share.clone()
            });
        }
    }
    (served, states)
}

/// What the runner works with; the tests use a temporary folder, loopback
/// and made-up known folders.
pub struct Options {
    pub data: PathBuf,
    pub guard: Guard,
    pub known: Box<dyn Fn() -> Option<KnownFolders> + Send>,
    /// The virtual IP and [`nexus_core::files::DEFAULT_PORT`].
    pub bind: SocketAddrV4,
    pub limits: Limits,
    /// Whether Windows Firewall has the rule, asked when the port opens.
    pub firewall: fn() -> Option<bool>,
}

impl Options {
    /// For this PC's agent.
    pub fn for_agent(data: PathBuf, virtual_ip: Ipv4Addr) -> Options {
        let folder = data.clone();
        Options {
            data,
            guard: Guard::system(),
            known: Box::new(move || system::known_folders(&folder)),
            bind: SocketAddrV4::new(virtual_ip, nexus_core::files::DEFAULT_PORT),
            limits: Limits::default(),
            firewall: super::firewall::present,
        }
    }
}

/// What the agent tells the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// The adapter has its virtual IP.
    AdapterUp,
    /// After a sync (or from the cache at the start).
    Peers {
        owner: Option<bool>,
        callers: BTreeMap<Ipv4Addr, Caller>,
    },
}

/// The service's state machine; see the module text.
pub struct Runner {
    options: Options,
    notify: server::Notify,
    callers: AllowedCallers,
    shares: SharedShares,
    server: Option<FileServer>,
    adapter_up: bool,
    owner: Option<bool>,
    known: Option<KnownFolders>,
    locked: bool,
    next_lock: Option<Instant>,
    next_bind: Option<Instant>,
    next_check: Option<Instant>,
    /// The text last read, and what it says.
    text: Option<Result<Option<String>, ListProblem>>,
    loaded: Loaded,
    state: FilesState,
}

impl Runner {
    pub fn new(options: Options, notify: server::Notify) -> Runner {
        Runner {
            options,
            notify,
            callers: AllowedCallers::default(),
            shares: SharedShares::default(),
            server: None,
            adapter_up: false,
            owner: None,
            known: None,
            locked: false,
            next_lock: None,
            next_bind: None,
            next_check: None,
            text: None,
            loaded: Loaded::default(),
            state: FilesState {
                running: Running::Waiting,
                ..FilesState::default()
            },
        }
    }

    pub fn state(&self) -> &FilesState {
        &self.state
    }

    #[cfg(test)]
    fn address(&self) -> Option<SocketAddrV4> {
        self.server.as_ref().map(|s| s.local_addr())
    }

    pub fn message(&mut self, message: Message) {
        match message {
            Message::AdapterUp => {
                self.adapter_up = true;
                self.next_bind = None;
            }
            Message::Peers { owner, callers } => {
                self.callers.set(callers);
                self.owner = owner;
            }
        }
    }

    /// Looks at everything once; true when the state changed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let before = self.state.clone();
        self.step(now);
        self.state != before
    }

    /// Nothing served, for this reason.
    fn stop(&mut self, running: Running, detail: String) {
        self.shares.set(Vec::new());
        self.server = None;
        self.next_bind = None;
        self.text = None;
        self.state = FilesState {
            running,
            detail,
            firewall: self.state.firewall,
            ..FilesState::default()
        };
    }

    fn step(&mut self, now: Instant) {
        match self.owner {
            Some(true) => {}
            Some(false) => return self.stop(Running::Guest, String::new()),
            None => return self.stop(Running::Waiting, String::new()),
        }
        if self.next_lock.is_none_or(|t| now >= t) {
            let locked = self.lock();
            self.locked = locked.is_ok();
            self.next_lock = Some(now + if self.locked { RELOCK } else { RETRY });
            if let Err(detail) = locked {
                return self.stop(Running::Unprotected, detail);
            }
        }
        if !self.locked {
            return;
        }
        self.read_list(now);
        self.serve(now);
    }

    /// Locks the data folder and learns this PC's folders.
    fn lock(&mut self) -> Result<(), String> {
        list::lock(&self.options.data, &self.options.guard).map_err(|e| match e {
            ReadError::Untrusted(Untrusted::Link) => "link".to_string(),
            ReadError::Untrusted(_) => "access list".to_string(),
            ReadError::Io(e) => e.to_string(),
        })?;
        self.known = (self.options.known)();
        match self.known {
            Some(_) => Ok(()),
            None => Err("known folders".into()),
        }
    }

    fn read_list(&mut self, now: Instant) {
        let text = list::read_text(&self.options.data, &self.options.guard);
        let changed = self.text.as_ref() != Some(&text);
        if !changed && self.next_check.is_some_and(|t| now < t) {
            return;
        }
        self.next_check = Some(now + RECHECK);
        if changed {
            let read = text
                .as_ref()
                .map_err(|p| *p)
                .and_then(|t| list::parse(t.as_deref()));
            self.state.problem = read.as_ref().err().copied();
            self.loaded = read.unwrap_or_default();
            self.state.dropped = self.loaded.dropped.len() as u32;
            self.text = Some(text);
            // CLAUDE.md rule 5, but never losing an entry. Tried once per
            // text; the new text is then read as any other change.
            if self.loaded.upgraded && self.loaded.dropped.is_empty() {
                let _ = list::write(&self.options.data, &self.loaded.config, &self.options.guard);
            }
        }
        let Some(known) = &self.known else {
            return;
        };
        let (served, states) = judge(&self.loaded.config.shares, &|path| {
            system::check_folder(path, known)
        });
        if self.shares.all() != served {
            self.shares.set(served);
        }
        self.state.shares = states;
    }

    fn serve(&mut self, now: Instant) {
        if self.server.is_some() {
            return;
        }
        if !self.adapter_up {
            self.state.running = Running::Waiting;
            return;
        }
        if self.next_bind.is_some_and(|t| now < t) {
            return;
        }
        let known = self.known.clone().unwrap_or_default();
        let mut protected = known.never_served();
        protected.push(self.options.data.clone());
        let started = server::start(
            ServerOptions {
                bind: self.options.bind,
                trash_dir: self.options.data.join(list::TRASH_DIR),
                protected,
                limits: self.options.limits.clone(),
            },
            self.callers.clone(),
            self.shares.clone(),
            self.notify.clone(),
        );
        match started {
            Ok(server) => {
                self.server = Some(server);
                self.state.running = Running::Yes;
                self.state.detail.clear();
                self.state.firewall = (self.options.firewall)();
            }
            Err(e) => {
                self.next_bind = Some(now + RETRY);
                self.state.running = Running::BindFailed;
                self.state.detail = e.to_string();
            }
        }
    }
}

/// What the service tells the agent.
pub enum Report {
    State(FilesState),
    Event(ServerEvent),
}

/// Starts the service's thread. It ends when the sender is dropped.
pub fn spawn(options: Options, report: Arc<dyn Fn(Report) + Send + Sync>) -> Sender<Message> {
    let (tx, rx) = channel();
    let events = report.clone();
    let mut runner = Runner::new(options, Arc::new(move |e| events(Report::Event(e))));
    let _ = std::thread::Builder::new()
        .name("nexus-files".into())
        .spawn(move || {
            report(Report::State(runner.state().clone()));
            loop {
                match rx.recv_timeout(POLL) {
                    Ok(message) => {
                        runner.message(message);
                        while let Ok(more) = rx.try_recv() {
                            runner.message(more);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                if runner.tick(Instant::now()) {
                    report(Report::State(runner.state().clone()));
                }
            }
        });
    tx
}

// ---------------------------------------------------------------- the log

/// What a change of state adds to the log: share names at most, never a
/// local folder.
pub fn state_lines(t: &Texts, old: &FilesState, new: &FilesState) -> Vec<String> {
    let mut lines = Vec::new();
    if old.running != new.running || old.detail != new.detail {
        match new.running {
            Running::BindFailed => {
                lines.push(t.tf("files.log.bind_failed", &[("detail", &new.detail)]));
            }
            Running::Unprotected => {
                lines.push(t.tf("files.log.unprotected", &[("detail", &new.detail)]));
            }
            Running::Guest => lines.push(t.t("files.log.guest")),
            // `Listening` says it.
            Running::Yes | Running::Waiting | Running::Unknown => {}
        }
    }
    if new.running == Running::Yes && new.firewall == Some(false) && old.running != Running::Yes {
        lines.push(t.t("files.log.no_rule"));
    }
    if let Some(p) = new.problem.filter(|_| old.problem != new.problem) {
        lines.push(t.tf("files.log.list", &[("detail", &t.t(p.key()))]));
    }
    if new.dropped > 0 && old.dropped != new.dropped {
        let count = new.dropped.to_string();
        lines.push(t.tf("files.log.dropped", &[("count", &count)]));
    }
    if old.shares != new.shares {
        let served = new.shares.iter().filter(|s| s.refused.is_none()).count();
        lines.push(t.tf("files.log.sharing", &[("count", &served.to_string())]));
        for s in new.shares.iter().filter(|s| !old.shares.contains(s)) {
            if let Some(why) = s.refused {
                let why = t.t(why.key());
                lines.push(t.tf("files.log.refused", &[("name", &s.name), ("detail", &why)]));
            }
        }
    }
    lines
}

/// The log line of a server event; `None` for those only useful while
/// debugging (each request, dropped connections).
pub fn event_line(t: &Texts, event: &ServerEvent) -> Option<String> {
    Some(match event {
        ServerEvent::Listening(addr) => {
            t.tf("files.log.listening", &[("address", &addr.to_string())])
        }
        ServerEvent::Refused { caller, .. } => {
            t.tf("files.log.caller", &[("ip", &caller.to_string())])
        }
        ServerEvent::TooManyConnections { caller } => {
            t.tf("files.log.busy", &[("ip", &caller.to_string())])
        }
        ServerEvent::Failed { caller, op, code } => t.tf(
            "files.log.failed",
            &[
                ("ip", &caller.to_string()),
                ("op", op),
                ("code", &code.to_string()),
            ],
        ),
        ServerEvent::Purged { count } => t.tf("files.log.purged", &[("count", &count.to_string())]),
        ServerEvent::Request { .. } | ServerEvent::ConnectionError { .. } => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::device::DeviceId;
    use nexus_core::identity::PrivateKey;
    use std::collections::BTreeSet;

    fn peer(n: u8, role: Option<Role>, reach: Option<Reach>) -> KnownPeer {
        KnownPeer {
            device_id: DeviceId(u64::from(n)),
            name: format!("Device {n}"),
            public_key: PrivateKey::from_bytes([n; 32]).public_key(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, n),
            endpoint: None,
            path: None,
            role,
            reach,
        }
    }

    fn guest() -> Role {
        Role::Guest {
            access: BTreeMap::new(),
        }
    }

    fn me() -> DeviceRecord {
        DeviceRecord {
            device_id: DeviceId(1),
            name: "PC".into(),
            public_key: PrivateKey::from_bytes([1; 32]).public_key(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, 1),
            role: guest(),
            endpoint: None,
            endpoint_updated: None,
        }
    }

    #[test]
    fn only_an_owner_device_serves() {
        let ports = || {
            Some(Reach::Ports {
                ports: BTreeSet::from([25565]),
            })
        };
        assert_eq!(is_owner(None, &[]), None);
        assert_eq!(is_owner(Some(&Role::Owner), &[]), Some(true));
        assert_eq!(is_owner(Some(&guest()), &[]), Some(false));
        // From the cache, before any answer.
        let owner = peer(2, Some(Role::Owner), Some(Reach::All));
        assert_eq!(is_owner(None, std::slice::from_ref(&owner)), Some(true));
        assert_eq!(is_owner(None, &[peer(2, Some(Role::Owner), None)]), None);
        // A guest, whatever an older answer said.
        let limited = peer(2, Some(Role::Owner), ports());
        assert_eq!(is_owner(None, std::slice::from_ref(&limited)), Some(false));
        assert_eq!(is_owner(Some(&Role::Owner), &[limited]), Some(false));
    }

    #[test]
    fn only_owner_devices_may_call() {
        let peers = [
            peer(2, Some(Role::Owner), Some(Reach::All)),
            peer(3, Some(guest()), Some(Reach::All)),
            peer(4, None, Some(Reach::All)),
        ];
        let allowed = callers(&me(), Some(true), &peers);
        assert_eq!(
            allowed.keys().copied().collect::<Vec<_>>(),
            [Ipv4Addr::new(100, 64, 0, 2)]
        );
        assert!(callers(&me(), Some(false), &peers).is_empty());
        assert!(callers(&me(), None, &peers).is_empty());
    }

    #[test]
    fn each_entry_is_judged() {
        let shares = [
            Share::new("a", "A", "D:\\a"),
            Share::new("w", "W", "C:\\Windows"),
            Share::new("b", "B", "D:\\A"),
            Share::new("n", "N", "D:\\a\\n"),
        ];
        let (served, states) = judge(&shares, &|p| {
            if p == "C:\\Windows" {
                Err(Refusal::Windows)
            } else {
                Ok(PathBuf::from(p))
            }
        });
        let ids: Vec<&str> = served.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "n"]);
        let refused: Vec<Option<Refusal>> = states.iter().map(|s| s.refused).collect();
        assert_eq!(
            refused,
            [None, Some(Refusal::Windows), Some(Refusal::Duplicate), None]
        );
    }

    #[test]
    fn the_log_says_what_changed_without_folders() {
        let t = Texts::new(crate::i18n::Lang::En);
        let old = FilesState::default();
        let share = Share::new("f", "Fotos", "D:\\Privado");
        let new = FilesState {
            running: Running::Yes,
            firewall: Some(false),
            problem: None,
            dropped: 2,
            shares: vec![
                ShareState::new(&Share::new("a", "A", "D:\\a"), None),
                ShareState::new(&share, Some(Refusal::Missing)),
            ],
            ..FilesState::default()
        };
        let lines = state_lines(&t, &old, &new);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("Fotos")));
        assert!(!lines.concat().contains("Privado"));
        assert!(state_lines(&t, &new, &new).is_empty());
        let caller = Ipv4Addr::new(100, 64, 0, 9);
        assert!(event_line(&t, &ServerEvent::TooManyConnections { caller })
            .unwrap()
            .contains("100.64.0.9"));
        assert!(event_line(
            &t,
            &ServerEvent::Request {
                caller,
                op: "list",
                share: None,
                path: None
            }
        )
        .is_none());
    }

    #[cfg(windows)]
    mod running {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::path::Path;

        use super::*;
        use crate::files::acl::disk::tests::test_guard;
        use crate::files::policy;
        use nexus_core::files::{encode_frame, SharesConfig, MAGIC, MAX_REQUEST_FRAME};

        /// A runner on loopback with a temporary data folder.
        fn runner(root: &Path) -> Runner {
            let data = root.join("Agent");
            let app = data.clone();
            let options = Options {
                data,
                guard: test_guard().0,
                known: Box::new(move || {
                    Some(KnownFolders {
                        windows: "C:\\Windows".into(),
                        program_data: "C:\\ProgramData".into(),
                        users: "Q:\\Users".into(),
                        app: vec![app.clone()],
                        ..KnownFolders::default()
                    })
                }),
                bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                limits: Limits::default(),
                firewall: || Some(true),
            };
            Runner::new(options, Arc::new(|_| {}))
        }

        fn root(dir: &tempfile::TempDir) -> PathBuf {
            policy::plain(&std::fs::canonicalize(dir.path()).unwrap())
        }

        fn owner() -> Message {
            Message::Peers {
                owner: Some(true),
                callers: BTreeMap::new(),
            }
        }

        fn share(id: &str, path: &Path) -> Share {
            Share::new(id, id, path.display().to_string())
        }

        fn save(r: &Runner, shares: Vec<Share>) {
            let config = SharesConfig {
                shares,
                ..SharesConfig::default()
            };
            list::write(&r.options.data, &config, &r.options.guard).unwrap();
        }

        #[test]
        fn a_guest_or_an_unknown_role_never_opens_the_port() {
            let dir = tempfile::tempdir().unwrap();
            let mut r = runner(&root(&dir));
            let now = Instant::now();
            r.message(Message::AdapterUp);
            r.tick(now);
            assert_eq!(r.state().running, Running::Waiting);
            assert!(r.address().is_none());
            r.message(Message::Peers {
                owner: Some(false),
                callers: BTreeMap::new(),
            });
            r.tick(now);
            assert_eq!(r.state().running, Running::Guest);
            assert!(r.address().is_none());
            assert!(!r.options.data.exists(), "and nothing is touched");
        }

        #[test]
        fn it_starts_after_the_adapter_and_stops_with_the_role() {
            let dir = tempfile::tempdir().unwrap();
            let mut r = runner(&root(&dir));
            let now = Instant::now();
            r.message(owner());
            r.tick(now);
            assert_eq!(r.state().running, Running::Waiting);
            r.message(Message::AdapterUp);
            assert!(r.tick(now));
            assert_eq!(r.state().running, Running::Yes);
            assert_eq!(r.state().firewall, Some(true));
            let address = r.address().unwrap();
            assert!(!r.tick(now), "nothing new");
            r.message(Message::Peers {
                owner: Some(false),
                callers: BTreeMap::new(),
            });
            r.tick(now);
            assert!(TcpStream::connect(address).is_err());
        }

        #[test]
        fn a_port_in_use_is_tried_again() {
            let dir = tempfile::tempdir().unwrap();
            let mut r = runner(&root(&dir));
            let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            r.options.bind =
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, taken.local_addr().unwrap().port());
            let now = Instant::now();
            r.message(owner());
            r.message(Message::AdapterUp);
            r.tick(now);
            assert_eq!(r.state().running, Running::BindFailed);
            assert!(!r.state().detail.is_empty());
            drop(taken);
            r.tick(now);
            assert_eq!(r.state().running, Running::BindFailed, "not yet");
            r.tick(now + RETRY);
            assert_eq!(r.state().running, Running::Yes);
            assert!(r.state().detail.is_empty());
        }

        #[test]
        fn changes_in_the_list_count_at_once() {
            let dir = tempfile::tempdir().unwrap();
            let root = root(&dir);
            let (a, b) = (root.join("a"), root.join("b"));
            std::fs::create_dir(&a).unwrap();
            std::fs::create_dir(&b).unwrap();
            let mut r = runner(&root);
            let now = Instant::now();
            r.message(owner());
            r.tick(now);
            save(&r, vec![share("a", &a), share("b", &b)]);
            assert!(r.tick(now));
            assert_eq!(r.shares.all().len(), 2);
            save(&r, vec![share("b", &b)]);
            assert!(r.tick(now));
            assert!(r.shares.get("a").is_none(), "gone at the next look");
            // A folder that disappears, and comes back.
            std::fs::remove_dir(&b).unwrap();
            r.tick(now + RECHECK);
            assert!(r.shares.all().is_empty());
            assert_eq!(r.state().shares[0].refused, Some(Refusal::Missing));
            std::fs::create_dir(&b).unwrap();
            r.tick(now + RECHECK * 2);
            assert_eq!(r.shares.all().len(), 1);
            // One that turns into a link.
            std::fs::remove_dir(&b).unwrap();
            system::tests::junction(&b, &a);
            r.tick(now + RECHECK * 3);
            assert!(r.shares.all().is_empty());
            assert_eq!(r.state().shares[0].refused, Some(Refusal::Link));
        }

        #[test]
        fn a_list_a_normal_user_could_write_shares_nothing() {
            let dir = tempfile::tempdir().unwrap();
            let root = root(&dir);
            let a = root.join("a");
            std::fs::create_dir(&a).unwrap();
            let mut r = runner(&root);
            let now = Instant::now();
            r.message(owner());
            r.tick(now);
            save(&r, vec![share("a", &a)]);
            r.tick(now);
            assert_eq!(r.shares.all().len(), 1);
            // Somebody opens the file to everybody.
            let me = crate::files::system::own_sid().unwrap();
            crate::files::acl::disk::tests::set_list(
                &nexus_files::shares_file::path_in(&r.options.data),
                &format!("D:P(A;;FA;;;{me})(A;;FA;;;BU)"),
            );
            r.tick(now);
            assert!(r.shares.all().is_empty());
            assert_eq!(r.state().problem, Some(ListProblem::Writable));
        }

        #[test]
        fn old_files_are_upgraded_and_keep_their_protection() {
            let dir = tempfile::tempdir().unwrap();
            let root = root(&dir);
            let mut r = runner(&root);
            let now = Instant::now();
            r.message(owner());
            r.tick(now);
            let path = nexus_files::shares_file::path_in(&r.options.data);
            let write = |text: &str| {
                crate::files::acl::disk::write_locked(&path, text, &test_guard().0.file_sddl(&[]))
                    .unwrap();
            };
            write("[[shares]]\nid = \"a\"\npath = \"C:/Windows\"\n");
            r.tick(now);
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains("defaults_version = 1"), "{text}");
            r.tick(now);
            assert_eq!(r.state().problem, None);
            assert_eq!(r.state().shares[0].refused, Some(Refusal::Windows));
            // With an entry left out the file stays as it is.
            let odd = "[[shares]]\nid = \"Bad Id\"\npath = \"D:/x\"\n";
            write(odd);
            r.tick(now);
            assert_eq!(r.state().dropped, 1);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), odd);
        }

        #[test]
        fn an_allowed_device_sees_the_list_over_tcp() {
            let dir = tempfile::tempdir().unwrap();
            let root = root(&dir);
            let a = root.join("a");
            std::fs::create_dir(&a).unwrap();
            let mut r = runner(&root);
            // Loopback 127.0.0.2 plays this device: the server refuses its
            // own address, and the client calls from 127.0.0.1.
            r.options.bind = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 0);
            let now = Instant::now();
            r.message(Message::AdapterUp);
            r.message(Message::Peers {
                owner: Some(true),
                callers: BTreeMap::from([(
                    Ipv4Addr::LOCALHOST,
                    Caller {
                        device_id: DeviceId(2),
                        name: "Laptop".into(),
                    },
                )]),
            });
            r.tick(now);
            save(&r, vec![share("a", &a)]);
            r.tick(now);
            let ask = |r: &Runner| -> std::io::Result<String> {
                let socket = std::net::TcpStream::connect(r.address().unwrap())?;
                let mut s = socket;
                s.set_read_timeout(Some(Duration::from_secs(10)))?;
                s.write_all(&MAGIC)?;
                let mut magic = [0u8; 4];
                s.read_exact(&mut magic)?;
                s.write_all(&encode_frame(br#"{"op":"shares"}"#, MAX_REQUEST_FRAME).unwrap())?;
                let mut len = [0u8; 4];
                s.read_exact(&mut len)?;
                let mut body = vec![0; u32::from_be_bytes(len) as usize];
                s.read_exact(&mut body)?;
                Ok(String::from_utf8(body).unwrap())
            };
            let answer = ask(&r).unwrap();
            assert!(answer.contains(r#""id":"a""#), "{answer}");
            assert!(!answer.contains("path"), "no local folder: {answer}");
            // Not an owner device any more.
            r.message(Message::Peers {
                owner: Some(true),
                callers: BTreeMap::new(),
            });
            assert!(ask(&r).is_err());
        }
    }
}
