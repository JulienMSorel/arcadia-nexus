//! The DuckDNS updater and the outside port check that run inside `serve`
//! (one background thread), and the one-off port check of `status
//! --check`. The decisions are in [`crate::outside`], [`crate::duckdns`]
//! and [`crate::portcheck`]; HTTP goes through a [`Fetch`], so tests use a
//! fake.
//!
//! Every few seconds [`Updater::step`] reloads `coordinator.toml` and
//! `duckdns.toml` (a `duckdns set` is picked up without a restart), then
//! runs what is due: DuckDNS at start and every 5 minutes, the port check
//! at start and every 30 minutes, both with backoff on errors. Results go
//! to the database (`server_status`), where `GET /v1/server` and `status`
//! read them.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nexus_core::proto::server::{DuckDnsResult, PortState};

use crate::duckdns::{self, Answer};
use crate::fetch::Fetch;
use crate::outside::{
    self, check_allowed_at, DuckDnsRecord, Schedule, TcpRecord, KEY_DUCKDNS, KEY_TCP,
};
use crate::portcheck;
use crate::settings::{self, DuckDns, Settings};
use crate::store::Store;

/// How often the loop wakes up to reload settings and run due jobs.
pub const TICK: Duration = Duration::from_secs(5);

/// Something worth a console line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutsideEvent {
    /// DuckDNS accepted the update (printed when the IP or result changes).
    DuckDnsOk { name: String, ip: Option<IpAddr> },
    /// DuckDNS answered `KO`.
    DuckDnsRefused { name: String, retry_in: Duration },
    /// DuckDNS could not be reached or answered something unexpected.
    DuckDnsFailed {
        name: String,
        error: String,
        retry_in: Duration,
    },
    /// `duckdns.toml` was removed: no more updates.
    DuckDnsOff,
    /// The outside check answered (printed when the state changes).
    PortChecked { port: u16, state: PortState },
    /// The port check failed; the last result stays.
    PortCheckFailed {
        port: u16,
        error: CheckError,
        retry_in: Duration,
    },
    /// A settings file could not be read (printed when it changes).
    SettingsProblem(String),
}

/// Why a port check did not give a verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckError {
    /// `port_check_enabled = false`.
    Disabled,
    /// Asked less than a minute after the last one; may run at this time.
    TooSoon(i64),
    /// The URL template needs `{ip}` and the public IP is not known yet.
    NeedsIp,
    /// The service failed or answered something unreadable (no URL in it).
    Service(String),
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One DuckDNS update at `now`; the record is stored and returned, with
/// the error text when DuckDNS could not be reached.
pub fn update_duckdns(
    store: &Store,
    fetch: &dyn Fetch,
    settings: &Settings,
    d: &DuckDns,
    now: i64,
) -> (DuckDnsRecord, Option<String>) {
    let url = duckdns::update_url(&settings.duckdns_update_url, &d.domains, &d.token);
    let previous_ip = store
        .server_record::<DuckDnsRecord>(KEY_DUCKDNS)
        .ok()
        .flatten()
        .filter(|r| r.name == d.name())
        .and_then(|r| r.ip);
    let (result, ip, error) = match fetch.get(&url) {
        Ok(r) if r.status == 200 => match duckdns::parse_answer(&r.text()) {
            Ok(answer @ Answer::Ok { .. }) => {
                (DuckDnsResult::Ok, answer.public_ip().or(previous_ip), None)
            }
            Ok(Answer::Ko) => (DuckDnsResult::Ko, None, None),
            Err(e) => (DuckDnsResult::Error, previous_ip, Some(e)),
        },
        Ok(r) => (
            DuckDnsResult::Error,
            previous_ip,
            Some(format!("HTTP {}", r.status)),
        ),
        Err(e) => (DuckDnsResult::Error, previous_ip, Some(e.to_string())),
    };
    let record = DuckDnsRecord {
        name: d.name(),
        result,
        ip,
        checked: now,
    };
    // A failed write only loses this result; the next update writes again.
    let _ = store.set_server_record(KEY_DUCKDNS, &record);
    (record, error)
}

