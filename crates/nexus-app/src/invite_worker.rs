//! The Invites screen's link to the coordinator (P2-04): one background
//! thread that takes jobs over a channel and answers over another, so the
//! window never waits for the network.
//!
//! The window runs as the user who joined this device, and `device.toml`
//! is readable by that user (and Administrators and SYSTEM, see
//! `store::icacls_args`), so the thread loads the device secret and the
//! coordinator settings itself before every job and calls the API
//! directly. Nothing is cached between jobs, nothing is written, and the
//! secret and invite codes are never logged. Another Windows user, or a
//! device that has not joined, gets an [`Unavailable`] answer instead.

use std::fmt;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};

use nexus_core::config;
use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::proto::{self, ErrorCode};
use nexus_net::{CoordClient, CoordError, Secret};

use crate::invites_view::{self as model, GuestPort, Problem, Snapshot, Unavailable, Without};
use crate::store::{device_from_toml, DataDir};

/// What the screen asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// The peers (this device's role, owner devices, guests) and, on an
    /// owner device, the invites.
    Refresh,
    Create(Role),
    Revoke(u64),
    Remove(DeviceId),
    /// Takes one port away from a guest, or gives it one; its other ports
    /// stay as the coordinator has them at that moment.
    RemovePort(GuestPort),
    AddPort(GuestPort),
}

/// Which kind of job an error belongs to (where the screen shows it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Refresh,
    Create,
    Revoke,
    Remove,
    Ports,
}

impl Job {
    pub fn kind(&self) -> JobKind {
        match self {
            Job::Refresh => JobKind::Refresh,
            Job::Create(_) => JobKind::Create,
            Job::Revoke(_) => JobKind::Revoke,
            Job::Remove(_) => JobKind::Remove,
            Job::RemovePort(_) | Job::AddPort(_) => JobKind::Ports,
        }
    }
}

/// A new invite: the code is shown once, in the screen's card only.
#[derive(Clone, PartialEq, Eq)]
pub struct Created {
    pub id: u64,
    pub code: String,
    pub expires_at: i64,
    pub for_owner: bool,
}

impl fmt::Debug for Created {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Created")
            .field("id", &self.id)
            .field("code", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("for_owner", &self.for_owner)
            .finish()
    }
}

/// What the thread answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The thread cannot talk to the coordinator for this device.
    Unavailable(Unavailable),
    Loaded(Snapshot),
    Created(Created),
    Revoked(u64),
    Removed(DeviceId),
    /// The port was taken away or given.
    PortsChanged(GuestPort),
    /// A job failed; `address` is the coordinator's `host:port`.
    Failed {
        kind: JobKind,
        problem: Problem,
        address: String,
    },
    /// A job is done (after its answers), so the screen can clear its
    /// "working" marks.
    Done(JobKind),
}

/// The coordinator to call and this device's secret.
pub struct Access {
    pub client: CoordClient,
    pub secret: Secret,
}

/// How an unreadable file shows on the screen.
pub fn unavailable_for(kind: ErrorKind, path: &Path) -> Unavailable {
    match kind {
        ErrorKind::NotFound => Unavailable::NotJoined,
        ErrorKind::PermissionDenied => Unavailable::NoAccess {
            path: path.display().to_string(),
        },
        _ => Unavailable::Damaged {
            path: path.display().to_string(),
        },
    }
}

/// Reads `device.toml` and `config.toml` (never writes them: the window
/// may not, and an upgrade is the agent's job).
pub fn load_access(data: &DataDir) -> Result<Access, Unavailable> {
    let device_path = data.device_path();
    let device_text = std::fs::read_to_string(&device_path)
        .map_err(|e| unavailable_for(e.kind(), &device_path))?;
    let damaged = |path: &Path| Unavailable::Damaged {
        path: path.display().to_string(),
    };
    let identity = device_from_toml(&device_text).map_err(|_| damaged(&device_path))?;

    let config_path = data.config_path();
    let config_text = std::fs::read_to_string(&config_path)
        .map_err(|e| unavailable_for(e.kind(), &config_path))?;
    let config = config::parse(&config_text)
        .map_err(|_| damaged(&config_path))?
        .config;
    if config.coordinator.trim().is_empty() {
        return Err(Unavailable::NotJoined);
    }
    let client = CoordClient::new(&config.coordinator, &config.coordinator_fingerprint)
        .map_err(|_| damaged(&config_path))?;
    Ok(Access {
        client,
        secret: identity.secret,
    })
}

