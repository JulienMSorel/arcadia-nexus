//! Command line of `ArcadiaNexus.exe`, parsed without I/O.
//!
//! ```text
//! ArcadiaNexus.exe [window] [--data-dir DIR] [--lang en|es]
//! ArcadiaNexus.exe service install|uninstall|start|stop [--data-dir DIR] [--lang en|es]
//! ArcadiaNexus.exe join --code nexus1:... [--coordinator HOST:8443]
//!                       [--name NAME] [--advertise HOST:PORT] [--port 41641]
//!                       [--data-dir DIR] [--lang en|es]
//! ArcadiaNexus.exe join --coordinator HOST:8443 --fingerprint SHA256 --invite TOKEN
//!                       [...same options]
//! ```
//!
//! `--code` is the one line `ArcadiaNexusCoord.exe invite` prints
//! ([`nexus_core::invite`]); it carries the same three values as the older
//! `--coordinator/--fingerprint/--invite` form, which still works. With
//! `--code`, `--coordinator` only overrides the address (the PC that runs
//! the coordinator joins through `127.0.0.1:8443`); `--fingerprint` and
//! `--invite` are refused.
//!
//! ```text
//! ArcadiaNexus.exe run    [--data-dir DIR] [--lang en|es]
//! ArcadiaNexus.exe status [--data-dir DIR] [--lang en|es]
//! ArcadiaNexus.exe help | version
//! ```

use std::path::{Path, PathBuf};

use nexus_core::invite::{InviteCode, InviteCodeError};
use nexus_net::coord_client::{normalize_fingerprint, split_host_port};

use crate::i18n::Lang;

/// Folder under `%ProgramData%` (Windows).
pub const PROGRAM_DATA_SUBDIR: &[&str] = &["Arcadia Nexus", "Agent"];
/// Folder next to the executable when `%ProgramData%` is not set.
pub const EXE_SUBDIR: &str = "agent-data";
/// Longest device name the coordinator accepts.
pub const MAX_NAME_CHARS: usize = 64;

/// Flags every command takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Common {
    pub data_dir: Option<PathBuf>,
    pub lang: Option<Lang>,
}

/// What `join` needs. The invite is a one-time secret: `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct Join {
    pub common: Common,
    /// `host:port` of the coordinator.
    pub coordinator: String,
    /// Normalised SHA-256 fingerprint (`AB:CD:...`).
    pub fingerprint: String,
    pub invite: String,
    pub name: Option<String>,
    /// `host:port` other devices should use (the PC with the coordinator).
    pub advertise: Option<String>,
    pub port: Option<u16>,
}

impl std::fmt::Debug for Join {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Join")
            .field("common", &self.common)
            .field("coordinator", &self.coordinator)
            .field("fingerprint", &self.fingerprint)
            .field("invite", &"<redacted>")
            .field("name", &self.name)
            .field("advertise", &self.advertise)
            .field("port", &self.port)
            .finish()
    }
}

/// What to do with the Windows service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceAction {
    Install,
    Uninstall,
    Start,
    Stop,
    /// Windows starting the service (the service's own command line).
    Run,
}

