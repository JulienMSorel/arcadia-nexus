//! `ArcadiaNexusCoord.exe`: the coordinator API server and its admin
//! commands. See `cli.rs` for the command line.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use nexus_coord::cli::{self, Command, Common, SecretToken};
use nexus_coord::fetch::HttpFetch;
use nexus_coord::i18n::{self, Texts};
use nexus_coord::outside::{self, DuckDnsRecord, TcpRecord, UdpRecord};
use nexus_coord::relay::RelayLog;
use nexus_coord::settings::{self, AddressError, AddressSource, DuckDns};
use nexus_coord::store::{Store, StoreError};
use nexus_coord::updater::{self, Updater};
use nexus_coord::{console, duckdns, server, tls};
use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::invite::InviteCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_lang = std::env::var("ARCADIA_NEXUS_LANG").ok();
    let locale = sys_locale::get_locale();
    let texts = |flag| Texts::new(i18n::pick(flag, env_lang.as_deref(), locale.as_deref()));

    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            let t = texts(cli::lang_flag(&args));
            eprintln!("{}", t.tf(e.key, &[("value", &e.value)]));
            eprintln!();
            eprintln!("{}", t.t("coord.usage"));
            return ExitCode::from(2);
        }
    };

    let result = match &command {
        Command::Help => {
            let t = texts(cli::lang_flag(&args));
            println!("{}", banner(&t));
            println!("{}", t.t("coord.usage"));
            Ok(())
        }
        Command::Version => {
            println!("{}", nexus_core::version());
            Ok(())
        }
        Command::Serve { common, listen } => {
            let t = texts(common.lang);
            run_serve(&t, texts(common.lang), common, *listen).map_err(|e| (t, e))
        }
        Command::Invite { common, role } => {
            let t = texts(common.lang);
            run_invite(&t, common, role).map_err(|e| (t, e))
        }
        Command::Devices { common } => {
            let t = texts(common.lang);
            run_devices(&t, common).map_err(|e| (t, e))
        }
        Command::Invites { common } => {
            let t = texts(common.lang);
            run_invites(&t, common).map_err(|e| (t, e))
        }
        Command::InviteRevoke { common, id } => {
            let t = texts(common.lang);
            run_invite_revoke(&t, common, *id).map_err(|e| (t, e))
        }
        Command::DeviceRemove { common, id } => {
            let t = texts(common.lang);
            run_device_remove(&t, common, *id).map_err(|e| (t, e))
        }
        Command::DeviceAccess { common, id, access } => {
            let t = texts(common.lang);
            run_device_access(&t, common, *id, access).map_err(|e| (t, e))
        }
        Command::AddressShow { common } => {
            let t = texts(common.lang);
            run_address_show(&t, common).map_err(|e| (t, e))
        }
        Command::AddressSet { common, address } => {
            let t = texts(common.lang);
            run_address_set(&t, common, Some(address)).map_err(|e| (t, e))
        }
        Command::AddressClear { common } => {
            let t = texts(common.lang);
            run_address_set(&t, common, None).map_err(|e| (t, e))
        }
        Command::Fingerprint { common } => {
            let t = texts(common.lang);
            open_tls(&t, &data_dir(common))
                .map(|_| ())
                .map_err(|e| (t, e))
        }
        Command::Status {
            common,
            check,
            port,
        } => {
            let t = texts(common.lang);
            run_status(&t, common, *check, *port).map_err(|e| (t, e))
        }
        Command::DuckDnsSet {
            common,
            domains,
            token,
        } => {
            let t = texts(common.lang);
            run_duckdns_set(&t, common, domains, token).map_err(|e| (t, e))
        }
        Command::DuckDnsClear { common } => {
            let t = texts(common.lang);
            run_duckdns_clear(&t, common).map_err(|e| (t, e))
        }
        Command::DuckDnsStatus { common } => {
            let t = texts(common.lang);
            run_duckdns_status(&t, common).map_err(|e| (t, e))
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err((t, e)) => {
            eprintln!("{}", t.tf("coord.error", &[("detail", &e.to_string())]));
            ExitCode::FAILURE
        }
    }
}

