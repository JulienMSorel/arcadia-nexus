//! Command line of `ArcadiaNexusCoord.exe`, parsed without I/O.
//!
//! ```text
//! ArcadiaNexusCoord.exe serve  [--listen 0.0.0.0:8443 | --port 8443] [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe invite --role owner [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe invite --role guest --device ID --ports 25565[,25566] [--device ID --ports ...] [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe devices [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe fingerprint [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe status [--check] [--port 8443] [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe duckdns set --domain NAME[,NAME2] --token TOKEN [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe duckdns clear|status [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe help | version
//! ```
//!
//! A guest invite names each owner device with `--device` and the ports the
//! guest may reach on it with the `--ports` right after it; repeat the pair
//! for more owner devices. Whether the ids exist and are owner devices is
//! checked against the database when the invite is created.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use nexus_core::device::{DeviceId, Role};

use crate::i18n::Lang;
use crate::{api, duckdns};

/// Default TCP port of the API.
pub const DEFAULT_PORT: u16 = 8443;
/// Folder under `%ProgramData%` (Windows).
pub const PROGRAM_DATA_SUBDIR: &[&str] = &["Arcadia Nexus", "Coordinator"];
/// Folder next to the executable when `%ProgramData%` is not set.
pub const EXE_SUBDIR: &str = "coordinator-data";
/// Database file name in the data folder.
pub const DB_FILE: &str = "coordinator.db";

/// Flags every command takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Common {
    pub data_dir: Option<PathBuf>,
    pub lang: Option<Lang>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Serve {
        common: Common,
        listen: SocketAddr,
    },
    /// A one-time invite; for a guest, `role` holds its ports per owner
    /// device.
    Invite {
        common: Common,
        role: Role,
    },
    /// Lists the registered devices (id, name, virtual IP, role, access).
    Devices {
        common: Common,
    },
    Fingerprint {
        common: Common,
    },
    /// DuckDNS name, public IP and the outside port checks; `check` runs
    /// the TCP check now (on `port`, else the configured one).
    Status {
        common: Common,
        check: bool,
        port: Option<u16>,
    },
    /// Saves the DuckDNS domains (labels) and token.
    DuckDnsSet {
        common: Common,
        domains: Vec<String>,
        token: SecretToken,
    },
    DuckDnsClear {
        common: Common,
    },
    DuckDnsStatus {
        common: Common,
    },
    Help,
    Version,
}

/// The DuckDNS token from the command line. `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(pub String);

impl std::fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretToken(<redacted>)")
    }
}

/// A command line mistake: an i18n key (`coord.cli.*`) and the offending
/// value, if any (`{value}` in the text).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoleKind {
    Owner,
    Guest,
}

