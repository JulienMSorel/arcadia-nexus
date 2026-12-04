//! Arcadia Nexus coordinator (`ArcadiaNexusCoord.exe`): introduces devices
//! to each other over an HTTPS API and stores only public keys, virtual
//! IPs, endpoints and permissions (never user data).
//!
//! Wire types, roles and who-sees-whom come from `nexus-core`
//! ([`nexus_core::proto`], [`nexus_core::device`],
//! [`nexus_core::permissions`]). Pure modules here: [`api`] (request
//! checks), [`token`], [`cli`], [`console`] (what admin commands print),
//! [`i18n`]. I/O: [`store`] (SQLite), [`tls`], [`server`] (API), [`relay`]
//! (forwards encrypted WireGuard datagrams between devices that cannot
//! reach each other directly; never sees user data).

pub mod api;
pub mod cli;
pub mod console;
pub mod i18n;
pub mod relay;
pub mod server;
pub mod store;
pub mod tls;
pub mod token;