/// The peers, and the invites when this device is an owner.
fn refresh(access: &Access) -> Result<Snapshot, CoordError> {
    let peers = access.client.peers(&access.secret)?;
    let invites = if peers.me.role.is_owner() {
        access.client.invites(&access.secret)?.invites
    } else {
        Vec::new()
    };
    Ok(Snapshot { peers, invites })
}

/// The two calls a change of a guest's ports needs (fake ones in the
/// tests).
trait GuestCalls {
    fn peers(&self) -> Result<proto::PeersResponse, CoordError>;
    fn set_access(&self, guest: DeviceId, access: &GuestAccess) -> Result<(), CoordError>;
}

impl GuestCalls for Access {
    fn peers(&self) -> Result<proto::PeersResponse, CoordError> {
        self.client.peers(&self.secret)
    }

    fn set_access(&self, guest: DeviceId, access: &GuestAccess) -> Result<(), CoordError> {
        self.client.set_guest_access(&self.secret, guest, access)
    }
}

/// Takes the port `at` away from its guest, or gives it (`add`). The call
/// replaces a guest's whole access, so the new one is made from what the
/// coordinator says right now, not from the list on screen. `Ok(None)`:
/// nothing to change (the guest or the port is gone, or it is there
/// already) and nothing was sent; the refresh after every job shows it.
/// The guest's last port is never taken: its device must be removed
/// instead, and only after the person confirmed that.
fn change_port(
    calls: &dyn GuestCalls,
    at: GuestPort,
    add: bool,
) -> Result<Option<Outcome>, Problem> {
    let peers = calls.peers().map_err(|e| Problem::of(&e))?;
    // Only an owner sees every device; a guest's own list proves nothing.
    if !peers.me.role.is_owner() {
        return Err(Problem::Forbidden);
    }
    let Some(peer) = peers.peers.iter().find(|p| p.device.device_id == at.guest) else {
        return Ok(None);
    };
    let Role::Guest { access } = &peer.device.role else {
        return Err(Problem::NotAGuest);
    };
    let wanted = if add {
        model::with_port(access, at.device, at.port)
    } else {
        match model::without_port(access, at.device, at.port) {
            Without::NotThere => None,
            Without::Last => return Err(Problem::LastPort),
            Without::Keeps(left) => Some(left),
        }
    };
    let Some(wanted) = wanted else {
        return Ok(None);
    };
    match calls.set_access(at.guest, &wanted) {
        Ok(()) => Ok(Some(Outcome::PortsChanged(at))),
        // The guest left in between, or the coordinator is too old to know
        // this call (it answers `not_found` to any path it does not know).
        Err(CoordError::Refused {
            code: ErrorCode::NotFound,
            ..
        }) => {
            let peers = calls.peers().map_err(|e| Problem::of(&e))?;
            match model::guest_access(&peers, at.guest) {
                Some(_) => Err(Problem::OldCoordinator),
                None => Ok(None),
            }
        }
        Err(e) => Err(Problem::of(&e)),
    }
}