fn parse_role(text: &str) -> Option<RoleKind> {
    match text {
        "owner" => Some(RoleKind::Owner),
        "guest" => Some(RoleKind::Guest),
        _ => None,
    }
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Command, CliError> {
    let Some((cmd, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    let mut cmd = cmd.as_str();
    let mut rest = rest;
    match cmd {
        "help" | "--help" | "-h" | "/?" => return Ok(Command::Help),
        "version" | "--version" | "-V" => return Ok(Command::Version),
        "serve" | "invite" | "devices" | "fingerprint" | "status" => {}
        "duckdns" => {
            let (sub, after) = rest
                .split_first()
                .ok_or_else(|| err("coord.cli.duckdns_action", ""))?;
            cmd = match sub.as_str() {
                "set" => "duckdns set",
                "clear" => "duckdns clear",
                "status" => "duckdns status",
                other => return Err(err("coord.cli.duckdns_action", other)),
            };
            rest = after;
        }
        other => return Err(err("coord.cli.unknown_command", other)),
    }

    let mut common = Common::default();
    let mut listen: Option<SocketAddr> = None;
    let mut port: Option<u16> = None;
    let mut role: Option<RoleKind> = None;
    // `--device` / `--ports` pairs, in order.
    let mut access: Vec<(DeviceId, Option<BTreeSet<u16>>)> = Vec::new();
    let mut check = false;
    let mut domains: Option<Vec<String>> = None;
    let mut token: Option<String> = None;

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg, None),
        };
        let allowed: &[&str] = match cmd {
            "serve" => &["--data-dir", "--lang", "--listen", "--port"],
            "invite" => &["--data-dir", "--lang", "--role", "--device", "--ports"],
            "status" => &["--data-dir", "--lang", "--check", "--port"],
            "duckdns set" => &["--data-dir", "--lang", "--domain", "--token"],
            _ => &["--data-dir", "--lang"],
        };
        if !allowed.contains(&flag) {
            // Never echo a token typed in the wrong place.
            let shown = if arg.starts_with("--token") {
                "--token"
            } else {
                arg
            };
            return Err(err("coord.cli.unknown_flag", shown));
        }
        // The only flag without a value.
        if flag == "--check" && inline.is_none() {
            check = true;
            i += 1;
            continue;
        }
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                rest.get(i)
                    .cloned()
                    .ok_or_else(|| err("coord.cli.missing_value", flag))?
            }
        };
        match flag {
            "--data-dir" => common.data_dir = Some(PathBuf::from(value)),
            "--lang" => {
                common.lang =
                    Some(Lang::parse(&value).ok_or_else(|| err("coord.cli.bad_lang", value))?)
            }
            "--listen" => {
                listen = Some(
                    value
                        .parse()
                        .map_err(|_| err("coord.cli.bad_listen", value))?,
                )
            }
            "--port" => {
                port = Some(
                    value
                        .parse()
                        .map_err(|_| err("coord.cli.bad_port", value))?,
                )
            }
            "--role" => {
                role = Some(parse_role(&value).ok_or_else(|| err("coord.cli.bad_role", value))?)
            }
            "--device" => {
                if let Some((prev, None)) = access.last() {
                    return Err(err("coord.cli.device_needs_ports", prev.to_string()));
                }
                let id: u64 = value
                    .trim()
                    .parse()
                    .map_err(|_| err("coord.cli.bad_device", &value))?;
                access.push((DeviceId(id), None));
            }
            "--domain" => {
                domains = Some(
                    duckdns::parse_domains(&value)
                        .ok_or_else(|| err("coord.cli.bad_domain", &value))?,
                )
            }
            "--token" => {
                // The value is a secret: never part of the error.
                token = Some(
                    duckdns::normalize_token(&value)
                        .ok_or_else(|| err("coord.cli.bad_token", ""))?,
                )
            }
            "--check" => return Err(err("coord.cli.unknown_flag", arg)),
            "--ports" => {
                let ports = api::parse_ports(&value)
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| err("coord.cli.bad_ports", &value))?;
                match access.last_mut() {
                    Some((_, slot @ None)) => *slot = Some(ports),
                    _ => return Err(err("coord.cli.ports_need_device", value)),
                }
            }
            _ => unreachable!("flag checked against the allowed list"),
        }
        i += 1;
    }

    match cmd {
        "serve" => {
            let listen = listen.unwrap_or_else(|| {
                SocketAddr::from((Ipv4Addr::UNSPECIFIED, port.unwrap_or(DEFAULT_PORT)))
            });
            Ok(Command::Serve { common, listen })
        }
        "invite" => {
            let role = match role.ok_or_else(|| err("coord.cli.missing_role", ""))? {
                RoleKind::Owner if !access.is_empty() => {
                    return Err(err("coord.cli.owner_no_ports", ""))
                }
                RoleKind::Owner => Role::Owner,
                RoleKind::Guest => guest_role(access)?,
            };
            Ok(Command::Invite { common, role })
        }
        "devices" => Ok(Command::Devices { common }),
        "status" => Ok(Command::Status {
            common,
            check,
            port,
        }),
        "duckdns set" => Ok(Command::DuckDnsSet {
            common,
            domains: domains.ok_or_else(|| err("coord.cli.missing_domain", ""))?,
            token: SecretToken(token.ok_or_else(|| err("coord.cli.missing_token", ""))?),
        }),
        "duckdns clear" => Ok(Command::DuckDnsClear { common }),
        "duckdns status" => Ok(Command::DuckDnsStatus { common }),
        _ => Ok(Command::Fingerprint { common }),
    }
}