impl ServiceAction {
    pub fn parse(text: &str) -> Option<ServiceAction> {
        match text {
            "install" => Some(ServiceAction::Install),
            "uninstall" => Some(ServiceAction::Uninstall),
            "start" => Some(ServiceAction::Start),
            "stop" => Some(ServiceAction::Stop),
            "run" => Some(ServiceAction::Run),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// The window (also with no arguments at all).
    Window {
        common: Common,
    },
    Join(Join),
    Run {
        common: Common,
    },
    Status {
        common: Common,
    },
    Service {
        action: ServiceAction,
        common: Common,
    },
    Help,
    Version,
}

/// A command line mistake: an i18n key (`agent.cli.*`) and the offending
/// value (`{value}` in the text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub key: &'static str,
    pub value: String,
}

fn err(key: &'static str, value: impl Into<String>) -> CliError {
    CliError {
        key,
        value: value.into(),
    }
}

/// Parses the arguments after the program name. Options take their value
/// as the next argument or after `=` (`--port=41641`).
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let Some((first, mut rest)) = args.split_first() else {
        return Ok(Command::Window {
            common: Common::default(),
        });
    };
    let mut cmd = first.as_str();
    let mut action = None;
    match cmd {
        "help" | "--help" | "-h" | "/?" => return Ok(Command::Help),
        "version" | "--version" | "-V" => return Ok(Command::Version),
        "join" | "run" | "status" | "window" => {}
        "service" => {
            let Some((what, after)) = rest.split_first() else {
                return Err(err("service.cli.missing_action", ""));
            };
            if what.starts_with("--") {
                return Err(err("service.cli.missing_action", ""));
            }
            action = Some(
                ServiceAction::parse(what).ok_or_else(|| err("service.cli.bad_action", what))?,
            );
            rest = after;
        }
        // `ArcadiaNexus.exe --lang es` opens the window too.
        flag if flag.starts_with("--") => {
            cmd = "window";
            rest = args;
        }
        other => return Err(err("agent.cli.unknown_command", other)),
    }
    let join_flags = [
        "--code",
        "--coordinator",
        "--fingerprint",
        "--invite",
        "--name",
        "--advertise",
        "--port",
    ];

    let mut common = Common::default();
    let mut values: Vec<(&str, String)> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg, None),
        };
        let known = matches!(flag, "--data-dir" | "--lang")
            || (cmd == "join" && join_flags.contains(&flag));
        if !known {
            return Err(err("agent.cli.unknown_flag", arg));
        }
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                rest.get(i)
                    .cloned()
                    .ok_or_else(|| err("agent.cli.missing_value", flag))?
            }
        };
        match flag {
            "--data-dir" => common.data_dir = Some(PathBuf::from(value)),
            "--lang" => {
                common.lang =
                    Some(Lang::parse(&value).ok_or_else(|| err("agent.cli.bad_lang", &value))?)
            }
            _ => values.push((join_flags.iter().find(|f| **f == flag).unwrap(), value)),
        }
        i += 1;
    }

    match (cmd, action) {
        ("run", _) => Ok(Command::Run { common }),
        ("status", _) => Ok(Command::Status { common }),
        ("window", _) => Ok(Command::Window { common }),
        (_, Some(action)) => Ok(Command::Service { action, common }),
        _ => parse_join(common, &values),
    }
}

fn parse_join(common: Common, values: &[(&str, String)]) -> Result<Command, CliError> {
    let get = |flag: &str| {
        values
            .iter()
            .rev()
            .find(|(f, _)| *f == flag)
            .map(|(_, v)| v.trim().to_string())
    };
    let need = |flag: &'static str| get(flag).ok_or_else(|| err("agent.cli.missing_flag", flag));

    // With `--code`, `--coordinator` may still override the address (the
    // PC that runs the coordinator joins through 127.0.0.1:8443); the
    // fingerprint and the token come only from the code.
    let secrets_given = get("--fingerprint").is_some() || get("--invite").is_some();
    let (coordinator, fingerprint, invite) = match get("--code") {
        Some(_) if secrets_given => return Err(err("agent.cli.code_or_parts", "")),
        Some(code) => {
            let code = InviteCode::parse(&code).map_err(code_error)?;
            (
                get("--coordinator").unwrap_or_else(|| code.coordinator()),
                code.fingerprint_text(),
                code.token_text(),
            )
        }
        None if !secrets_given && get("--coordinator").is_none() => {
            return Err(err("agent.cli.missing_flag", "--code"))
        }
        None => (
            need("--coordinator")?,
            need("--fingerprint")?,
            need("--invite")?,
        ),
    };

    let (host, port) = split_host_port(&coordinator)
        .ok_or_else(|| err("agent.cli.bad_coordinator", &coordinator))?;
    let coordinator = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let fingerprint = normalize_fingerprint(&fingerprint)
        .ok_or_else(|| err("agent.cli.bad_fingerprint", &fingerprint))?;
    if invite.is_empty() || invite.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err("agent.cli.bad_invite", ""));
    }
    let name = get("--name");
    if let Some(name) = &name {
        if !valid_name(name) {
            return Err(err("agent.cli.bad_name", name));
        }
    }
    let advertise = get("--advertise");
    if let Some(a) = &advertise {
        if split_host_port(a).is_none() {
            return Err(err("agent.cli.bad_advertise", a));
        }
    }
    let port = match get("--port") {
        None => None,
        Some(p) => Some(
            p.parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| err("agent.cli.bad_port", &p))?,
        ),
    };
    Ok(Command::Join(Join {
        common,
        coordinator,
        fingerprint,
        invite,
        name,
        advertise,
        port,
    }))
}

