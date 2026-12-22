//! The explorer's calls to other devices, off the window's thread. Every
//! call has its own thread and a connection from a small pool, so a device
//! that does not answer never holds up another one, and leaving a folder
//! ends its call at once.
//!
//! [`Worker::ask`] gives back a [`Call`]. Dropping it cancels the call;
//! an answer whose call is gone matches nothing any more and is ignored.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::files::{ErrorCode, RelPath, ShareInfo, TrashItem};
use nexus_files::{CancelToken, ClientError, ClientOptions, FileClient, NetworkError};

use super::listing::Row;

/// A device to call, and this device's own virtual IP to call from. The
/// second is not optional: without it nothing connects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Host {
    pub addr: SocketAddrV4,
    pub local: Ipv4Addr,
}

impl Host {
    pub fn options(self) -> ClientOptions {
        ClientOptions {
            local_ip: Some(self.local),
            ..ClientOptions::default()
        }
    }
}

/// A change in a share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Mkdir {
        path: RelPath,
    },
    Rename {
        path: RelPath,
        name: String,
    },
    /// From, to.
    Move {
        items: Vec<(RelPath, RelPath)>,
    },
    Delete {
        paths: Vec<RelPath>,
    },
    Restore {
        item: TrashItem,
        /// Another place than the old one.
        to: Option<RelPath>,
    },
    /// Deletes for good: one item of the trash, or all of it.
    Purge {
        id: Option<String>,
    },
}

/// How a change ended. With several items, some can fail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changed {
    pub done: u32,
    /// The name of what failed, and why.
    pub failed: Vec<(String, ClientError)>,
    /// Not tried any more, because the connection broke.
    pub left: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    Shares,
    List {
        share: String,
        path: RelPath,
    },
    /// How many items the trash has.
    TrashCount {
        share: String,
    },
    Trash {
        share: String,
    },
    Change {
        share: String,
        change: Change,
    },
}

#[derive(Debug)]
pub enum Done {
    Shares(Result<Vec<ShareInfo>, ClientError>),
    List(Result<Vec<Row>, ClientError>),
    TrashCount(Result<u32, ClientError>),
    Trash(Result<Vec<TrashItem>, ClientError>),
    Changed(Changed),
    /// Windows' picker closed; nothing if it was cancelled.
    Picked(Vec<PathBuf>),
}

impl Done {
    /// Did the connection break under this question?
    fn is_cut(&self) -> bool {
        let error = match self {
            Done::Shares(r) => r.as_ref().err(),
            Done::List(r) => r.as_ref().err(),
            Done::TrashCount(r) => r.as_ref().err(),
            Done::Trash(r) => r.as_ref().err(),
            Done::Changed(_) | Done::Picked(_) => None,
        };
        matches!(error, Some(ClientError::Network(NetworkError::Closed)))
    }
}

#[derive(Debug)]
pub struct Answer {
    pub ticket: u64,
    pub done: Done,
}

/// A call that is running. Dropping it cancels it.
#[derive(Debug)]
pub struct Call {
    ticket: u64,
    token: CancelToken,
}

