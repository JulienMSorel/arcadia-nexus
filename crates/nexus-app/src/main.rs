//! `ArcadiaNexus.exe`: the device app.
//!
//! - No arguments (or `window`): the window with the devices and their
//!   status, and a tray icon ([`gui`], [`tray`]). It runs as the user and
//!   only reads `status.json` from the agent's data folder.
//! - `join`, `run`, `status`: the agent on the command line (P1-04).
//! - `service install|uninstall|start|stop`: the Windows service that runs
//!   the same agent loop as `run`, as SYSTEM ([`service`]).
//! - No arguments on a PC without a device: the "Join a network" window
//!   that installs the app for a friend; `install-elevated` and
//!   `uninstall-elevated` are its elevated steps ([`install`], P2-05).
//! - `shares add|set|remove|repair`: the elevated helper that changes which
//!   folders this PC shares ([`files`], P3-03).
//!
//! Pure modules: [`cli`], [`i18n`], [`console`], [`theme`], [`status`],
//! [`view`], the text side of [`store`] and [`service`]. This file is the
//! I/O glue.

mod cli;
mod console;
mod files;
mod fonts;
mod gui;
mod i18n;
mod icons;
mod install;
mod invite_worker;
mod invites_view;
mod mc_worker;
mod minecraft_view;
#[cfg(windows)]
mod platform;
mod service;
mod status;
mod store;
mod theme;
#[cfg(windows)]
mod tray;
mod view;

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock};

use nexus_core::config::Config;
use nexus_core::identity::PrivateKey;
use nexus_net::{agent, Agent, AgentEvent, AgentSettings, CoordClient, Identity, Notice, Secret};

use crate::cli::{Command, Common, Join, ServiceAction};
use crate::i18n::{Lang, Texts};
use crate::status::{ThisDevice, Tracker};
use crate::store::{prefs_path, unix_now, DataDir, PeersFile, Prefs};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = Env::read();

    // The friend installer's elevated steps (started by the app itself).
    if let Some(internal) = install::parse_internal(&args) {
        return install::exec::run_internal(&env, internal);
    }

    // The shared folders' elevated helper (started by the window, P3-03).
    if let Some(change) = files::helper::parse(&args) {
        return files::helper::run(change);
    }

    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            let t = env.texts(cli::lang_flag(&args), "");
            eprintln!("{}", t.tf(e.key, &[("value", &e.value)]));
            eprintln!();
            eprintln!("{}", usage(&t));
            return ExitCode::from(2);
        }
    };

    let (t, result) = match &command {
        Command::Help => {
            let t = env.texts(cli::lang_flag(&args), "");
            println!("{}", banner(&t));
            println!("{}", usage(&t));
            return ExitCode::SUCCESS;
        }
        Command::Version => {
            println!("{}", nexus_core::version());
            return ExitCode::SUCCESS;
        }
        Command::Window { common } => return run_window(&env, common, args.is_empty()),
        Command::Join(join) => {
            let t = env.texts(join.common.lang, "");
            let r = run_join(&t, join);
            (t, r)
        }
        Command::Run { common } => {
            let data = data_dir(common);
            let lang = env.lang(common.lang, &agent_language(&data));
            let t = Texts::new(lang);
            let r = run_agent(&t, lang, &data, Output::Console);
            (t, r)
        }
        Command::Status { common } => {
            let t = env.texts(common.lang, "");
            let r = run_status(&t, common);
            (t, r)
        }
        Command::Service { action, common } => {
            let data = data_dir(common);
            let t = Texts::new(env.lang(common.lang, &agent_language(&data)));
            let r = run_service_command(&t, *action, common, &data);
            (t, r)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(detail) => {
            eprintln!("{}", t.tf("agent.error", &[("detail", &detail)]));
            ExitCode::FAILURE
        }
    }
}

/// Errors are already translated sentences.
type Failure = String;

/// What the environment says about the language.
struct Env {
    lang_var: Option<String>,
    locale: Option<String>,
}

impl Env {
    fn read() -> Env {
        Env {
            lang_var: std::env::var("ARCADIA_NEXUS_LANG").ok(),
            locale: sys_locale::get_locale(),
        }
    }

    /// `--lang`, the variable, the config's `language`, the locale.
    fn lang(&self, flag: Option<Lang>, config: &str) -> Lang {
        i18n::pick_with_config(
            flag,
            self.lang_var.as_deref(),
            config,
            self.locale.as_deref(),
        )
    }