type BoxError = Box<dyn std::error::Error>;

fn banner(t: &Texts) -> String {
    t.tf("coord.banner", &[("version", nexus_core::version())])
}

fn data_dir(common: &Common) -> PathBuf {
    common.data_dir.clone().unwrap_or_else(|| {
        let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        cli::default_data_dir(program_data.as_deref(), exe_dir.as_deref())
    })
}

/// Loads or creates the certificate and prints the data folder and the
/// fingerprint devices pin.
fn open_tls(t: &Texts, dir: &Path) -> Result<tls::TlsMaterial, BoxError> {
    let material = tls::load_or_create(dir)?;
    println!(
        "{}",
        t.tf("coord.data_dir", &[("path", &dir.display().to_string())])
    );
    if material.created {
        println!("{}", t.t("coord.tls.created"));
    }
    println!(
        "{}",
        t.tf(
            "coord.tls.fingerprint",
            &[("fingerprint", &material.fingerprint)]
        )
    );
    Ok(material)
}

/// The address invite codes carry, or why there is none (as the error
/// text, with how to fix it).
fn invite_address(t: &Texts, dir: &Path) -> Result<(String, AddressSource), BoxError> {
    match settings::load_invite_address(dir, cli::DEFAULT_PORT)? {
        Ok(found) => Ok(found),
        Err(AddressError::NotSet) => Err(t.t("coord.address.not_set").into()),
        Err(AddressError::Invalid(value)) => {
            Err(t.tf("coord.address.invalid", &[("value", &value)]).into())
        }
    }
}

fn run_invite(t: &Texts, common: &Common, role: &Role) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let material = open_tls(t, &dir)?;
    // Before the invite exists: no address, no code, no invite.
    let (address, _) = invite_address(t, &dir)?;
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let devices = store.devices()?;
    let now = unix_now();
    let created = match store.new_invite(role, now) {
        Ok(created) => created,
        Err(StoreError::UnknownDevice(id)) => {
            return Err(t
                .tf("coord.invite.unknown_device", &[("id", &id.to_string())])
                .into())
        }
        Err(StoreError::NotAnOwner(id)) => {
            let name = devices
                .iter()
                .find(|d| d.device_id == id)
                .map_or("?", |d| d.name.as_str());
            return Err(t
                .tf(
                    "coord.invite.not_owner",
                    &[("id", &id.to_string()), ("name", name)],
                )
                .into());
        }
        Err(e) => return Err(e.into()),
    };
    let code = InviteCode::new(&address, &material.fingerprint, &created.token)?.encode();
    println!();
    match role {
        Role::Owner => println!("{}", t.t("coord.invite.created_owner")),
        Role::Guest { access } => {
            for line in console::guest_invite_lines(t, access, &devices) {
                println!("{line}");
            }
            println!("{}", t.t("coord.invite.created_guest"));
        }
    }
    // The code alone on its own line, easy to copy.
    println!();
    println!("{code}");
    println!();
    println!(
        "{}",
        console::invite_expiry_line(t, created.expires_at, now)
    );
    println!(
        "{}",
        t.tf(
            "coord.invite.details",
            &[("id", &created.id.to_string()), ("address", &address)]
        )
    );
    println!("{}", t.t("coord.invite.join_hint"));
    Ok(())
}

fn run_invites(t: &Texts, common: &Common) -> Result<(), BoxError> {
    let dir = data_dir(common);
    println!(
        "{}",
        t.tf("coord.data_dir", &[("path", &dir.display().to_string())])
    );
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let now = unix_now();
    println!();
    println!(
        "{}",
        console::invites_table(t, &store.invites(now)?, &store.devices()?, now)
    );
    Ok(())
}