impl Call {
    pub fn is(&self, ticket: u64) -> bool {
        self.ticket == ticket
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// Connections kept for the next call, per device. The device allows 8 in
/// all, and transfers need some.
const IDLE_PER_HOST: usize = 2;
/// The device closes an idle connection after 120 s.
const IDLE_FOR: Duration = Duration::from_secs(100);

#[derive(Default)]
struct Pool(Mutex<Vec<(Host, FileClient, Instant)>>);

impl Pool {
    /// A connection that is still open, as far as this side knows.
    fn take(&self, host: Host) -> Option<FileClient> {
        let mut idle = self.0.lock().unwrap_or_else(|e| e.into_inner());
        idle.retain(|(_, _, since)| since.elapsed() < IDLE_FOR);
        let at = idle.iter().rposition(|(h, _, _)| *h == host)?;
        Some(idle.swap_remove(at).1)
    }

    fn give_back(&self, host: Host, mut client: FileClient, token: &CancelToken) {
        // From here on the old token cannot cut this connection; if it did
        // so before, the connection is of no use.
        client.set_cancel_token(CancelToken::new());
        if token.is_cancelled() {
            return;
        }
        let mut idle = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if idle.iter().filter(|(h, _, _)| *h == host).count() < IDLE_PER_HOST {
            idle.push((host, client, Instant::now()));
        }
    }
}

pub struct Worker {
    tickets: u64,
    tx: Sender<Answer>,
    answers: Receiver<Answer>,
    wake: Arc<dyn Fn() + Send + Sync>,
    pool: Arc<Pool>,
}

impl Worker {
    /// `wake` is called after every answer (to repaint the window).
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Worker {
        let (tx, answers) = channel();
        Worker {
            tickets: 0,
            tx,
            answers,
            wake,
            pool: Arc::default(),
        }
    }

    fn start(
        &mut self,
        token: CancelToken,
        if_not: Done,
        work: impl FnOnce() -> Done + Send + 'static,
    ) -> Call {
        self.tickets += 1;
        let ticket = self.tickets;
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let thread = std::thread::Builder::new().name("nexus-explorer".into());
        let started = thread.spawn(move || {
            let done = work();
            let _ = tx.send(Answer { ticket, done });
            wake();
        });
        if started.is_err() {
            // No more threads: an answer all the same.
            let _ = self.tx.send(Answer {
                ticket,
                done: if_not,
            });
            (self.wake)();
        }
        Call { ticket, token }
    }

    /// Starts a call. Never blocks.
    pub fn ask(&mut self, host: Host, job: Job) -> Call {
        let token = CancelToken::new();
        let (pool, mine) = (self.pool.clone(), token.clone());
        let if_not = failed(&job, ClientError::Network(NetworkError::Connect));
        self.start(token, if_not, move || {
            // The device may have closed a kept connection long ago (it
            // was restarted, say). That is no news about the device now, so
            // a question is asked again on a new connection. A change is
            // not repeated: it gets a new one from the start.
            let kept = match &job {
                Job::Change { .. } => None,
                _ => pool.take(host),
            };
            if let Some(mut client) = kept {
                client.set_cancel_token(mine.clone());
                let done = run(&mut client, job.clone());
                if !done.is_cut() {
                    pool.give_back(host, client, &mine);
                    return done;
                }
            }
            let mut client = FileClient::new(host.addr, host.options());
            client.set_cancel_token(mine.clone());
            let done = run(&mut client, job);
            pool.give_back(host, client, &mine);
            done
        })
    }

    /// Windows' picker: files to upload, or a folder.
    pub fn pick(&mut self, title: String, folder: bool) -> Call {
        #[cfg(windows)]
        let owner = crate::files::picker::own_window();
        let work = move || {
            #[cfg(windows)]
            let picked = if folder {
                crate::files::picker::pick_folder(&title, owner)
                    .map(|p| p.into_iter().collect())
                    .unwrap_or_default()
            } else {
                crate::files::picker::pick_files(&title, owner).unwrap_or_default()
            };
            #[cfg(not(windows))]
            let picked = {
                let _ = (title, folder);
                Vec::new()
            };
            Done::Picked(picked)
        };
        self.start(CancelToken::new(), Done::Picked(Vec::new()), work)
    }

    /// Answers since the last call.
    pub fn poll(&self) -> Vec<Answer> {
        self.answers.try_iter().collect()
    }
}

fn failed(job: &Job, error: ClientError) -> Done {
    match job {
        Job::Shares => Done::Shares(Err(error)),
        Job::List { .. } => Done::List(Err(error)),
        Job::TrashCount { .. } => Done::TrashCount(Err(error)),
        Job::Trash { .. } => Done::Trash(Err(error)),
        Job::Change { .. } => Done::Changed(Changed {
            failed: vec![(String::new(), error)],
            ..Changed::default()
        }),
    }
}

fn run(client: &mut FileClient, job: Job) -> Done {
    match job {
        Job::Shares => Done::Shares(client.shares()),
        Job::List { share, path } => Done::List(
            client
                .list_all(&share, &path.to_string())
                .map(|entries| entries.into_iter().map(Row::from).collect()),
        ),
        Job::TrashCount { share } => {
            Done::TrashCount(client.trash_list(&share, 0, Some(1)).map(|p| p.total))
        }
        Job::Trash { share } => Done::Trash(client.trash_list_all(&share)),
        Job::Change { share, change } => Done::Changed(make(client, &share, change)),
    }
}

/// Is there no point in going on with the next item?
fn is_over(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Network(_) | ClientError::Protocol(_) | ClientError::Cancelled
    ) || matches!(
        error.code(),
        Some(ErrorCode::ReadOnly | ErrorCode::UnknownShare | ErrorCode::ShareMissing)
    )
}

fn each<T>(
    items: Vec<T>,
    name: impl Fn(&T) -> String,
    mut act: impl FnMut(&T) -> Result<(), ClientError>,
) -> Changed {
    let mut result = Changed::default();
    let total = items.len() as u32;
    for (n, item) in items.iter().enumerate() {
        match act(item) {
            Ok(()) => result.done += 1,
            Err(e) => {
                let over = is_over(&e);
                result.failed.push((name(item), e));
                if over {
                    result.left = total - n as u32 - 1;
                    break;
                }
            }
        }
    }
    result
}

fn last_name(path: &RelPath) -> String {
    path.name().unwrap_or_default().to_string()
}

fn make(client: &mut FileClient, share: &str, change: Change) -> Changed {
    match change {
        Change::Mkdir { path } => each(vec![path], last_name, |p| {
            client.mkdir(share, &p.to_string())
        }),
        Change::Rename { path, name } => each(vec![path], last_name, |p| {
            client.rename(share, &p.to_string(), &name)
        }),
        Change::Move { items } => each(
            items,
            |(from, _)| last_name(from),
            |(from, to)| client.move_to(share, &from.to_string(), &to.to_string()),
        ),
        Change::Delete { paths } => each(paths, last_name, |p| {
            client.delete(share, &p.to_string()).map(|_| ())
        }),
        Change::Restore { item, to } => {
            let to = to.map(|p| p.to_string());
            each(
                vec![item],
                |i| i.path.rsplit('/').next().unwrap_or_default().to_string(),
                |i| {
                    client
                        .trash_restore(share, &i.id, to.as_deref())
                        .map(|_| ())
                },
            )
        }
        Change::Purge { id } => match client.trash_purge(share, id.as_deref()) {
            Ok(done) => Changed {
                done,
                ..Changed::default()
            },
            Err(e) => Changed {
                failed: vec![(String::new(), e)],
                ..Changed::default()
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(code: ErrorCode) -> ClientError {
        ClientError::Server {
            code,
            message: String::new(),
        }
    }

    #[test]
    fn one_bad_item_does_not_stop_the_others_but_a_cut_does() {
        let items = || vec!["a", "b", "c", "d"];
        let named = |s: &&str| s.to_string();
        let some = each(items(), named, |i| {
            if *i == "b" {
                Err(server(ErrorCode::AlreadyExists))
            } else {
                Ok(())
            }
        });
        assert_eq!((some.done, some.failed.len(), some.left), (3, 1, 0));
        assert_eq!(some.failed[0].0, "b");
        for error in [
            ClientError::Network(NetworkError::Closed),
            server(ErrorCode::ReadOnly),
        ] {
            let cut = each(items(), named, |i| {
                if *i == "b" {
                    Err(error.clone())
                } else {
                    Ok(())
                }
            });
            assert_eq!((cut.done, cut.failed.len(), cut.left), (1, 1, 2));
        }
    }

    #[test]
    fn every_connection_starts_from_the_virtual_ip() {
        let host = Host {
            addr: "100.64.0.2:41642".parse().unwrap(),
            local: Ipv4Addr::new(100, 64, 0, 1),
        };
        assert_eq!(host.options().local_ip, Some(host.local));
    }

    #[test]
    fn dropping_a_call_cancels_it() {
        let token = CancelToken::new();
        let call = Call {
            ticket: 7,
            token: token.clone(),
        };
        assert!(call.is(7) && !call.is(8) && !token.is_cancelled());
        drop(call);
        assert!(token.is_cancelled());
    }
}