/// One outside check of TCP `port` at `now`, unless the last one (from
/// `serve` or `status --check`, or `last_attempt` in this process) was
/// less than a minute ago. A verdict is stored and returned.
pub fn check_port(
    store: &Store,
    fetch: &dyn Fetch,
    settings: &Settings,
    port: u16,
    last_attempt: Option<i64>,
    now: i64,
) -> Result<TcpRecord, CheckError> {
    if !settings.port_check_enabled {
        return Err(CheckError::Disabled);
    }
    let stored = store.server_record::<TcpRecord>(KEY_TCP).ok().flatten();
    let last = stored.as_ref().map(|r| r.checked).max(last_attempt);
    if let Some(at) = check_allowed_at(last, now) {
        return Err(CheckError::TooSoon(at));
    }
    let duck = store
        .server_record::<DuckDnsRecord>(KEY_DUCKDNS)
        .ok()
        .flatten();
    let ip = outside::public_ip(duck.as_ref(), stored.as_ref());
    let url =
        portcheck::check_url(&settings.port_check_url, port, ip).ok_or(CheckError::NeedsIp)?;
    let response = fetch
        .get(&url)
        .map_err(|e| CheckError::Service(e.to_string()))?;
    if response.status != 200 {
        return Err(CheckError::Service(format!("HTTP {}", response.status)));
    }
    let answer = portcheck::parse_answer(&response.text(), port).map_err(CheckError::Service)?;
    let record = TcpRecord {
        port,
        state: if answer.reachable {
            PortState::Open
        } else {
            PortState::Closed
        },
        ip: answer.ip,
        checked: now,
    };
    let _ = store.set_server_record(KEY_TCP, &record);
    Ok(record)
}

/// The background job of `serve`.
pub struct Updater {
    dir: PathBuf,
    store: Arc<Store>,
    fetch: Arc<dyn Fetch>,
    listen_port: u16,
    settings: Settings,
    duckdns: Option<DuckDns>,
    duck_schedule: Schedule,
    port_schedule: Schedule,
    /// What was last printed, so lines appear only on changes.
    shown_duck: Option<(DuckDnsResult, Option<IpAddr>)>,
    shown_port: Option<PortState>,
    shown_problem: Option<String>,
    last_port_attempt: Option<i64>,
    started: bool,
}

fn minutes(m: u32) -> Duration {
    Duration::from_secs(u64::from(m.max(1)) * 60)
}

impl Updater {
    /// An updater for the data folder `dir`; `listen_port` is the TCP port
    /// `serve` listens on. `settings` comes from
    /// [`settings::load_and_upgrade_settings`].
    pub fn new(
        dir: PathBuf,
        store: Arc<Store>,
        fetch: Arc<dyn Fetch>,
        listen_port: u16,
        settings: Settings,
    ) -> Self {
        Self {
            duck_schedule: Schedule::new(
                minutes(settings.duckdns_interval_mins),
                outside::DUCKDNS_MAX_DELAY,
            ),
            port_schedule: Schedule::new(
                minutes(settings.port_check_interval_mins),
                outside::PORT_CHECK_MAX_DELAY,
            ),
            dir,
            store,
            fetch,
            listen_port,
            settings,
            duckdns: None,
            shown_duck: None,
            shown_port: None,
            shown_problem: None,
            last_port_attempt: None,
            started: false,
        }
    }

    /// The TCP port checked from outside.
    pub fn tcp_port(&self) -> u16 {
        self.settings.tcp_port_for(self.listen_port)
    }

    /// Rereads both settings files; a change makes the affected job due.
    fn reload(&mut self, events: &mut Vec<OutsideEvent>) {
        let mut problem = None;
        match settings::load_settings(&self.dir) {
            Ok(loaded) => {
                let s = loaded.settings;
                if s.duckdns_update_url != self.settings.duckdns_update_url
                    || s.duckdns_interval_mins != self.settings.duckdns_interval_mins
                {
                    self.duck_schedule.reset(minutes(s.duckdns_interval_mins));
                }
                if s.port_check_url != self.settings.port_check_url
                    || s.port_check_enabled != self.settings.port_check_enabled
                    || s.port_check_interval_mins != self.settings.port_check_interval_mins
                    || s.tcp_port != self.settings.tcp_port
                {
                    self.port_schedule
                        .reset(minutes(s.port_check_interval_mins));
                }
                self.settings = s;
            }
            Err(e) => problem = Some(e.to_string()),
        }
        let duckdns = match settings::load_duckdns(&self.dir) {
            Ok(d) => d,
            Err(e) => {
                problem.get_or_insert(e.to_string());
                None
            }
        };
        if duckdns != self.duckdns || !self.started {
            if duckdns.is_none() {
                let _ = self.store.clear_server_record(KEY_DUCKDNS);
                if self.duckdns.is_some() {
                    events.push(OutsideEvent::DuckDnsOff);
                }
            }
            self.duck_schedule
                .reset(minutes(self.settings.duckdns_interval_mins));
            self.shown_duck = None;
            self.duckdns = duckdns;
        }
        if problem != self.shown_problem {
            if let Some(p) = &problem {
                events.push(OutsideEvent::SettingsProblem(p.clone()));
            }
            self.shown_problem = problem;
        }
        self.started = true;
    }