    fn texts(&self, flag: Option<Lang>, config: &str) -> Texts {
        Texts::new(self.lang(flag, config))
    }
}

fn banner(t: &Texts) -> String {
    t.tf("agent.banner", &[("version", nexus_core::version())])
}

fn usage(t: &Texts) -> String {
    format!("{}\n\n{}", t.t("agent.usage"), t.t("service.usage"))
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn data_dir(common: &Common) -> DataDir {
    DataDir::new(common.data_dir.clone().unwrap_or_else(|| {
        let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
        cli::default_data_dir(program_data.as_deref(), exe_dir().as_deref())
    }))
}

/// The `language` of the agent's `config.toml` (empty when unset or
/// unreadable).
fn agent_language(data: &DataDir) -> String {
    data.load_config()
        .ok()
        .flatten()
        .map(|c| c.language)
        .unwrap_or_default()
}

fn print_data_dir(t: &Texts, data: &DataDir) {
    println!(
        "{}",
        t.tf(
            "agent.data_dir",
            &[("path", &data.path.display().to_string())]
        )
    );
}

// ------------------------------------------------------------------ window

fn run_window(env: &Env, common: &Common, no_args: bool) -> ExitCode {
    let data = data_dir(common);
    let app_data = std::env::var_os("APPDATA").map(PathBuf::from);
    let prefs = Prefs {
        path: prefs_path(app_data.as_deref(), exe_dir().as_deref()),
    };
    let config = prefs.load();
    let lang = env.lang(common.lang, &config.language);

    // First run of the downloaded exe: "Join a network" (P2-05).
    if let Some(code) = install::exec::first_run(no_args, &data, lang, &config) {
        return code;
    }

    #[cfg(windows)]
    {
        // One window per user: a second start shows the first one.
        let Some(instance) = platform::SingleInstance::acquire() else {
            platform::SingleInstance::show_existing();
            return ExitCode::SUCCESS;
        };
        // Started from Explorer, the console belongs to us alone: close it.
        platform::detach_own_console();
        let result = gui::run(gui::Options {
            data,
            prefs,
            config,
            lang_flag: common.lang,
            lang_var: env.lang_var.clone(),
            locale: env.locale.clone(),
            show_signal: Some(Box::new(move |f| instance.listen(f))),
        });
        finish_window(lang, result)
    }
    #[cfg(not(windows))]
    {
        let result = gui::run(gui::Options {
            data,
            prefs,
            config,
            lang_flag: common.lang,
            lang_var: env.lang_var.clone(),
            locale: env.locale.clone(),
            show_signal: None,
        });
        finish_window(lang, result)
    }
}

fn finish_window(lang: Lang, result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(detail) => {
            let t = Texts::new(lang);
            eprintln!("{}", t.tf("app.window.error", &[("detail", &detail)]));
            ExitCode::FAILURE
        }
    }
}

// ----------------------------------------------------------------- service

