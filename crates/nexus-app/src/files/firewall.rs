//! The Windows Firewall rule of the file service.
//!
//! Windows blocks incoming TCP by default on every profile, and shows its
//! "allow access" question only to programs on a desktop, never to a
//! service: without a rule, no other device reaches TCP 41642. (The app
//! needs no other inbound rule: WireGuard sends first from its UDP port,
//! and Windows lets the answers in.)
//!
//! The rule is as narrow as it can be: this program, incoming TCP 41642,
//! to and from the virtual range only, so the port stays closed on the
//! home network even if something listened there. It applies to every
//! profile because Windows puts the virtual adapter in "Public" or not in
//! any. `service install` adds it and `service uninstall` removes it, both
//! already elevated; an update of an installed copy adds it too
//! (`crate::install`). On a guest device it is harmless: nothing listens.

use std::path::{Path, PathBuf};

use nexus_core::files::DEFAULT_PORT;

/// The rule's name in Windows Firewall.
pub const RULE_NAME: &str = "Arcadia Nexus file service";

/// The virtual IPs (`nexus_core::vip`).
pub const VIRTUAL_NET: &str = "100.64.0.0/16";

/// `netsh.exe` by its full path: an elevated process must not take one
/// from the current folder or `PATH`.
pub fn netsh(system_root: &Path) -> PathBuf {
    system_root.join("System32").join("netsh.exe")
}

fn args(verb: &str, rest: &[String]) -> Vec<String> {
    ["advfirewall", "firewall", verb, "rule"]
        .iter()
        .map(|s| s.to_string())
        .chain([format!("name={RULE_NAME}")])
        .chain(rest.iter().cloned())
        .collect()
}

/// `netsh` arguments that add the rule for `exe`.
pub fn add_args(exe: &Path) -> Vec<String> {
    args(
        "add",
        &[
            "dir=in".into(),
            "action=allow".into(),
            "profile=any".into(),
            "protocol=TCP".into(),
            format!("localport={DEFAULT_PORT}"),
            format!("localip={VIRTUAL_NET}"),
            format!("remoteip={VIRTUAL_NET}"),
            format!("program={}", exe.display()),
        ],
    )
}

/// `netsh` arguments that remove every rule with this name.
pub fn remove_args() -> Vec<String> {
    args("delete", &[])
}

/// `netsh` arguments that succeed only when the rule is there.
pub fn show_args() -> Vec<String> {
    args("show", &[])
}

fn run(args: &[String]) -> std::io::Result<std::process::Output> {
    let root = super::system::windows_dir().unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let mut c = std::process::Command::new(netsh(&root));
    c.args(args).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.output()
}

/// Adds the rule for `exe`, replacing an older one (the exe may have
/// moved). Needs administrator rights.
pub fn allow(exe: &Path) -> Result<(), String> {
    let _ = run(&remove_args());
    let out = run(&add_args(exe)).map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(if text.is_empty() {
            format!("netsh: {}", out.status)
        } else {
            text
        })
    }
}

/// Removes the rule, if any.
pub fn remove() {
    let _ = run(&remove_args());
}

/// Whether the rule is there; `None` when `netsh` could not be asked.
pub fn present() -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    run(&show_args()).ok().map(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_is_narrow() {
        let exe = Path::new("C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe");
        assert_eq!(
            add_args(exe),
            [
                "advfirewall",
                "firewall",
                "add",
                "rule",
                "name=Arcadia Nexus file service",
                "dir=in",
                "action=allow",
                "profile=any",
                "protocol=TCP",
                "localport=41642",
                "localip=100.64.0.0/16",
                "remoteip=100.64.0.0/16",
                "program=C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe",
            ]
        );
        assert_eq!(remove_args()[2], "delete");
        assert_eq!(remove_args().last().unwrap(), &format!("name={RULE_NAME}"));
        assert_eq!(
            netsh(Path::new("C:\\Windows")),
            PathBuf::from("C:\\Windows\\System32\\netsh.exe")
        );
    }
}