    /// Reloads the settings and runs what is due at `now`.
    pub fn step(&mut self, now: i64) -> Vec<OutsideEvent> {
        let mut events = Vec::new();
        self.reload(&mut events);

        if let Some(d) = self.duckdns.clone() {
            if self.duck_schedule.is_due(now) {
                let (record, error) =
                    update_duckdns(&self.store, self.fetch.as_ref(), &self.settings, &d, now);
                let ok = record.result == DuckDnsResult::Ok;
                let retry_in = self.duck_schedule.done(ok, now);
                let shown = (record.result, record.ip);
                match record.result {
                    DuckDnsResult::Ok if self.shown_duck != Some(shown) => {
                        events.push(OutsideEvent::DuckDnsOk {
                            name: record.name.clone(),
                            ip: record.ip,
                        });
                    }
                    DuckDnsResult::Ok => {}
                    DuckDnsResult::Ko => events.push(OutsideEvent::DuckDnsRefused {
                        name: record.name.clone(),
                        retry_in,
                    }),
                    _ => events.push(OutsideEvent::DuckDnsFailed {
                        name: record.name.clone(),
                        error: error.unwrap_or_default(),
                        retry_in,
                    }),
                }
                self.shown_duck = Some(shown);
            }
        }

        if self.settings.port_check_enabled && self.port_schedule.is_due(now) {
            let port = self.tcp_port();
            match check_port(
                &self.store,
                self.fetch.as_ref(),
                &self.settings,
                port,
                self.last_port_attempt,
                now,
            ) {
                Ok(record) => {
                    self.last_port_attempt = Some(now);
                    self.port_schedule.done(true, now);
                    if self.shown_port != Some(record.state) {
                        events.push(OutsideEvent::PortChecked {
                            port,
                            state: record.state,
                        });
                        self.shown_port = Some(record.state);
                    }
                }
                Err(CheckError::TooSoon(at)) => self.port_schedule.postpone(at),
                Err(CheckError::Disabled) => {}
                Err(error) => {
                    self.last_port_attempt = Some(now);
                    let retry_in = self.port_schedule.done(false, now);
                    events.push(OutsideEvent::PortCheckFailed {
                        port,
                        error,
                        retry_in,
                    });
                }
            }
        }
        events
    }