fn run_service_command(
    t: &Texts,
    action: ServiceAction,
    common: &Common,
    data: &DataDir,
) -> Result<(), Failure> {
    let lines = match action {
        ServiceAction::Install => {
            let joined = matches!(data.load_device(), Ok(Some(_)));
            service::install(t, common, joined)?
        }
        ServiceAction::Uninstall => service::uninstall(t)?,
        ServiceAction::Start => service::start(t)?,
        ServiceAction::Stop => service::stop(t)?,
        ServiceAction::Run => {
            service::dispatch(t)?;
            Vec::new()
        }
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// The service's data folder, once known (for the stop message).
static SERVICE_DATA: OnceLock<(DataDir, Lang)> = OnceLock::new();

/// The agent loop inside the service: like `run`, with its output in
/// `agent.log`. Returns true when it failed.
pub(crate) fn service_agent() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let common = match cli::parse(&args) {
        Ok(Command::Service { common, .. }) => common,
        _ => Common::default(),
    };
    let data = data_dir(&common);
    let lang = Env::read().lang(common.lang, &agent_language(&data));
    let _ = SERVICE_DATA.set((data.clone(), lang));
    let t = Texts::new(lang);
    data.append_log(&t.tf(
        "service.log.starting",
        &[("version", nexus_core::version())],
    ));
    match run_agent(&t, lang, &data, Output::Log(data.clone())) {
        Ok(()) => false,
        Err(detail) => {
            data.append_log(&t.tf("agent.error", &[("detail", &detail)]));
            true
        }
    }
}

/// Windows asked the service to stop.
pub(crate) fn service_stopping() {
    if let Some((data, lang)) = SERVICE_DATA.get() {
        data.append_log(&Texts::new(*lang).t("service.log.stopping"));
    }
}

// -------------------------------------------------------------------- join

fn run_join(t: &Texts, join: &Join) -> Result<(), Failure> {
    let data = data_dir(&join.common);
    print_data_dir(t, &data);
    let joined =
        join_device(t, join, &data, &mut |line| println!("{line}")).map_err(|e| match e {
            JoinError::Coord(e) => console::coord_error(t, &e),
            JoinError::Other(detail) => detail,
        })?;
    println!(
        "{}",
        t.tf(
            "agent.join.done",
            &[("name", &joined.0), ("ip", &joined.1.to_string())]
        )
    );
    println!("{}", t.t("agent.join.next"));
    Ok(())
}

/// Why [`join_device`] failed: the coordinator's answer (the installer
/// turns it into its own sentences), or a sentence.
pub(crate) enum JoinError {
    Coord(nexus_net::CoordError),
    Other(Failure),
}

/// `join`: registers this device with the invite and writes the data
/// folder (`device.toml` limited to this user, Administrators and
/// SYSTEM). Progress lines go to `say`. Shared by `join --code` and the
/// friend installer ([`install`]). Returns the name and virtual IP.
pub(crate) fn join_device(
    t: &Texts,
    join: &Join,
    data: &DataDir,
    say: &mut dyn FnMut(String),
) -> Result<(String, Ipv4Addr), JoinError> {
    let store = |e: store::StoreError| JoinError::Other(console::store_error(t, &e));
    if let Some(device) = data.load_device().map_err(store)? {
        return Err(JoinError::Other(t.tf(
            "agent.join.already",
            &[("ip", &device.virtual_ip.to_string())],
        )));
    }

    // The config first: it also proves the folder is writable before the
    // one-time invite is spent.
    let mut config = data.load_config().map_err(store)?.unwrap_or_default();
    let computer = std::env::var("COMPUTERNAME").ok();
    let name = cli::device_name(join.name.as_deref(), computer.as_deref());
    config.coordinator = join.coordinator.clone();
    config.coordinator_fingerprint = join.fingerprint.clone();
    config.device_name = name.clone();
    if let Some(port) = join.port {
        config.wireguard_port = port;
    }
    if let Some(advertise) = &join.advertise {
        config.advertised_endpoint = advertise.clone();
    }
    data.save_config(&config).map_err(store)?;

    say(t.tf(
        "agent.join.registering",
        &[("coordinator", &join.coordinator)],
    ));
    let client =
        CoordClient::new(&join.coordinator, &join.fingerprint).map_err(JoinError::Coord)?;
    let private_key = PrivateKey::generate();
    let registration = agent::join(
        &client,
        &Secret::new(join.invite.clone()),
        &private_key.public_key(),
        &name,
    )
    .map_err(JoinError::Coord)?;
    let identity = Identity {
        device_id: registration.device_id,
        virtual_ip: registration.virtual_ip,
        private_key,
        secret: registration.secret,
    };
    if let Some(warning) = data.save_device(&identity).map_err(store)? {
        say(t.tf(
            "agent.join.acl_warning",
            &[
                ("path", &data.device_path().display().to_string()),
                ("detail", &warning),
            ],
        ));
    }
    Ok((name, identity.virtual_ip))
}

/// Loads the config and the identity, or explains that `join` comes first.
fn load_joined(t: &Texts, data: &DataDir) -> Result<(Config, Identity), Failure> {
    let device = data
        .load_device()
        .map_err(|e| console::store_error(t, &e))?;
    let config = data
        .load_config()
        .map_err(|e| console::store_error(t, &e))?;
    match (config, device) {
        (Some(config), Some(device)) => Ok((config, device)),
        _ => Err(t.t("agent.not_joined")),
    }
}

// --------------------------------------------------------------- the agent

/// Where the running agent's sentences go: the console (`run`) or
/// `agent.log` (the service, which has no console).
#[derive(Clone)]
enum Output {
    Console,
    Log(DataDir),
}

impl Output {
    fn line(&self, line: &str) {
        match self {
            Output::Console => println!("{line}"),
            Output::Log(data) => data.append_log(line),
        }
    }
}

fn run_agent(t: &Texts, lang: Lang, data: &DataDir, out: Output) -> Result<(), Failure> {
    out.line(&banner(t));
    out.line(&t.tf(
        "agent.data_dir",
        &[("path", &data.path.display().to_string())],
    ));
    let (config, identity) = load_joined(t, data)?;
    let settings = AgentSettings::from_config(&config);
    out.line(&t.tf(
        "agent.run.starting",
        &[
            ("ip", &identity.virtual_ip.to_string()),
            ("coordinator", &settings.coordinator),
            ("port", &settings.wireguard_port.to_string()),
        ],
    ));

    let state = data.load_peers();
    let cached = state.known();
    let me = nexus_core::proto::DeviceRecord {
        device_id: identity.device_id,
        name: config.device_name.clone(),
        public_key: identity.private_key.public_key(),
        virtual_ip: identity.virtual_ip,
        role: nexus_core::device::Role::Owner,
        endpoint: None,
        endpoint_updated: None,
    };
    // Until the first sync the file service goes by the cached roles, and
    // only if no other user of this PC could have written them.
    let guard = files::acl::Guard::system();
    let cache_trusted = files::acl::disk::read_trusted(&data.peers_path(), &guard).is_ok();
    let first = file_peers(&me, None, if cache_trusted { &cached } else { &[] });
    if !cached.is_empty() {
        out.line(&t.tf("agent.run.cached", &[("count", &cached.len().to_string())]));
    }
    let names: HashMap<Ipv4Addr, String> = cached
        .iter()
        .map(|p| (p.virtual_ip, p.name.clone()))
        .collect();
    let tracker = Tracker::new(
        ThisDevice {
            device_id: identity.device_id,
            name: config.device_name.clone(),
            virtual_ip: identity.virtual_ip,
            role: None,
        },
        &settings.coordinator,
        &state.peers,
        unix_now(),
    );
    // A second client, only to learn the roles (owner, guest and its
    // ports) the agent does not keep; asked when the peers change.
    let roles = CoordClient::new(&settings.coordinator, &settings.fingerprint)
        .map_err(|e| console::coord_error(t, &e))?;
    let secret = identity.secret.clone();
    let agent = Agent::new(settings, identity, cached).map_err(|e| console::coord_error(t, &e))?;

    // The notices come from other threads: they get their own texts.
    let mut shared = Shared {
        texts: Texts::new(lang),
        names,
        state,
        tracker,
        roles: Some((roles, secret)),
        status_shared: false,
        data: data.clone(),
        config_path: data.config_path(),
        out,
        me,
        files: None,
        last_file_line: None,
    };
    shared.save_status();
    let shared = Arc::new(Mutex::new(shared));
    start_files(&shared, data, first);
    let notify: nexus_net::Notify = Arc::new(move |notice: Notice| {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.handle(notice);
    });
    nexus_net::run_agent(agent, notify).map_err(|e| console::tunnel_error(t, &e))
}

/// Who this device is to the file service, and who may call it.
fn file_peers(
    me: &nexus_core::proto::DeviceRecord,
    said: Option<&nexus_core::device::Role>,
    peers: &[nexus_net::KnownPeer],
) -> files::service::Message {
    let owner = files::service::is_owner(said, peers);
    files::service::Message::Peers {
        owner,
        callers: files::service::callers(me, owner, peers),
    }
}

/// Starts the file service's thread (P3-03). It opens its port once the
/// adapter is up, and never stops the agent.
fn start_files(shared: &Arc<Mutex<Shared>>, data: &DataDir, first: files::service::Message) {
    use files::service::Report;
    let weak = Arc::downgrade(shared);
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let options = files::service::Options::for_agent(data.path.clone(), s.me.virtual_ip);
    let sender = files::service::spawn(
        options,
        Arc::new(move |report| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
            match report {
                Report::State(state) => s.files_state(state),
                Report::Event(event) => s.files_event(&event),
            }
        }),
    );
    let _ = sender.send(first);
    s.files = Some(sender);
}

