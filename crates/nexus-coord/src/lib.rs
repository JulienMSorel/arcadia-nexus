//! Arcadia Nexus coordinator (`ArcadiaNexusCoord.exe`): introduces devices
//! to each other over an HTTPS API and stores only public keys, virtual
//! IPs, endpoints and permissions (never user data).
//!
//! Pure modules: [`api`] (wire types, roles, validation), [`token`],
//! [`cli`], [`i18n`]. I/O: [`store`] (SQLite), [`tls`], [`server`].

pub mod api;
pub mod cli;
pub mod i18n;
pub mod server;
pub mod store;
pub mod tls;
pub mod token;