fn run_invite_revoke(t: &Texts, common: &Common, id: u64) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let id_text = id.to_string();
    match store.revoke_invite(id, unix_now()) {
        Ok(()) => {
            println!("{}", t.tf("coord.invites.revoked", &[("id", &id_text)]));
            Ok(())
        }
        Err(StoreError::InviteNotFound(_)) => {
            Err(t.tf("coord.invites.not_found", &[("id", &id_text)]).into())
        }
        Err(StoreError::InviteUsed) => Err(t
            .tf("coord.invites.already_used", &[("id", &id_text)])
            .into()),
        Err(e) => Err(e.into()),
    }
}

fn run_device_remove(t: &Texts, common: &Common, id: DeviceId) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let id_text = id.to_string();
    match store.remove_device(id, None) {
        Ok(device) => {
            println!(
                "{}",
                t.tf(
                    "coord.devices.removed",
                    &[("name", &device.name), ("id", &id_text)]
                )
            );
            println!("{}", t.t("coord.devices.removed_relay"));
            Ok(())
        }
        Err(StoreError::DeviceNotFound(_)) => {
            Err(t.tf("coord.devices.not_found", &[("id", &id_text)]).into())
        }
        Err(StoreError::LastOwner) => {
            Err(t.tf("coord.devices.last_owner", &[("id", &id_text)]).into())
        }
        Err(e) => Err(e.into()),
    }
}

fn run_device_access(
    t: &Texts,
    common: &Common,
    id: DeviceId,
    access: &GuestAccess,
) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let devices = store.devices()?;
    let name_of = |id: DeviceId| {
        devices
            .iter()
            .find(|d| d.device_id == id)
            .map_or_else(|| "?".to_string(), |d| d.name.clone())
    };
    match store.set_guest_access(id, access) {
        Ok(guest) => {
            for line in console::access_changed_lines(t, &guest, &devices) {
                println!("{line}");
            }
            Ok(())
        }
        Err(StoreError::DeviceNotFound(_)) => Err(t
            .tf("coord.devices.not_found", &[("id", &id.to_string())])
            .into()),
        Err(StoreError::NotAGuest(_)) => Err(t
            .tf(
                "coord.devices.not_a_guest",
                &[("id", &id.to_string()), ("name", &name_of(id))],
            )
            .into()),
        Err(StoreError::UnknownDevice(other)) => Err(t
            .tf("coord.invite.unknown_device", &[("id", &other.to_string())])
            .into()),
        Err(StoreError::NotAnOwner(other)) => Err(t
            .tf(
                "coord.invite.not_owner",
                &[("id", &other.to_string()), ("name", &name_of(other))],
            )
            .into()),
        Err(e) => Err(e.into()),
    }
}

fn run_address_show(t: &Texts, common: &Common) -> Result<(), BoxError> {
    let dir = data_dir(common);
    match settings::load_invite_address(&dir, cli::DEFAULT_PORT)? {
        Ok((address, source)) => {
            let key = match source {
                AddressSource::Configured => "coord.address.current_set",
                AddressSource::DuckDns => "coord.address.current_duckdns",
            };
            println!("{}", t.tf(key, &[("address", &address)]));
            Ok(())
        }
        // Not set yet is a state, not a failure.
        Err(AddressError::NotSet) => {
            println!("{}", t.t("coord.address.not_set"));
            Ok(())
        }
        Err(AddressError::Invalid(value)) => {
            Err(t.tf("coord.address.invalid", &[("value", &value)]).into())
        }
    }
}

/// `address set` (`Some`) or `address clear` (`None`).
fn run_address_set(t: &Texts, common: &Common, address: Option<&String>) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let mut s = settings::load_settings(&dir)?.settings;
    s.public_address = address.cloned().unwrap_or_default();
    settings::save_settings(&dir, &s)?;
    let file = dir.join(settings::SETTINGS_FILE).display().to_string();
    match address {
        Some(address) => {
            let port = address.rsplit_once(':').map_or("", |(_, p)| p);
            println!(
                "{}",
                t.tf(
                    "coord.address.saved",
                    &[("address", address), ("port", port), ("path", &file)]
                )
            );
        }
        None => {
            println!("{}", t.tf("coord.address.cleared", &[("path", &file)]));
            match settings::load_invite_address(&dir, cli::DEFAULT_PORT)? {
                Ok((address, _)) => println!(
                    "{}",
                    t.tf("coord.address.current_duckdns", &[("address", &address)])
                ),
                Err(_) => println!("{}", t.t("coord.address.not_set")),
            }
        }
    }
    Ok(())
}

