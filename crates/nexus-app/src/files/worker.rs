//! The screen's background work: reading `shares.toml`, checking the
//! folder in the form, the folder picker and the elevated helper. The
//! window never waits for any of them (a network drive, the permission
//! prompt or the picker can take as long as they like).

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use super::helper::{Change, Outcome};
use super::list::{self, Loaded};
use super::policy::Refusal;
use super::system;
use crate::install::Elevated;

/// `shares.toml` as this account sees it. The window only shows it: what
/// is really shared is the service's decision, in `status.json`.
#[derive(Debug, Clone, PartialEq)]
pub enum Local {
    Read(Loaded),
    /// This account may not read it (or it is broken; the status says so).
    Hidden,
}

/// How a change ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The person closed the permission prompt.
    Declined,
    NotStarted(String),
    Finished(Outcome),
}

impl From<Elevated> for Ended {
    fn from(e: Elevated) -> Self {
        match e {
            Elevated::Refused => Ended::Declined,
            Elevated::NotStarted(detail) => Ended::NotStarted(detail),
            Elevated::Exited(code) => Ended::Finished(Outcome::from_code(code)),
        }
    }
}

#[derive(Debug)]
pub enum Answer {
    List(Local),
    /// The folder typed or picked, and whether it may be shared.
    Checked {
        path: String,
        result: Result<PathBuf, Refusal>,
    },
    /// The picker closed; `None` without a choice.
    Picked(Option<PathBuf>),
    Changed {
        change: Change,
        ended: Ended,
    },
}

enum Job {
    Read,
    Check(String),
}

pub struct Worker {
    jobs: Sender<Job>,
    answers: Receiver<Answer>,
    tx: Sender<Answer>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// Reads the list the way the screen shows it.
fn read(data: &std::path::Path) -> Local {
    let path = nexus_files::shares_file::path_in(data);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Local::Hidden,
    };
    list::parse(text.as_deref()).map_or(Local::Hidden, Local::Read)
}

impl Worker {
    /// `wake` is called after every answer (to repaint the window).
    pub fn start(data: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Worker {
        let (jobs, job_rx) = channel::<Job>();
        let (tx, answers) = channel();
        let (out, ring) = (tx.clone(), wake.clone());
        std::thread::spawn(move || {
            while let Ok(first) = job_rx.recv() {
                // While typing only the last path matters.
                let mut waiting = vec![first];
                waiting.extend(job_rx.try_iter());
                let last = waiting.iter().rposition(|j| matches!(j, Job::Check(_)));
                for (i, job) in waiting.into_iter().enumerate() {
                    let answer = match job {
                        Job::Read => Answer::List(read(&data)),
                        Job::Check(path) if Some(i) == last => Answer::Checked {
                            result: system::known_folders(&data)
                                .ok_or(Refusal::Other)
                                .and_then(|known| system::check_folder(&path, &known)),
                            path,
                        },
                        Job::Check(_) => continue,
                    };
                    let _ = out.send(answer);
                    ring();
                }
            }
        });
        Worker {
            jobs,
            answers,
            tx,
            wake,
        }
    }

    pub fn read(&self) {
        let _ = self.jobs.send(Job::Read);
    }

    pub fn check(&self, path: &str) {
        let _ = self.jobs.send(Job::Check(path.to_string()));
    }

    fn spawn(&self, work: impl FnOnce() -> Answer + Send + 'static) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work());
            wake();
        });
    }

    /// Opens the folder picker.
    pub fn pick(&self, title: String) {
        #[cfg(windows)]
        {
            let owner = super::picker::own_window();
            self.spawn(move || {
                Answer::Picked(super::picker::pick_folder(&title, owner).unwrap_or(None))
            });
        }
        #[cfg(not(windows))]
        {
            let _ = title;
            self.spawn(|| Answer::Picked(None));
        }
    }

    /// Makes a change through the elevated helper: Windows asks first.
    pub fn change(&self, change: Change) {
        self.spawn(move || {
            let ended = elevate(&change).into();
            Answer::Changed { change, ended }
        });
    }

    /// Answers since the last call.
    pub fn poll(&self) -> Vec<Answer> {
        self.answers.try_iter().collect()
    }
}

#[cfg(windows)]
fn elevate(change: &Change) -> Elevated {
    match std::env::current_exe() {
        Ok(exe) => crate::install::elevate::run_as_admin(
            &exe,
            &crate::install::command_line(&change.args()),
        ),
        Err(e) => Elevated::NotStarted(e.to_string()),
    }
}

#[cfg(not(windows))]
fn elevate(_: &Change) -> Elevated {
    Elevated::NotStarted("Windows only".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn it_reads_the_list_and_checks_the_last_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (ring, rang) = channel();
        let worker = Worker::start(
            dir.path().to_path_buf(),
            Arc::new(move || {
                let _ = ring.send(());
            }),
        );
        let wait = || rang.recv_timeout(Duration::from_secs(30)).unwrap();
        worker.read();
        wait();
        let answers = worker.poll();
        assert!(matches!(&answers[..], [Answer::List(Local::Read(l))] if *l == Loaded::default()));

        std::fs::write(nexus_files::shares_file::path_in(dir.path()), "not toml [").unwrap();
        worker.read();
        wait();
        assert!(matches!(&worker.poll()[..], [Answer::List(Local::Hidden)]));

        worker.check("\\\\servidor\\fotos");
        wait();
        let answers = worker.poll();
        let [Answer::Checked { path, result }] = &answers[..] else {
            panic!("{answers:?}");
        };
        assert_eq!(path, "\\\\servidor\\fotos");
        let why = if cfg!(windows) {
            Refusal::Network
        } else {
            Refusal::Other
        };
        assert_eq!(result, &Err(why));
    }

    #[test]
    fn a_closed_prompt_is_not_an_error() {
        assert_eq!(Ended::from(Elevated::Refused), Ended::Declined);
        assert_eq!(
            Ended::from(Elevated::Exited(0)),
            Ended::Finished(Outcome::Done)
        );
    }
}