/// Why a pasted `--code` is unusable. The value stays empty: the code is a
/// one-time secret and is never echoed.
fn code_error(e: InviteCodeError) -> CliError {
    let key = match e {
        InviteCodeError::Empty | InviteCodeError::NotACode => "agent.cli.code_not_a_code",
        InviteCodeError::UnsupportedVersion(_) => "agent.cli.code_version",
        InviteCodeError::TooShort => "agent.cli.code_short",
        InviteCodeError::TooLong => "agent.cli.code_long",
        InviteCodeError::BadCharacter
        | InviteCodeError::Damaged
        | InviteCodeError::BadAddress
        | InviteCodeError::BadFingerprint
        | InviteCodeError::BadToken => "agent.cli.code_damaged",
    };
    err(key, "")
}

/// A device name the coordinator accepts: 1 to 64 characters after
/// trimming, no control characters.
pub fn valid_name(name: &str) -> bool {
    let name = name.trim();
    let chars = name.chars().count();
    chars > 0 && chars <= MAX_NAME_CHARS && !name.chars().any(char::is_control)
}

/// The name to register: `--name`, else the computer name, else "Device".
pub fn device_name(flag: Option<&str>, computer_name: Option<&str>) -> String {
    flag.map(str::trim)
        .or(computer_name.map(str::trim).filter(|n| valid_name(n)))
        .unwrap_or("Device")
        .to_string()
}

/// The `--lang` value anywhere in `args`, so even a parse error can be
/// shown in the language asked for.
pub fn lang_flag(args: &[String]) -> Option<Lang> {
    args.iter().enumerate().find_map(|(i, a)| {
        if let Some(v) = a.strip_prefix("--lang=") {
            Lang::parse(v)
        } else if a == "--lang" {
            args.get(i + 1).and_then(|v| Lang::parse(v))
        } else {
            None
        }
    })
}