/// Runs one job; every answer goes to `send`.
fn run_job(data: &DataDir, job: Job, send: &dyn Fn(Outcome)) {
    let kind = job.kind();
    let access = match load_access(data) {
        Ok(a) => a,
        Err(u) => {
            send(Outcome::Unavailable(u));
            send(Outcome::Done(kind));
            return;
        }
    };
    let address = access.client.address();
    let fail = |kind: JobKind, problem: Problem| Outcome::Failed {
        kind,
        problem,
        address: address.clone(),
    };
    let result: Result<Option<Outcome>, Problem> = match job {
        Job::Refresh => Ok(None),
        Job::Create(role) => access
            .client
            .create_invite(&access.secret, &role)
            .map(|r: proto::CreateInviteResponse| {
                Some(Outcome::Created(Created {
                    id: r.id,
                    code: r.code,
                    expires_at: r.expires_at,
                    for_owner: role.is_owner(),
                }))
            })
            .map_err(|e| Problem::of(&e)),
        Job::Revoke(id) => access
            .client
            .revoke_invite(&access.secret, id)
            .map(|_| Some(Outcome::Revoked(id)))
            .map_err(|e| Problem::of(&e)),
        Job::Remove(id) => access
            .client
            .remove_device(&access.secret, id)
            .map(|_| Some(Outcome::Removed(id)))
            .map_err(|e| Problem::of(&e)),
        Job::RemovePort(at) => change_port(&access, at, false),
        Job::AddPort(at) => change_port(&access, at, true),
    };
    match result {
        Ok(Some(outcome)) => send(outcome),
        Ok(None) => {}
        Err(problem) => send(fail(kind, problem)),
    }
    // Every job ends with fresh lists (after a failure too: the invite may
    // have been used or the device removed meanwhile).
    match refresh(&access) {
        Ok(snapshot) => send(Outcome::Loaded(snapshot)),
        // A failed action already said what went wrong.
        Err(e) => send(fail(JobKind::Refresh, Problem::of(&e))),
    }
    send(Outcome::Done(kind));
}

/// The thread and its two channels.
pub struct Worker {
    jobs: Sender<Job>,
    answers: Receiver<Outcome>,
}

impl Worker {
    /// Starts the thread; `wake` is called after every answer (to repaint
    /// the window).
    pub fn start(data: DataDir, wake: Box<dyn Fn() + Send>) -> Worker {
        let (jobs, job_rx) = channel::<Job>();
        let (answer_tx, answers) = channel();
        std::thread::spawn(move || {
            for job in job_rx {
                let send = |o: Outcome| {
                    let _ = answer_tx.send(o);
                    wake();
                };
                run_job(&data, job, &send);
            }
        });
        Worker { jobs, answers }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// Answers that arrived since the last call.
    pub fn poll(&self) -> Vec<Outcome> {
        self.answers.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::config::Config;
    use nexus_core::identity::PrivateKey;
    use nexus_net::Identity;
    use std::net::Ipv4Addr;

    fn joined(dir: &Path) -> DataDir {
        let data = DataDir::new(dir.to_path_buf());
        let config = Config {
            coordinator: "127.0.0.1:8443".into(),
            coordinator_fingerprint: "ab".repeat(32),
            ..Config::default()
        };
        data.save_config(&config).unwrap();
        data.save_device(&Identity {
            device_id: DeviceId(1),
            virtual_ip: Ipv4Addr::new(100, 64, 0, 1),
            private_key: PrivateKey::from_bytes([3; 32]),
            secret: Secret::new("s".repeat(43)),
        })
        .unwrap();
        data
    }

    #[test]
    fn file_errors_map_to_what_the_screen_says() {
        let p = Path::new("C:\\data\\device.toml");
        assert_eq!(
            unavailable_for(ErrorKind::NotFound, p),
            Unavailable::NotJoined
        );
        assert_eq!(
            unavailable_for(ErrorKind::PermissionDenied, p),
            Unavailable::NoAccess {
                path: "C:\\data\\device.toml".into()
            }
        );
        assert_eq!(
            unavailable_for(ErrorKind::InvalidData, p),
            Unavailable::Damaged {
                path: "C:\\data\\device.toml".into()
            }
        );
    }

    #[test]
    fn access_comes_from_the_data_folder_without_writing_it() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir::new(dir.path().to_path_buf());
        assert_eq!(load_access(&data).err(), Some(Unavailable::NotJoined));

        let data = joined(dir.path());
        // An old config is read as is, not upgraded on disk.
        let old = format!(
            "defaults_version = 1\ncoordinator = \"127.0.0.1:8443\"\n\
             coordinator_fingerprint = \"{}\"\n",
            "AB".repeat(32)
        );
        std::fs::write(data.config_path(), &old).unwrap();
        let access = load_access(&data).unwrap();
        assert_eq!(access.client.address(), "127.0.0.1:8443");
        assert_eq!(access.secret.expose(), "s".repeat(43));
        assert_eq!(std::fs::read_to_string(data.config_path()).unwrap(), old);

        // No coordinator yet: not joined. A broken file: damaged, with its
        // path and nothing secret.
        std::fs::write(data.config_path(), "defaults_version = 2\n").unwrap();
        assert_eq!(load_access(&data).err(), Some(Unavailable::NotJoined));
        std::fs::write(data.device_path(), "device_id = \"x\"").unwrap();
        assert_eq!(
            load_access(&data).err(),
            Some(Unavailable::Damaged {
                path: data.device_path().display().to_string()
            })
        );
    }

    #[test]
    fn a_coordinator_that_does_not_answer_is_a_network_problem() {
        let dir = tempfile::tempdir().unwrap();
        let data = joined(dir.path());
        // A port nothing listens on.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let config = Config {
            coordinator: format!("127.0.0.1:{port}"),
            coordinator_fingerprint: "ab".repeat(32),
            ..Config::default()
        };
        data.save_config(&config).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let worker = Worker::start(
            data,
            Box::new(move || {
                let _ = tx.send(());
            }),
        );
        worker.send(Job::Revoke(3));
        let mut answers = Vec::new();
        while !matches!(answers.last(), Some(Outcome::Done(_))) {
            rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
            answers.extend(worker.poll());
        }
        let address = format!("127.0.0.1:{port}");
        assert_eq!(
            answers,
            vec![
                Outcome::Failed {
                    kind: JobKind::Revoke,
                    problem: Problem::Network,
                    address: address.clone(),
                },
                Outcome::Failed {
                    kind: JobKind::Refresh,
                    problem: Problem::Network,
                    address,
                },
                Outcome::Done(JobKind::Revoke),
            ]
        );
    }