fn run_devices(t: &Texts, common: &Common) -> Result<(), BoxError> {
    let dir = data_dir(common);
    println!(
        "{}",
        t.tf("coord.data_dir", &[("path", &dir.display().to_string())])
    );
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    println!();
    println!("{}", console::devices_table(t, &store.devices()?));
    Ok(())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The `/v1/server` answer from the database, as `status` shows it.
fn stored_status(
    store: &Store,
    s: &settings::Settings,
    listen_port: u16,
) -> Result<nexus_core::proto::server::ServerStatus, BoxError> {
    let duck = store.server_record::<DuckDnsRecord>(outside::KEY_DUCKDNS)?;
    let tcp = store.server_record::<TcpRecord>(outside::KEY_TCP)?;
    let udp = store.server_record::<UdpRecord>(outside::KEY_UDP)?;
    Ok(outside::server_status(
        duck.as_ref(),
        tcp.as_ref(),
        udp.as_ref(),
        s.tcp_port_for(listen_port),
        s.udp_port,
        unix_now(),
    ))
}

/// `status [--check]`: DuckDNS name, public IP, TCP and UDP from outside.
fn run_status(t: &Texts, common: &Common, check: bool, port: Option<u16>) -> Result<(), BoxError> {
    let dir = data_dir(common);
    println!(
        "{}",
        t.tf("coord.data_dir", &[("path", &dir.display().to_string())])
    );
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let s = settings::load_settings(&dir)?.settings;
    let listen_port = port.unwrap_or(cli::DEFAULT_PORT);
    let configured = match settings::load_duckdns(&dir) {
        Ok(d) => d.map(|d| d.name()),
        Err(e) => {
            println!(
                "{}",
                t.tf("coord.outside.settings", &[("detail", &e.to_string())])
            );
            None
        }
    };
    println!();
    if check {
        let tcp_port = s.tcp_port_for(listen_port);
        let local = std::net::SocketAddr::from(([127, 0, 0, 1], tcp_port));
        if std::net::TcpStream::connect_timeout(&local, Duration::from_secs(2)).is_err() {
            println!(
                "{}",
                t.tf(
                    "coord.check.not_listening",
                    &[("port", &tcp_port.to_string())]
                )
            );
        } else {
            println!(
                "{}",
                t.tf("coord.check.checking", &[("port", &tcp_port.to_string())])
            );
            let now = unix_now();
            if let Err(e) = updater::check_port(&store, &HttpFetch::new(), &s, tcp_port, None, now)
            {
                println!("{}", console::check_error_text(t, &e, now));
            }
        }
        println!();
    }
    let status = stored_status(&store, &s, listen_port)?;
    for line in console::status_lines(
        t,
        configured.as_deref(),
        s.port_check_enabled,
        &status,
        unix_now(),
    ) {
        println!("{line}");
    }
    Ok(())
}

fn run_duckdns_set(
    t: &Texts,
    common: &Common,
    domains: &[String],
    token: &SecretToken,
) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let d = DuckDns {
        domains: domains.to_vec(),
        token: token.0.clone(),
    };
    let warning = settings::save_duckdns(&dir, &d)?;
    println!(
        "{}",
        t.tf(
            "coord.duckdns.saved",
            &[
                ("name", &d.name()),
                ("token", &duckdns::redact_token(&d.token))
            ]
        )
    );
    let file = dir.join(settings::DUCKDNS_FILE).display().to_string();
    println!("{}", t.tf("coord.duckdns.file", &[("path", &file)]));
    if let Some(w) = warning {
        println!("{}", t.tf("coord.duckdns.lock_warning", &[("detail", &w)]));
    }
    println!("{}", t.t("coord.duckdns.picked_up"));
    Ok(())
}