/// The guest role from the `--device` / `--ports` pairs. The same device
/// twice merges its ports.
fn guest_role(access: Vec<(DeviceId, Option<BTreeSet<u16>>)>) -> Result<Role, CliError> {
    if access.is_empty() {
        return Err(err("coord.cli.guest_needs_device", ""));
    }
    let mut pairs = Vec::with_capacity(access.len());
    for (device, ports) in access {
        let ports = ports.ok_or_else(|| err("coord.cli.device_needs_ports", device.to_string()))?;
        pairs.push((device, ports));
    }
    let role = Role::guest(pairs);
    if let Role::Guest { access } = &role {
        if let Some(ports) = access.values().find(|p| p.len() > api::MAX_GUEST_PORTS) {
            return Err(err("coord.cli.bad_ports", api::ports_to_text(ports)));
        }
    }
    Ok(role)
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
/// `%ProgramData%\Arcadia Nexus\Coordinator`, else `coordinator-data` next
/// to the executable. Never the current folder, so a run from the repo does
/// not drop a database into it.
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

    fn role_of(s: &str) -> Role {
        match parse(&args(s)).unwrap() {
            Command::Invite { role, .. } => role,
            other => panic!("not an invite: {other:?}"),
        }
    }

    #[test]
    fn serve_defaults_and_overrides() {
        assert_eq!(
            parse(&args("serve")).unwrap(),
            Command::Serve {
                common: Common::default(),
                listen: "0.0.0.0:8443".parse().unwrap()
            }
        );
        let Command::Serve { listen, common } =
            parse(&args("serve --port 9000 --data-dir D:\\x --lang es")).unwrap()
        else {
            panic!()
        };
        assert_eq!(listen, "0.0.0.0:9000".parse().unwrap());
        assert_eq!(common.data_dir, Some(PathBuf::from("D:\\x")));
        assert_eq!(common.lang, Some(Lang::Es));
        let Command::Serve { listen, .. } = parse(&args("serve --listen=127.0.0.1:0")).unwrap()
        else {
            panic!()
        };
        assert_eq!(listen, "127.0.0.1:0".parse().unwrap());
    }

    #[test]
    fn owner_invites_take_no_ports() {
        assert_eq!(
            parse(&args("invite --role owner")).unwrap(),
            Command::Invite {
                common: Common::default(),
                role: Role::Owner,
            }
        );
        let key = |s: &str| parse(&args(s)).unwrap_err().key;
        assert_eq!(
            key("invite --role owner --ports 80"),
            "coord.cli.ports_need_device"
        );
        assert_eq!(
            key("invite --role owner --device 1 --ports 80"),
            "coord.cli.owner_no_ports"
        );
    }

    #[test]
    fn guest_invites_name_ports_per_owner_device() {
        assert_eq!(
            role_of("invite --role guest --device 1 --ports 25565,25566"),
            Role::guest([(DeviceId(1), [25565, 25566])])
        );
        assert_eq!(
            role_of("invite --device=1 --ports=25565 --role guest --device 2 --ports 8080"),
            Role::guest([(DeviceId(1), vec![25565]), (DeviceId(2), vec![8080])])
        );
        // The same device twice merges.
        assert_eq!(
            role_of("invite --role guest --device 1 --ports 25565 --device 1 --ports 25575"),
            Role::guest([(DeviceId(1), [25565, 25575])])
        );
    }

    #[test]
    fn guest_invite_mistakes() {
        let key = |s: &str| parse(&args(s)).unwrap_err().key;
        assert_eq!(key("invite"), "coord.cli.missing_role");
        assert_eq!(key("invite --role guest"), "coord.cli.guest_needs_device");
        assert_eq!(
            key("invite --role guest --ports 25565"),
            "coord.cli.ports_need_device"
        );
        assert_eq!(
            key("invite --role guest --device 1"),
            "coord.cli.device_needs_ports"
        );
        assert_eq!(
            key("invite --role guest --device 1 --device 2 --ports 80"),
            "coord.cli.device_needs_ports"
        );
        assert_eq!(
            key("invite --role guest --device 1 --ports 80 --ports 81"),
            "coord.cli.ports_need_device"
        );
        assert_eq!(
            key("invite --role guest --device pc --ports 80"),
            "coord.cli.bad_device"
        );
        assert_eq!(
            key("invite --role guest --device 1 --ports 0"),
            "coord.cli.bad_ports"
        );
        assert_eq!(
            key("invite --role guest --device 1 --ports ,"),
            "coord.cli.bad_ports"
        );
        let e = parse(&args("invite --role guest --device 7")).unwrap_err();
        assert_eq!(e.value, "7");
    }

    #[test]
    fn other_mistakes() {
        let key = |s: &str| parse(&args(s)).unwrap_err().key;
        assert_eq!(key("invite --role admin"), "coord.cli.bad_role");
        assert_eq!(key("invite --role"), "coord.cli.missing_value");
        assert_eq!(key("invite --port 1"), "coord.cli.unknown_flag");
        assert_eq!(key("serve --role owner"), "coord.cli.unknown_flag");
        assert_eq!(key("devices --device 1"), "coord.cli.unknown_flag");
        assert_eq!(key("serve --listen nowhere"), "coord.cli.bad_listen");
        assert_eq!(key("serve --port 70000"), "coord.cli.bad_port");
        assert_eq!(key("serve --lang fr"), "coord.cli.bad_lang");
        assert_eq!(key("launch"), "coord.cli.unknown_command");
    }

    #[test]
    fn help_version_devices_fingerprint() {
        assert_eq!(parse(&[]).unwrap(), Command::Help);
        assert_eq!(parse(&args("--help")).unwrap(), Command::Help);
        assert_eq!(parse(&args("version")).unwrap(), Command::Version);
        assert!(matches!(
            parse(&args("fingerprint")).unwrap(),
            Command::Fingerprint { .. }
        ));
        assert_eq!(
            parse(&args("devices --lang es")).unwrap(),
            Command::Devices {
                common: Common {
                    data_dir: None,
                    lang: Some(Lang::Es)
                }
            }
        );
    }

    const TOKEN: &str = "00000000-0000-0000-0000-000000000000";

    #[test]
    fn duckdns_commands() {
        assert_eq!(
            parse(&args(&format!(
                "duckdns set --domain Example.duckdns.org,other --token {TOKEN}"
            )))
            .unwrap(),
            Command::DuckDnsSet {
                common: Common::default(),
                domains: vec!["example".into(), "other".into()],
                token: SecretToken(TOKEN.into()),
            }
        );
        assert!(matches!(
            parse(&args("duckdns clear --lang es")).unwrap(),
            Command::DuckDnsClear { .. }
        ));
        assert!(matches!(
            parse(&args("duckdns status")).unwrap(),
            Command::DuckDnsStatus { .. }
        ));
        let key = |s: &str| parse(&args(s)).unwrap_err().key;
        assert_eq!(key("duckdns"), "coord.cli.duckdns_action");
        assert_eq!(key("duckdns update"), "coord.cli.duckdns_action");
        assert_eq!(
            key(&format!("duckdns set --token {TOKEN}")),
            "coord.cli.missing_domain"
        );
        assert_eq!(
            key("duckdns set --domain example"),
            "coord.cli.missing_token"
        );
        assert_eq!(
            key(&format!("duckdns set --domain a.b --token {TOKEN}")),
            "coord.cli.bad_domain"
        );
        assert_eq!(key("duckdns clear --domain x"), "coord.cli.unknown_flag");
    }

    #[test]
    fn tokens_never_show_up_in_errors_or_debug() {
        let bad = parse(&args(
            "duckdns set --domain example --token my-secret-value",
        ))
        .unwrap_err();
        assert_eq!(bad.key, "coord.cli.bad_token");
        assert!(!bad.value.contains("my-secret"));
        let misplaced = parse(&args(&format!("status --token={TOKEN}"))).unwrap_err();
        assert_eq!(misplaced.value, "--token");
        let cmd = parse(&args(&format!(
            "duckdns set --domain example --token {TOKEN}"
        )))
        .unwrap();
        assert!(!format!("{cmd:?}").contains(TOKEN));
    }

    #[test]
    fn status_command() {
        assert_eq!(
            parse(&args("status")).unwrap(),
            Command::Status {
                common: Common::default(),
                check: false,
                port: None
            }
        );
        assert_eq!(
            parse(&args("status --check --port 9443 --lang es")).unwrap(),
            Command::Status {
                common: Common {
                    data_dir: None,
                    lang: Some(Lang::Es)
                },
                check: true,
                port: Some(9443)
            }
        );
        assert_eq!(
            parse(&args("status --listen 1.2.3.4:1")).unwrap_err().key,
            "coord.cli.unknown_flag"
        );
    }

    #[test]
    fn lang_flag_is_found_anywhere() {
        assert_eq!(lang_flag(&args("bogus --lang es")), Some(Lang::Es));
        assert_eq!(lang_flag(&args("serve --lang=en")), Some(Lang::En));
        assert_eq!(lang_flag(&args("serve")), None);
    }

    #[test]
    fn data_dir_prefers_program_data() {
        assert_eq!(
            default_data_dir(
                Some(Path::new("C:\\ProgramData")),
                Some(Path::new("D:\\bin"))
            ),
            Path::new("C:\\ProgramData")
                .join("Arcadia Nexus")
                .join("Coordinator")
        );
        assert_eq!(
            default_data_dir(None, Some(Path::new("/opt/nexus"))),
            Path::new("/opt/nexus").join("coordinator-data")
        );
    }
}