    /// A coordinator with one guest: answers `peers` in turn (the last one
    /// again and again) and records what is set.
    struct Fake {
        peers: std::cell::RefCell<Vec<proto::PeersResponse>>,
        refuse: Option<(u16, ErrorCode)>,
        set: std::cell::RefCell<Vec<(DeviceId, GuestAccess)>>,
    }

    impl GuestCalls for Fake {
        fn peers(&self) -> Result<proto::PeersResponse, CoordError> {
            let mut list = self.peers.borrow_mut();
            match list.len() {
                0 => Err(CoordError::Io("timed out".into())),
                1 => Ok(list[0].clone()),
                _ => Ok(list.remove(0)),
            }
        }

        fn set_access(&self, guest: DeviceId, access: &GuestAccess) -> Result<(), CoordError> {
            self.set.borrow_mut().push((guest, access.clone()));
            match self.refuse {
                Some((status, code)) => Err(CoordError::Refused { status, code }),
                None => Ok(()),
            }
        }
    }

    const PC: DeviceId = DeviceId(1);
    const LAPTOP: DeviceId = DeviceId(2);
    const GUEST: DeviceId = DeviceId(9);

    fn peers(guest: Option<Role>) -> proto::PeersResponse {
        let record = |id: DeviceId, role: Role| proto::DeviceRecord {
            device_id: id,
            name: format!("device {}", id.0),
            public_key: PrivateKey::from_bytes([id.0 as u8; 32]).public_key(),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id.0 as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        };
        proto::PeersResponse {
            me: record(PC, Role::Owner),
            peers: std::iter::once((LAPTOP, Role::Owner))
                .chain(guest.map(|role| (GUEST, role)))
                .map(|(id, role)| proto::Peer {
                    device: record(id, role),
                    reach: proto::Reach::All,
                })
                .collect(),
        }
    }

    fn fake(answers: Vec<proto::PeersResponse>, refuse: Option<(u16, ErrorCode)>) -> Fake {
        Fake {
            peers: std::cell::RefCell::new(answers),
            refuse,
            set: std::cell::RefCell::default(),
        }
    }