/// Where data lives when `--data-dir` is not given:
/// `%ProgramData%\Arcadia Nexus\Agent`, else `agent-data` next to the
/// executable. Never the current folder, so a run from the repo does not
/// drop keys into it.
pub fn default_data_dir(program_data: Option<&Path>, exe_dir: Option<&Path>) -> PathBuf {
    match (program_data, exe_dir) {
        (Some(pd), _) => PROGRAM_DATA_SUBDIR
            .iter()
            .fold(pd.to_path_buf(), |p, s| p.join(s)),
        (None, Some(dir)) => dir.join(EXE_SUBDIR),
        (None, None) => PathBuf::from(EXE_SUBDIR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    const FP: &str = "abababababababababababababababababababababababababababababababab";
    const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn join_args(extra: &str) -> Vec<String> {
        args(&format!(
            "join --coordinator example.duckdns.org:8443 --fingerprint {FP} --invite {TOKEN} {extra}"
        ))
    }

    #[test]
    fn no_arguments_open_the_window() {
        assert_eq!(
            parse(&[]),
            Ok(Command::Window {
                common: Common::default()
            })
        );
        assert_eq!(
            parse(&args("window --data-dir D:\\n --lang es")),
            Ok(Command::Window {
                common: Common {
                    data_dir: Some(PathBuf::from("D:\\n")),
                    lang: Some(Lang::Es)
                }
            })
        );
        assert_eq!(
            parse(&args("--lang en")),
            Ok(Command::Window {
                common: Common {
                    data_dir: None,
                    lang: Some(Lang::En)
                }
            })
        );
        assert_eq!(
            parse(&args("window --invite x")),
            Err(err("agent.cli.unknown_flag", "--invite"))
        );
    }

    #[test]
    fn service_commands() {
        for (word, action) in [
            ("install", ServiceAction::Install),
            ("uninstall", ServiceAction::Uninstall),
            ("start", ServiceAction::Start),
            ("stop", ServiceAction::Stop),
            ("run", ServiceAction::Run),
        ] {
            assert_eq!(
                parse(&args(&format!("service {word}"))),
                Ok(Command::Service {
                    action,
                    common: Common::default()
                })
            );
        }
        assert_eq!(
            parse(&args("service install --data-dir D:\\agent --lang=es")),
            Ok(Command::Service {
                action: ServiceAction::Install,
                common: Common {
                    data_dir: Some(PathBuf::from("D:\\agent")),
                    lang: Some(Lang::Es)
                }
            })
        );
        assert_eq!(
            parse(&args("service")),
            Err(err("service.cli.missing_action", ""))
        );
        assert_eq!(
            parse(&args("service --lang es")),
            Err(err("service.cli.missing_action", ""))
        );
        assert_eq!(
            parse(&args("service restart")),
            Err(err("service.cli.bad_action", "restart"))
        );
        assert_eq!(
            parse(&args("service start --name x")),
            Err(err("agent.cli.unknown_flag", "--name"))
        );
    }

    #[test]
    fn help_version_and_unknown() {
        assert_eq!(parse(&args("--help")), Ok(Command::Help));
        assert_eq!(parse(&args("version")), Ok(Command::Version));
        assert_eq!(
            parse(&args("serve")),
            Err(err("agent.cli.unknown_command", "serve"))
        );
    }

    #[test]
    fn run_and_status_take_data_dir_and_lang() {
        assert_eq!(
            parse(&args("run")),
            Ok(Command::Run {
                common: Common::default()
            })
        );
        assert_eq!(
            parse(&args("status --data-dir D:\\nexus --lang=es")),
            Ok(Command::Status {
                common: Common {
                    data_dir: Some(PathBuf::from("D:\\nexus")),
                    lang: Some(Lang::Es)
                }
            })
        );
        assert_eq!(
            parse(&args("run --invite x")),
            Err(err("agent.cli.unknown_flag", "--invite"))
        );
        assert_eq!(
            parse(&args("run --data-dir")),
            Err(err("agent.cli.missing_value", "--data-dir"))
        );
        assert_eq!(
            parse(&args("run --lang fr")),
            Err(err("agent.cli.bad_lang", "fr"))
        );
    }

    #[test]
    fn join_with_every_option() {
        let Ok(Command::Join(j)) = parse(&join_args(
            "--name Laptop --advertise example.duckdns.org:41641 --port 51820 --lang en",
        )) else {
            panic!("not a join");
        };
        assert_eq!(j.coordinator, "example.duckdns.org:8443");
        assert_eq!(j.fingerprint, vec!["AB"; 32].join(":"));
        assert_eq!(j.invite, TOKEN);
        assert_eq!(j.name.as_deref(), Some("Laptop"));
        assert_eq!(j.advertise.as_deref(), Some("example.duckdns.org:41641"));
        assert_eq!(j.port, Some(51820));
        assert_eq!(j.common.lang, Some(Lang::En));
        assert!(!format!("{j:?}").contains(TOKEN), "invite is hidden");
    }

    #[test]
    fn join_needs_coordinator_fingerprint_and_invite() {
        assert_eq!(
            parse(&args("join --invite x")),
            Err(err("agent.cli.missing_flag", "--coordinator"))
        );
        assert_eq!(
            parse(&args("join --coordinator h:8443 --invite x")),
            Err(err("agent.cli.missing_flag", "--fingerprint"))
        );
        assert_eq!(
            parse(&args(&format!(
                "join --coordinator h:8443 --fingerprint {FP}"
            ))),
            Err(err("agent.cli.missing_flag", "--invite"))
        );
    }

    #[test]
    fn join_rejects_bad_values() {
        let bad = |extra: &str| parse(&join_args(extra)).unwrap_err().key;
        assert_eq!(bad("--port 0"), "agent.cli.bad_port");
        assert_eq!(bad("--port 70000"), "agent.cli.bad_port");
        assert_eq!(
            bad("--advertise example.duckdns.org"),
            "agent.cli.bad_advertise"
        );
        assert_eq!(
            bad(&format!("--name {}", "x".repeat(65))),
            "agent.cli.bad_name"
        );
        assert_eq!(bad("--mtu 1400"), "agent.cli.unknown_flag");
        assert_eq!(
            parse(&args(&format!(
                "join --coordinator example.duckdns.org --fingerprint {FP} --invite {TOKEN}"
            ))),
            Err(err("agent.cli.bad_coordinator", "example.duckdns.org"))
        );
        assert_eq!(
            parse(&args(&format!(
                "join --coordinator h:8443 --fingerprint AB:CD --invite {TOKEN}"
            ))),
            Err(err("agent.cli.bad_fingerprint", "AB:CD"))
        );
    }

    #[test]
    fn fingerprint_with_colons_and_ipv6_coordinator() {
        let fp = vec!["ab"; 32].join(":");
        let Ok(Command::Join(j)) = parse(&args(&format!(
            "join --coordinator=[2001:db8::1]:8443 --fingerprint={fp} --invite={TOKEN}"
        ))) else {
            panic!("not a join");
        };
        assert_eq!(j.coordinator, "[2001:db8::1]:8443");
        assert_eq!(j.fingerprint, vec!["AB"; 32].join(":"));
    }

    /// The code `ArcadiaNexusCoord.exe invite` would print for these values.
    fn code() -> String {
        InviteCode::new("Example.DuckDNS.org:8443", FP, TOKEN)
            .unwrap()
            .encode()
    }

    #[test]
    fn join_with_a_code() {
        let code = code();
        assert!(code.starts_with("nexus1:"));
        let Ok(Command::Join(j)) = parse(&args(&format!(
            "join --code {code} --name Laptop --port 51820"
        ))) else {
            panic!("not a join");
        };
        assert_eq!(j.coordinator, "example.duckdns.org:8443");
        assert_eq!(j.fingerprint, vec!["AB"; 32].join(":"));
        assert_eq!(j.invite, TOKEN);
        assert_eq!(j.name.as_deref(), Some("Laptop"));
        assert_eq!(j.port, Some(51820));
        let shown = format!("{j:?}");
        assert!(!shown.contains(TOKEN) && !shown.contains(&code), "{shown}");

        // `--code=...`, quotes and spaces around it from a chat message.
        let inline = parse(&[
            "join".to_string(),
            format!("--code=\u{201c} {code} \u{201d}"),
        ]);
        assert_eq!(inline, parse(&args(&format!("join --code {code}"))));
        let Ok(Command::Join(j)) = inline else {
            panic!("not a join");
        };
        assert_eq!(j.invite, TOKEN);

        // An IPv6 coordinator comes out in brackets, as the old form gives it.
        let v6 = InviteCode::new("[2001:db8::1]:8443", FP, TOKEN)
            .unwrap()
            .encode();
        let Ok(Command::Join(j)) = parse(&args(&format!("join --code {v6}"))) else {
            panic!("not a join");
        };
        assert_eq!(j.coordinator, "[2001:db8::1]:8443");
    }

    #[test]
    fn join_refuses_bad_codes_without_echoing_them() {
        let code = code();
        let bad = |text: &str| parse(&["join".into(), "--code".into(), text.into()]);
        let refused = |text: &str, key: &'static str| {
            assert_eq!(bad(text), Err(err(key, "")), "{text}");
        };
        refused("", "agent.cli.code_not_a_code");
        refused(TOKEN, "agent.cli.code_not_a_code");
        refused("https://example.duckdns.org", "agent.cli.code_not_a_code");
        refused(
            &code.replace("nexus1:", "nexus2:"),
            "agent.cli.code_version",
        );
        refused(&code[..code.len() - 10], "agent.cli.code_short");
        refused(&format!("{code}AAAA"), "agent.cli.code_long");
        let last = code.chars().last().unwrap();
        let other = if last == 'A' { 'B' } else { 'A' };
        refused(
            &format!("{}{other}", &code[..code.len() - 1]),
            "agent.cli.code_damaged",
        );
        refused(&format!("{code}!"), "agent.cli.code_damaged");
        assert_eq!(
            parse(&args("join --code")),
            Err(err("agent.cli.missing_value", "--code"))
        );
    }

    #[test]
    fn join_takes_a_code_or_the_three_parts() {
        let code = code();
        for part in [&format!("--fingerprint {FP}"), &format!("--invite {TOKEN}")] {
            assert_eq!(
                parse(&args(&format!("join --code {code} {part}"))),
                Err(err("agent.cli.code_or_parts", "")),
                "{part}"
            );
        }
        // Only the address may be overridden: the PC with the coordinator
        // joins through 127.0.0.1.
        let Ok(Command::Join(j)) = parse(&args(&format!(
            "join --code {code} --coordinator 127.0.0.1:8443 --advertise example.duckdns.org:41641"
        ))) else {
            panic!("not a join");
        };
        assert_eq!(j.coordinator, "127.0.0.1:8443");
        assert_eq!(j.fingerprint, vec!["AB"; 32].join(":"));
        assert_eq!(j.invite, TOKEN);
        assert_eq!(
            parse(&args(&format!("join --code {code} --coordinator nope"))),
            Err(err("agent.cli.bad_coordinator", "nope"))
        );
        assert_eq!(
            parse(&args("join --name Laptop")),
            Err(err("agent.cli.missing_flag", "--code"))
        );
        assert_eq!(
            parse(&args("join")),
            Err(err("agent.cli.missing_flag", "--code"))
        );
        // `--code` is a join option only.
        assert_eq!(
            parse(&args(&format!("status --code {code}")))
                .unwrap_err()
                .key,
            "agent.cli.unknown_flag"
        );
    }

    #[test]
    fn device_names() {
        assert_eq!(device_name(Some(" Laptop "), Some("DESKTOP-1")), "Laptop");
        assert_eq!(device_name(None, Some("DESKTOP-1")), "DESKTOP-1");
        assert_eq!(device_name(None, Some("  ")), "Device");
        assert_eq!(device_name(None, None), "Device");
        assert!(valid_name("PC de Greg"));
        assert!(!valid_name("a\tb"));
    }

    #[test]
    fn lang_flag_is_found_anywhere() {
        assert_eq!(lang_flag(&args("join --bogus --lang es")), Some(Lang::Es));
        assert_eq!(lang_flag(&args("run --lang=en")), Some(Lang::En));
        assert_eq!(lang_flag(&args("run")), None);
    }

    #[test]
    fn data_dir_defaults() {
        assert_eq!(
            default_data_dir(Some(Path::new("C:\\ProgramData")), None),
            Path::new("C:\\ProgramData")
                .join("Arcadia Nexus")
                .join("Agent")
        );
        assert_eq!(
            default_data_dir(None, Some(Path::new("D:\\apps"))),
            Path::new("D:\\apps").join("agent-data")
        );
        assert_eq!(default_data_dir(None, None), PathBuf::from("agent-data"));
    }
}
