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
use nexus_core::device::{DeviceId, Role};
use nexus_core::proto;
use nexus_net::{CoordClient, Secret};

use crate::invites_view::{Problem, Snapshot, Unavailable};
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
}

/// Which kind of job an error belongs to (where the screen shows it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Refresh,
    Create,
    Revoke,
    Remove,
}

impl Job {
    pub fn kind(&self) -> JobKind {
        match self {
            Job::Refresh => JobKind::Refresh,
            Job::Create(_) => JobKind::Create,
            Job::Revoke(_) => JobKind::Revoke,
            Job::Remove(_) => JobKind::Remove,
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
fn refresh(access: &Access) -> Result<Snapshot, nexus_net::CoordError> {
    let peers = access.client.peers(&access.secret)?;
    let invites = if peers.me.role.is_owner() {
        access.client.invites(&access.secret)?.invites
    } else {
        Vec::new()
    };
    Ok(Snapshot { peers, invites })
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
    let fail = |e: nexus_net::CoordError| Outcome::Failed {
        kind,
        problem: Problem::of(&e),
        address: address.clone(),
    };
    let result: Result<Option<Outcome>, nexus_net::CoordError> = match job {
        Job::Refresh => Ok(None),
        Job::Create(role) => access.client.create_invite(&access.secret, &role).map(
            |r: proto::CreateInviteResponse| {
                Some(Outcome::Created(Created {
                    id: r.id,
                    code: r.code,
                    expires_at: r.expires_at,
                    for_owner: role.is_owner(),
                }))
            },
        ),
        Job::Revoke(id) => access
            .client
            .revoke_invite(&access.secret, id)
            .map(|_| Some(Outcome::Revoked(id))),
        Job::Remove(id) => access
            .client
            .remove_device(&access.secret, id)
            .map(|_| Some(Outcome::Removed(id))),
    };
    match result {
        Ok(Some(outcome)) => send(outcome),
        Ok(None) => {}
        Err(e) => send(fail(e)),
    }
    // Every job ends with fresh lists (after a failure too: the invite may
    // have been used or the device removed meanwhile).
    match refresh(&access) {
        Ok(snapshot) => send(Outcome::Loaded(snapshot)),
        Err(e) => {
            // A failed action already said what went wrong.
            let mut f = fail(e);
            if let Outcome::Failed { kind: k, .. } = &mut f {
                *k = JobKind::Refresh;
            }
            send(f);
        }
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