    fn port(device: DeviceId, port: u16) -> GuestPort {
        GuestPort {
            guest: GUEST,
            device,
            port,
        }
    }

    #[test]
    fn one_port_changes_and_the_coordinators_other_ports_stay() {
        // The coordinator may know more than the list on screen: every port
        // but the one asked for must survive.
        let now = peers(Some(Role::guest([
            (PC, vec![25565, 8080]),
            (LAPTOP, vec![25575]),
        ])));
        let access = |pc: &[u16], laptop: &[u16]| -> GuestAccess {
            GuestAccess::from([
                (PC, pc.iter().copied().collect()),
                (LAPTOP, laptop.iter().copied().collect()),
            ])
        };
        let f = fake(vec![now.clone()], None);
        let at = port(PC, 25565);
        assert_eq!(
            change_port(&f, at, false),
            Ok(Some(Outcome::PortsChanged(at)))
        );
        assert_eq!(*f.set.borrow(), [(GUEST, access(&[8080], &[25575]))]);

        let f = fake(vec![now], None);
        let at = port(LAPTOP, 80);
        assert_eq!(
            change_port(&f, at, true),
            Ok(Some(Outcome::PortsChanged(at)))
        );
        assert_eq!(
            *f.set.borrow(),
            [(GUEST, access(&[25565, 8080], &[80, 25575]))]
        );
    }

    #[test]
    fn nothing_is_sent_when_there_is_nothing_to_change() {
        let one = Role::guest([(PC, [25565])]);
        let mut as_guest = peers(None);
        as_guest.me.role = one.clone();
        for (answer, at, add, expected) in [
            // The guest left the network; the port went; it is there.
            (peers(None), port(PC, 25565), false, Ok(None)),
            (peers(Some(one.clone())), port(PC, 8080), false, Ok(None)),
            (peers(Some(one.clone())), port(PC, 25565), true, Ok(None)),
            // Never an empty access: the last port needs another question.
            (
                peers(Some(one)),
                port(PC, 25565),
                false,
                Err(Problem::LastPort),
            ),
            (
                peers(Some(Role::Owner)),
                port(PC, 25565),
                false,
                Err(Problem::NotAGuest),
            ),
            // This device is a guest now.
            (as_guest, port(PC, 25565), false, Err(Problem::Forbidden)),
        ] {
            let f = fake(vec![answer], None);
            assert_eq!(change_port(&f, at, add), expected);
            assert!(f.set.borrow().is_empty());
        }
        let f = fake(vec![], None);
        assert_eq!(
            change_port(&f, port(PC, 25565), false),
            Err(Problem::Network)
        );
    }

    #[test]
    fn a_refused_port_change_says_why() {
        let two = peers(Some(Role::guest([(PC, [25565, 8080])])));
        for (status, code, problem) in [
            (409, ErrorCode::NotAGuest, Problem::NotAGuest),
            (400, ErrorCode::InvalidAccess, Problem::InvalidAccess),
            (403, ErrorCode::Forbidden, Problem::Forbidden),
            // The guest is still there, so it is the call that is unknown.
            (404, ErrorCode::NotFound, Problem::OldCoordinator),
        ] {
            let f = fake(vec![two.clone()], Some((status, code)));
            assert_eq!(change_port(&f, port(PC, 8080), false), Err(problem));
        }
        // The guest left between the two calls: only a refresh.
        let f = fake(vec![two, peers(None)], Some((404, ErrorCode::NotFound)));
        assert_eq!(change_port(&f, port(PC, 8080), false), Ok(None));
    }

    #[test]
    fn created_invites_never_show_their_code_in_debug() {
        let c = Created {
            id: 4,
            code: "nexus1:secret-part".into(),
            expires_at: 9,
            for_owner: false,
        };
        let text = format!("{:?}", Outcome::Created(c));
        assert!(!text.contains("secret-part"), "{text}");
        assert!(text.contains("<redacted>"));
    }
}