fn run_duckdns_clear(t: &Texts, common: &Common) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let removed = settings::clear_duckdns(&dir)?;
    // Forget the last result too, so `status` and the app stop showing it.
    if dir.join(cli::DB_FILE).exists() {
        Store::open(&dir.join(cli::DB_FILE))?.clear_server_record(outside::KEY_DUCKDNS)?;
    }
    let file = dir.join(settings::DUCKDNS_FILE).display().to_string();
    if removed {
        println!("{}", t.tf("coord.duckdns.cleared", &[("path", &file)]));
    } else {
        println!("{}", t.t("coord.duckdns.nothing"));
    }
    Ok(())
}

fn run_duckdns_status(t: &Texts, common: &Common) -> Result<(), BoxError> {
    let dir = data_dir(common);
    let Some(d) = settings::load_duckdns(&dir)? else {
        println!("{}", t.t("coord.duckdns.none"));
        return Ok(());
    };
    let full: Vec<String> = d.domains.iter().map(|x| duckdns::full_name(x)).collect();
    println!(
        "{}",
        t.tf("coord.duckdns.domains", &[("domains", &full.join(", "))])
    );
    println!(
        "{}",
        t.tf(
            "coord.duckdns.token",
            &[("token", &duckdns::redact_token(&d.token))]
        )
    );
    let file = dir.join(settings::DUCKDNS_FILE).display().to_string();
    println!("{}", t.tf("coord.duckdns.file", &[("path", &file)]));
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let s = settings::load_settings(&dir)?.settings;
    let status = stored_status(&store, &s, cli::DEFAULT_PORT)?;
    println!(
        "{}",
        console::duckdns_line(t, Some(&d.name()), &status, unix_now())
    );
    Ok(())
}

/// Runs the API and the relay; relay events and the DuckDNS / port-check
/// lines are printed with `log_texts`.
fn run_serve(
    t: &Texts,
    log_texts: Texts,
    common: &Common,
    listen: std::net::SocketAddr,
) -> Result<(), BoxError> {
    println!("{}", banner(t));
    let dir = data_dir(common);
    let material = open_tls(t, &dir)?;
    let store = Arc::new(Store::open(&dir.join(cli::DB_FILE))?);
    let loaded = settings::load_and_upgrade_settings(&dir)?;
    println!(
        "{}",
        t.tf(
            "coord.serve.settings",
            &[(
                "path",
                &dir.join(settings::SETTINGS_FILE).display().to_string()
            )]
        )
    );
    let listener = std::net::TcpListener::bind(listen)?;
    let addr = listener.local_addr()?;
    println!(
        "{}",
        t.tf("coord.serve.listening", &[("addr", &addr.to_string())])
    );
    let ports = server::OutsidePorts {
        tcp: loaded.settings.tcp_port_for(addr.port()),
        udp: loaded.settings.udp_port,
    };

    // DuckDNS updater and outside port check, on their own thread.
    let log_texts = Arc::new(log_texts);
    let updater = Updater::new(
        dir.clone(),
        store.clone(),
        Arc::new(HttpFetch::new()),
        addr.port(),
        loaded.settings,
    );
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (texts, stop) = (log_texts.clone(), stop.clone());
        std::thread::spawn(move || {
            updater.run(
                |event| println!("{}", console::outside_line(&texts, &event, unix_now())),
                &stop,
            )
        });
    }

    let invite_dir = dir.clone();
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let handle = axum_server::Handle::new();
        let stop = handle.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                stop.graceful_shutdown(Some(Duration::from_secs(5)));
            }
        });
        let log: RelayLog =
            Arc::new(move |event| println!("{}", console::relay_line(&log_texts, &event)));
        let address = server::InviteAddress::DataDir(invite_dir);
        server::serve_with_options(listener, store, &material, handle, log, ports, address)?.await
    })?;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}