/// What the running agent's notices update: the output, `peers.json` and
/// `status.json`.
struct Shared {
    texts: Texts,
    names: HashMap<Ipv4Addr, String>,
    state: PeersFile,
    tracker: Tracker,
    roles: Option<(CoordClient, Secret)>,
    /// Whether every local user may read `status.json` yet.
    status_shared: bool,
    data: DataDir,
    config_path: PathBuf,
    out: Output,
    me: nexus_core::proto::DeviceRecord,
    /// To the file service's thread.
    files: Option<std::sync::mpsc::Sender<files::service::Message>>,
    /// The last line about a call, and when: a device that keeps trying
    /// does not fill the log.
    last_file_line: Option<(String, u64)>,
}

impl Shared {
    fn tell_files(&self, message: files::service::Message) {
        if let Some(files) = &self.files {
            let _ = files.send(message);
        }
    }

    fn files_state(&mut self, state: files::state::FilesState) {
        for line in files::service::state_lines(&self.texts, self.tracker.files(), &state) {
            self.out.line(&line);
        }
        self.tracker.set_files(state);
        self.save_status();
    }

    fn files_event(&mut self, event: &nexus_files::ServerEvent) {
        let Some(line) = files::service::event_line(&self.texts, event) else {
            return;
        };
        let now = unix_now();
        let repeated = self
            .last_file_line
            .as_ref()
            .is_some_and(|(last, at)| *last == line && now.saturating_sub(*at) < 60);
        if !repeated {
            self.out.line(&line);
            self.last_file_line = Some((line, now));
        }
    }

