//! `ArcadiaNexusCoord.exe`: the coordinator API server and its admin
//! commands. See `cli.rs` for the command line.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use nexus_coord::cli::{self, Command, Common};
use nexus_coord::i18n::{self, Texts};
use nexus_coord::relay::RelayLog;
use nexus_coord::store::{Store, StoreError};
use nexus_coord::{console, server, tls};
use nexus_core::device::Role;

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
        Command::Fingerprint { common } => {
            let t = texts(common.lang);
            open_tls(&t, &data_dir(common))
                .map(|_| ())
                .map_err(|e| (t, e))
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

fn run_invite(t: &Texts, common: &Common, role: &Role) -> Result<(), BoxError> {
    let dir = data_dir(common);
    open_tls(t, &dir)?;
    let store = Store::open(&dir.join(cli::DB_FILE))?;
    let devices = store.devices()?;
    let token = match store.create_invite(role) {
        Ok(token) => token,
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
    // The token alone on its own line, easy to copy.
    println!("{token}");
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

/// Runs the API and the relay; relay events are printed with `log_texts`.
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
    let listener = std::net::TcpListener::bind(listen)?;
    let addr = listener.local_addr()?;
    println!(
        "{}",
        t.tf("coord.serve.listening", &[("addr", &addr.to_string())])
    );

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
        server::serve_with_log(listener, store, &material, handle, log)?.await
    })?;
    Ok(())
}
