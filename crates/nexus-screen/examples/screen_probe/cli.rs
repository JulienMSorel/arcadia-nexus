//! The command line (pure).

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

impl Lang {
    /// Spanish when Windows says so, English otherwise.
    #[cfg(windows)]
    pub fn from_system() -> Lang {
        Lang::from_langid(crate::win::system::ui_language())
    }

    #[cfg(not(windows))]
    pub fn from_system() -> Lang {
        Lang::En
    }

    /// The low 10 bits of a Windows language id are the language; 0x0A is
    /// Spanish.
    pub fn from_langid(id: u16) -> Lang {
        if id & 0x3ff == 0x0a {
            Lang::Es
        } else {
            Lang::En
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// The whole guided test (administrator).
    Run,
    /// Only capture and encoding on the normal desktop, as this user:
    /// no service, no input, no pictures.
    Local,
    /// Removes whatever an interrupted test left behind (administrator).
    Clean,
    Help,
    /// Started by Windows: the temporary service.
    Service {
        folder: PathBuf,
        parent: u32,
    },
    /// Started by the temporary service: the helper.
    Helper {
        folder: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cli {
    pub command: Command,
    pub lang: Option<Lang>,
}

/// Parses the arguments; the error is the argument it did not understand.
pub fn parse(args: &[String]) -> Result<Cli, String> {
    let mut words: Vec<&str> = Vec::new();
    let mut lang = None;
    let mut folder = None;
    let mut parent = None;
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        match arg {
            "--lang" => {
                lang = Some(match it.next() {
                    Some("en") => Lang::En,
                    Some("es") => Lang::Es,
                    other => return Err(format!("--lang {}", other.unwrap_or(""))),
                })
            }
            "--folder" => folder = Some(PathBuf::from(it.next().ok_or("--folder")?)),
            "--parent" => {
                let text = it.next().unwrap_or("");
                parent = Some(text.parse().map_err(|_| format!("--parent {text}"))?);
            }
            "-h" | "--help" => words.push("help"),
            other => words.push(other),
        }
    }
    let command = match words.as_slice() {
        [] | ["run"] => Command::Run,
        ["local"] => Command::Local,
        ["clean"] => Command::Clean,
        ["help"] => Command::Help,
        ["service"] => Command::Service {
            folder: folder.take().ok_or("service")?,
            parent: parent.take().ok_or("service")?,
        },
        ["helper"] => Command::Helper {
            folder: folder.take().ok_or("helper")?,
        },
        other => return Err(other.join(" ")),
    };
    if folder.is_some() {
        return Err("--folder".into());
    }
    if parent.is_some() {
        return Err("--parent".into());
    }
    Ok(Cli { command, lang })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: &str) -> Result<Cli, String> {
        parse(
            &line
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn commands() {
        assert_eq!(p("").unwrap().command, Command::Run);
        assert_eq!(p("run").unwrap().command, Command::Run);
        assert_eq!(p("local --lang es").unwrap().command, Command::Local);
        assert_eq!(p("--lang es local").unwrap().lang, Some(Lang::Es));
        assert_eq!(p("clean").unwrap().command, Command::Clean);
        assert_eq!(p("--help").unwrap().command, Command::Help);
        assert_eq!(
            p("service --folder F --parent 42").unwrap().command,
            Command::Service {
                folder: "F".into(),
                parent: 42
            }
        );
        assert_eq!(
            p("helper --folder F").unwrap().command,
            Command::Helper { folder: "F".into() }
        );
    }

    #[test]
    fn mistakes_name_the_argument() {
        assert_eq!(p("clena").unwrap_err(), "clena");
        assert_eq!(p("run now").unwrap_err(), "run now");
        assert_eq!(p("--lang fr").unwrap_err(), "--lang fr");
        assert_eq!(p("service --folder F").unwrap_err(), "service");
        assert_eq!(
            p("service --folder F --parent x").unwrap_err(),
            "--parent x"
        );
        assert_eq!(p("run --folder F").unwrap_err(), "--folder");
        assert_eq!(p("helper").unwrap_err(), "helper");
    }

    #[test]
    fn language_of_windows() {
        assert_eq!(Lang::from_langid(0x080a), Lang::Es); // es-MX
        assert_eq!(Lang::from_langid(0x0c0a), Lang::Es); // es-ES
        assert_eq!(Lang::from_langid(0x0409), Lang::En);
        assert_eq!(Lang::from_langid(0x0416), Lang::En); // pt-BR
    }
}
