//! Command line of `ArcadiaNexusCoord.exe`, parsed without I/O.
//!
//! ```text
//! ArcadiaNexusCoord.exe serve  [--listen 0.0.0.0:8443 | --port 8443] [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe invite --role owner [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe invite --role guest --device ID --ports 25565[,25566] [--device ID --ports ...] [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe devices [--data-dir DIR] [--lang en|es]
//! ArcadiaNexusCoord.exe fingerprint [--data-dir DIR] [--lang en|es]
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

use crate::api;
use crate::i18n::Lang;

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
    Help,
    Version,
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
    let cmd = cmd.as_str();
    match cmd {
        "help" | "--help" | "-h" | "/?" => return Ok(Command::Help),
        "version" | "--version" | "-V" => return Ok(Command::Version),
        "serve" | "invite" | "devices" | "fingerprint" => {}
        other => return Err(err("coord.cli.unknown_command", other)),
    }

    let mut common = Common::default();
    let mut listen: Option<SocketAddr> = None;
    let mut port: Option<u16> = None;
    let mut role: Option<RoleKind> = None;
    // `--device` / `--ports` pairs, in order.
    let mut access: Vec<(DeviceId, Option<BTreeSet<u16>>)> = Vec::new();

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
            _ => &["--data-dir", "--lang"],
        };
        if !allowed.contains(&flag) {
            return Err(err("coord.cli.unknown_flag", arg));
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