    /// Runs [`Updater::step`] every [`TICK`] until `stop` is set; `log`
    /// gets every event.
    pub fn run(mut self, log: impl Fn(OutsideEvent), stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            for event in self.step(unix_now()) {
                log(event);
            }
            let mut slept = Duration::ZERO;
            while slept < TICK && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
                slept += Duration::from_millis(200);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::{FetchError, Response};
    use std::sync::Mutex;

    const NOW: i64 = 1_700_000_000;
    const TOKEN: &str = "00000000-0000-0000-0000-000000000000";

    /// Answers by URL prefix, records every URL asked.
    #[derive(Default)]
    struct FakeFetch {
        answers: Mutex<Vec<(String, Result<Response, FetchError>)>>,
        asked: Mutex<Vec<String>>,
    }

    impl FakeFetch {
        fn answer(&self, prefix: &str, status: u16, body: &str) {
            self.answers.lock().unwrap().insert(
                0,
                (
                    prefix.into(),
                    Ok(Response {
                        status,
                        body: body.as_bytes().to_vec(),
                    }),
                ),
            );
        }

        fn fail(&self, prefix: &str) {
            self.answers.lock().unwrap().insert(
                0,
                (
                    prefix.into(),
                    Err(FetchError::Connect {
                        host: "www.duckdns.org".into(),
                        error: "refused".into(),
                    }),
                ),
            );
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Fetch for FakeFetch {
        fn get(&self, url: &str) -> Result<Response, FetchError> {
            self.asked.lock().unwrap().push(url.to_string());
            self.answers
                .lock()
                .unwrap()
                .iter()
                .find(|(p, _)| url.starts_with(p.as_str()))
                .map(|(_, a)| a.clone())
                .unwrap_or(Err(FetchError::BadUrl))
        }
    }

    fn setup() -> (tempfile::TempDir, Arc<Store>, Arc<FakeFetch>, Updater) {
        let dir = tempfile::tempdir().unwrap();
        let loaded = settings::load_and_upgrade_settings(dir.path()).unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let fetch = Arc::new(FakeFetch::default());
        let updater = Updater::new(
            dir.path().to_path_buf(),
            store.clone(),
            fetch.clone(),
            8443,
            loaded.settings,
        );
        (dir, store, fetch, updater)
    }

    fn set_duckdns(dir: &tempfile::TempDir) {
        let d = DuckDns {
            domains: vec!["example".into()],
            token: TOKEN.into(),
        };
        settings::save_duckdns(dir.path(), &d).unwrap();
    }

    const DUCK: &str = "https://www.duckdns.org/update";
    const PORT: &str = "https://ifconfig.co/port/";

    #[test]
    fn duckdns_and_port_check_run_at_start_then_on_schedule() {
        let (dir, store, fetch, mut up) = setup();
        set_duckdns(&dir);
        fetch.answer(DUCK, 200, "OK\n203.0.113.7\n\nUPDATED");
        fetch.answer(
            PORT,
            200,
            r#"{"ip":"203.0.113.7","port":8443,"reachable":true}"#,
        );

        let events = up.step(NOW);
        assert_eq!(
            events,
            [
                OutsideEvent::DuckDnsOk {
                    name: "example.duckdns.org".into(),
                    ip: Some("203.0.113.7".parse().unwrap())
                },
                OutsideEvent::PortChecked {
                    port: 8443,
                    state: PortState::Open
                }
            ]
        );
        assert_eq!(
            fetch.asked(),
            [
                format!("{DUCK}?domains=example&token={TOKEN}&ip=&verbose=true"),
                format!("{PORT}8443")
            ]
        );
        let rec: DuckDnsRecord = store.server_record(KEY_DUCKDNS).unwrap().unwrap();
        assert_eq!(rec.result, DuckDnsResult::Ok);
        let tcp: TcpRecord = store.server_record(KEY_TCP).unwrap().unwrap();
        assert_eq!(
            (tcp.port, tcp.state, tcp.checked),
            (8443, PortState::Open, NOW)
        );

        // Nothing due 4 min later; DuckDNS again at 5 min (quietly: same
        // IP), the port check at 30 min.
        assert!(up.step(NOW + 240).is_empty());
        assert_eq!(fetch.asked().len(), 2);
        assert!(up.step(NOW + 300).is_empty());
        assert_eq!(fetch.asked().len(), 3);
        up.step(NOW + 1800);
        assert_eq!(
            fetch.asked().iter().filter(|u| u.starts_with(PORT)).count(),
            2
        );
    }

    #[test]
    fn duckdns_errors_back_off_and_keep_the_last_ip() {
        let (dir, store, fetch, mut up) = setup();
        set_duckdns(&dir);
        fetch.answer(DUCK, 200, "OK\n203.0.113.7\n\nNOCHANGE");
        fetch.answer(PORT, 200, r#"{"port":8443,"reachable":false}"#);
        up.step(NOW);
        fetch.fail(DUCK);
        let events = up.step(NOW + 300);
        let OutsideEvent::DuckDnsFailed {
            error, retry_in, ..
        } = &events[0]
        else {
            panic!("{events:?}")
        };
        assert!(error.contains("www.duckdns.org") && !error.contains(TOKEN));
        assert_eq!(*retry_in, Duration::from_secs(300));
        let rec: DuckDnsRecord = store.server_record(KEY_DUCKDNS).unwrap().unwrap();
        assert_eq!(rec.result, DuckDnsResult::Error);
        assert_eq!(rec.ip, Some("203.0.113.7".parse().unwrap()));
        // Second failure: 10 min.
        let events = up.step(NOW + 600);
        assert!(matches!(
            &events[0],
            OutsideEvent::DuckDnsFailed { retry_in, .. } if *retry_in == Duration::from_secs(600)
        ));
        // KO: refused, no IP.
        fetch.answer(DUCK, 200, "KO");
        let events = up.step(NOW + 1200);
        assert!(matches!(&events[0], OutsideEvent::DuckDnsRefused { .. }));
        let rec: DuckDnsRecord = store.server_record(KEY_DUCKDNS).unwrap().unwrap();
        assert_eq!((rec.result, rec.ip), (DuckDnsResult::Ko, None));
    }

    #[test]
    fn duckdns_set_and_clear_are_picked_up() {
        let (dir, store, fetch, mut up) = setup();
        fetch.answer(DUCK, 200, "OK\n203.0.113.7\n\nUPDATED");
        fetch.answer(PORT, 200, r#"{"port":8443,"reachable":true}"#);
        up.step(NOW);
        assert!(
            fetch.asked().iter().all(|u| !u.starts_with(DUCK)),
            "not set up"
        );
        set_duckdns(&dir);
        let events = up.step(NOW + 5);
        assert!(matches!(&events[0], OutsideEvent::DuckDnsOk { .. }));
        settings::clear_duckdns(dir.path()).unwrap();
        assert_eq!(up.step(NOW + 10), [OutsideEvent::DuckDnsOff]);
        assert_eq!(
            store.server_record::<DuckDnsRecord>(KEY_DUCKDNS).unwrap(),
            None
        );
        // A broken file is reported once.
        std::fs::write(dir.path().join(settings::DUCKDNS_FILE), "token = 1").unwrap();
        assert!(matches!(
            up.step(NOW + 15).as_slice(),
            [OutsideEvent::SettingsProblem(_)]
        ));
        assert!(up.step(NOW + 20).is_empty());
    }

    #[test]
    fn port_check_spacing_failures_and_settings() {
        let (dir, store, fetch, mut up) = setup();
        fetch.answer(PORT, 429, "slow down");
        let events = up.step(NOW);
        let OutsideEvent::PortCheckFailed {
            error, retry_in, ..
        } = &events[0]
        else {
            panic!("{events:?}")
        };
        assert_eq!(*error, CheckError::Service("HTTP 429".into()));
        assert_eq!(*retry_in, Duration::from_secs(1800));
        assert_eq!(store.server_record::<TcpRecord>(KEY_TCP).unwrap(), None);

        // `status --check` 30 s later is too soon; 60 s later it runs.
        fetch.answer(PORT, 200, r#"{"port":8443,"reachable":true}"#);
        let s = up.settings.clone();
        assert_eq!(
            check_port(&store, fetch.as_ref(), &s, 8443, None, NOW + 30).map(|_| ()),
            Ok(()),
            "a separate process does not know the failed attempt"
        );
        assert_eq!(
            check_port(&store, fetch.as_ref(), &s, 8443, None, NOW + 60),
            Err(CheckError::TooSoon(NOW + 90))
        );

        // Another port and a template with {ip} in the settings file.
        let mut changed = s.clone();
        changed.tcp_port = 9443;
        changed.port_check_url = "https://checker.example/?host={ip}&port={port}".into();
        std::fs::write(
            dir.path().join(settings::SETTINGS_FILE),
            settings::settings_to_toml(&changed),
        )
        .unwrap();
        // The public IP is not known yet (no DuckDNS, the service did not
        // say): the check waits for it without asking anyone.
        let asked = fetch.asked().len();
        let events = up.step(NOW + 100);
        assert_eq!(
            events,
            [OutsideEvent::PortCheckFailed {
                port: 9443,
                error: CheckError::NeedsIp,
                retry_in: Duration::from_secs(1800)
            }]
        );
        assert_eq!(fetch.asked().len(), asked);

        // Once DuckDNS knows it, the IP goes into the URL.
        store
            .set_server_record(
                KEY_DUCKDNS,
                &DuckDnsRecord {
                    name: "example.duckdns.org".into(),
                    result: DuckDnsResult::Ok,
                    ip: Some("203.0.113.7".parse().unwrap()),
                    checked: NOW,
                },
            )
            .unwrap();
        fetch.answer("https://checker.example/", 200, r#"{"open": false}"#);
        let rec = check_port(&store, fetch.as_ref(), &changed, 9443, None, NOW + 200).unwrap();
        assert_eq!(rec.state, PortState::Closed);
        assert_eq!(
            fetch.asked().last().unwrap(),
            "https://checker.example/?host=203.0.113.7&port=9443"
        );
    }

    #[test]
    fn disabled_port_check_never_asks() {
        let (dir, _store, fetch, mut up) = setup();
        let mut s = up.settings.clone();
        s.port_check_enabled = false;
        std::fs::write(
            dir.path().join(settings::SETTINGS_FILE),
            settings::settings_to_toml(&s),
        )
        .unwrap();
        assert!(up.step(NOW).is_empty());
        assert!(fetch.asked().is_empty());
    }
}