    fn handle(&mut self, notice: Notice) {
        let now = unix_now();
        match &notice {
            Notice::AdapterUp { .. } => self.tell_files(files::service::Message::AdapterUp),
            Notice::Agent(AgentEvent::PeersSynced(peers)) => {
                self.names = peers
                    .iter()
                    .map(|p| (p.virtual_ip, p.name.clone()))
                    .collect();
                self.state.synced(peers.clone(), now);
                self.save_peers();
                self.tracker.synced(peers, now);
                self.fetch_roles(now);
                self.tell_files(file_peers(&self.me, self.tracker.own_role(), peers));
                self.save_status();
            }
            Notice::Agent(AgentEvent::Server(server)) => {
                self.tracker.server(server);
                self.save_status();
            }
            Notice::Agent(AgentEvent::SyncFailed { .. }) => {
                self.tracker.sync_failed(now);
                self.save_status();
            }
            Notice::Status { peers, .. } => {
                self.state.handshakes(peers, now);
                self.save_peers();
                self.tracker.engine_status(peers, now);
                self.save_status();
            }
            _ => {}
        }
        for line in console::notice_lines(&self.texts, &notice, &self.names, &self.config_path) {
            self.out.line(&line);
        }
    }

    /// Asks the coordinator for the roles when some are missing or old.
    fn fetch_roles(&mut self, now: u64) {
        if !self.tracker.needs_roles(now) {
            return;
        }
        let Some((client, secret)) = &self.roles else {
            return;
        };
        self.tracker.roles_tried(now);
        if let Ok(answer) = client.peers(secret) {
            let roles = answer
                .peers
                .into_iter()
                .map(|p| (p.device.device_id, p.device.role))
                .collect();
            self.tracker.set_roles(answer.me.role, roles, now);
        }
    }

    fn save_peers(&self) {
        if let Err(e) = self.data.save_peers(&self.state) {
            self.out.line(&console::store_error(&self.texts, &e));
        }
    }

    fn save_status(&mut self) {
        let file = self.tracker.snapshot(unix_now());
        match self.data.save_status(file, !self.status_shared) {
            Ok(warning) => {
                // A failed grant is retried on the next write, quietly: the
                // window then simply sees no status.
                self.status_shared = warning.is_none();
            }
            Err(e) => self.out.line(&console::store_error(&self.texts, &e)),
        }
    }
}

fn run_status(t: &Texts, common: &Common) -> Result<(), Failure> {
    let data = data_dir(common);
    print_data_dir(t, &data);
    let device = data
        .load_device()
        .map_err(|e| console::store_error(t, &e))?;
    let config = data
        .load_config()
        .map_err(|e| console::store_error(t, &e))?;
    let peers = data.load_peers();
    for line in console::status_lines(t, config.as_ref(), device.as_ref(), &peers, unix_now()) {
        println!("{line}");
    }
    Ok(())
}
