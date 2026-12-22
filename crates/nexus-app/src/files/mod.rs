//! Shared folders on this device (P3-03): which folders this PC shares,
//! who may change that, and the file service inside the agent.
//!
//! The service runs as SYSTEM, so `shares.toml` decides what of this whole
//! PC the other devices can read. The rules that follow from it:
//!
//! - Only an administrator changes the list. The window starts
//!   `ArcadiaNexus.exe shares add|set|remove|repair` elevated ([`helper`],
//!   one Windows prompt per change); there is no pipe or port to ask the
//!   service for a change.
//! - The agent data folder and `shares.toml` are owned by Administrators
//!   and only they and SYSTEM may write them ([`acl`]). The helper and the
//!   service read the list only if that holds, whoever made the file.
//! - [`policy`] says which folders may be shared at all. The helper
//!   checks it before writing and the service checks it again, all the
//!   time, on what it loads.
//!
//! [`list`] reads and writes the list with those checks; [`service`] runs
//! the server of `nexus-files` with it; [`firewall`] is the Windows
//! Firewall rule the service needs; [`state`] is its block in
//! `status.json`; [`system`] holds the Win32 lookups; [`view`], [`worker`]
//! and [`picker`] belong to the "This computer shares" screen
//! (`crate::gui::files`).

pub mod acl;
pub mod explorer;
pub mod firewall;
pub mod helper;
pub mod list;
#[cfg(windows)]
pub mod picker;
pub mod policy;
pub mod service;
pub mod state;
pub mod system;
pub mod view;
pub mod worker;
