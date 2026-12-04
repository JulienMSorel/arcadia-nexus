//! `ArcadiaNexus.exe`: the device app. Headless for now (P1-04): `join`
//! a network with an invite, `run` the agent (virtual adapter + tunnels
//! kept in sync with the coordinator), `status`. The window, tray icon and
//! service come in P1-07.
//!
//! Pure modules: [`cli`], [`i18n`], [`console`], and the text side of
//! [`store`]. This file is the I/O glue.

mod cli;
mod console;
mod i18n;
mod store;

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use nexus_core::config::Config;
use nexus_core::identity::PrivateKey;
use nexus_net::{agent, Agent, AgentEvent, AgentSettings, CoordClient, Identity, Notice, Secret};

use crate::cli::{Command, Common, Join};
use crate::i18n::{Lang, Texts};
use crate::store::{unix_now, DataDir, PeersFile};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_lang = std::env::var("ARCADIA_NEXUS_LANG").ok();
    let locale = sys_locale::get_locale();
    let lang = |flag: Option<Lang>| i18n::pick(flag, env_lang.as_deref(), locale.as_deref());
    let texts = |flag: Option<Lang>| Texts::new(lang(flag));

    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            let t = texts(cli::lang_flag(&args));
            eprintln!("{}", t.tf(e.key, &[("value", &e.value)]));
            eprintln!();
            eprintln!("{}", t.t("agent.usage"));
            return ExitCode::from(2);
        }
    };

    let (t, result) = match &command {
        Command::Help => {
            let t = texts(cli::lang_flag(&args));
            println!("{}", banner(&t));
            println!("{}", t.t("agent.usage"));
            return ExitCode::SUCCESS;
        }
        Command::Version => {
            println!("{}", nexus_core::version());
            return ExitCode::SUCCESS;
        }
        Command::Join(join) => {
            let t = texts(join.common.lang);
            let r = run_join(&t, join);
            (t, r)
        }
        Command::Run { common } => {
            let t = texts(common.lang);
            let r = run_agent(&t, lang(common.lang), common);
            (t, r)
        }
        Command::Status { common } => {
            let t = texts(common.lang);
            let r = run_status(&t, common);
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

fn banner(t: &Texts) -> String {
    t.tf("agent.banner", &[("version", nexus_core::version())])
}

fn data_dir(common: &Common) -> DataDir {
    DataDir::new(common.data_dir.clone().unwrap_or_else(|| {
        let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        cli::default_data_dir(program_data.as_deref(), exe_dir.as_deref())
    }))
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

fn run_join(t: &Texts, join: &Join) -> Result<(), Failure> {
    let data = data_dir(&join.common);
    print_data_dir(t, &data);
    if let Some(device) = data
        .load_device()
        .map_err(|e| console::store_error(t, &e))?
    {
        return Err(t.tf(
            "agent.join.already",
            &[("ip", &device.virtual_ip.to_string())],
        ));
    }

    // The config first: it also proves the folder is writable before the
    // one-time invite is spent.
    let mut config = data
        .load_config()
        .map_err(|e| console::store_error(t, &e))?
        .unwrap_or_default();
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
    data.save_config(&config)
        .map_err(|e| console::store_error(t, &e))?;

    println!(
        "{}",
        t.tf(
            "agent.join.registering",
            &[("coordinator", &join.coordinator)]
        )
    );
    let client = CoordClient::new(&join.coordinator, &join.fingerprint)
        .map_err(|e| console::coord_error(t, &e))?;
    let private_key = PrivateKey::generate();
    let registration = agent::join(
        &client,
        &Secret::new(join.invite.clone()),
        &private_key.public_key(),
        &name,
    )
    .map_err(|e| console::coord_error(t, &e))?;
    let identity = Identity {
        device_id: registration.device_id,
        virtual_ip: registration.virtual_ip,
        private_key,
        secret: registration.secret,
    };
    if let Some(warning) = data
        .save_device(&identity)
        .map_err(|e| console::store_error(t, &e))?
    {
        eprintln!(
            "{}",
            t.tf(
                "agent.join.acl_warning",
                &[
                    ("path", &data.device_path().display().to_string()),
                    ("detail", &warning)
                ]
            )
        );
    }
    println!(
        "{}",
        t.tf(
            "agent.join.done",
            &[("name", &name), ("ip", &identity.virtual_ip.to_string())]
        )
    );
    println!("{}", t.t("agent.join.next"));
    Ok(())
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

fn run_agent(t: &Texts, lang: Lang, common: &Common) -> Result<(), Failure> {
    println!("{}", banner(t));
    let data = data_dir(common);
    print_data_dir(t, &data);
    let (config, identity) = load_joined(t, &data)?;
    let settings = AgentSettings::from_config(&config);
    println!(
        "{}",
        t.tf(
            "agent.run.starting",
            &[
                ("ip", &identity.virtual_ip.to_string()),
                ("coordinator", &settings.coordinator),
                ("port", &settings.wireguard_port.to_string()),
            ]
        )
    );

    let state = data.load_peers();
    let cached = state.known();
    if !cached.is_empty() {
        println!(
            "{}",
            t.tf("agent.run.cached", &[("count", &cached.len().to_string())])
        );
    }
    let names: HashMap<Ipv4Addr, String> = cached
        .iter()
        .map(|p| (p.virtual_ip, p.name.clone()))
        .collect();
    let agent = Agent::new(settings, identity, cached).map_err(|e| console::coord_error(t, &e))?;

    // The notices come from other threads: they get their own texts.
    let shared = Arc::new(Mutex::new(Shared {
        texts: Texts::new(lang),
        names,
        state,
        data: data.clone(),
        config_path: data.config_path(),
    }));
    let notify: nexus_net::Notify = Arc::new(move |notice: Notice| {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.handle(notice);
    });
    nexus_net::run_agent(agent, notify).map_err(|e| console::tunnel_error(t, &e))
}

/// What the running agent's notices update: the console and `peers.json`.
struct Shared {
    texts: Texts,
    names: HashMap<Ipv4Addr, String>,
    state: PeersFile,
    data: DataDir,
    config_path: PathBuf,
}

impl Shared {
    fn handle(&mut self, notice: Notice) {
        match &notice {
            Notice::Agent(AgentEvent::PeersSynced(peers)) => {
                self.names = peers
                    .iter()
                    .map(|p| (p.virtual_ip, p.name.clone()))
                    .collect();
                self.state.synced(peers.clone(), unix_now());
                self.save();
            }
            Notice::Status { peers, .. } => {
                self.state.handshakes(peers, unix_now());
                self.save();
            }
            _ => {}
        }
        for line in console::notice_lines(&self.texts, &notice, &self.names, &self.config_path) {
            println!("{line}");
        }
    }

    fn save(&self) {
        if let Err(e) = self.data.save_peers(&self.state) {
            eprintln!("{}", console::store_error(&self.texts, &e));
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
