//! Arcadia Nexus coordinator (`ArcadiaNexusCoord.exe`): introduces devices
//! to each other over an HTTPS API and stores only public keys, virtual
//! IPs, endpoints and permissions (never user data).
//!
//! Wire types, roles and who-sees-whom come from `nexus-core`
//! ([`nexus_core::proto`], [`nexus_core::device`],
//! [`nexus_core::permissions`]). Pure modules here: [`api`] (request
//! checks), [`token`], [`cli`], [`console`] (what admin commands print),
//! [`i18n`], [`duckdns`] and [`portcheck`] (URLs and answers of the two
//! outside services), [`outside`] (schedules, UDP evidence, the
//! `/v1/server` answer). I/O: [`store`] (SQLite), [`tls`], [`server`]
//! (API), [`relay`] (forwards encrypted WireGuard datagrams between
//! devices that cannot reach each other directly; never sees user data),
//! [`settings`] (`coordinator.toml`, `duckdns.toml`), [`fetch`] (outbound
//! HTTPS), [`updater`] (DuckDNS updater and port check inside `serve`).

pub mod api;
pub mod cli;
pub mod console;
pub mod duckdns;
pub mod fetch;
pub mod i18n;
pub mod outside;
pub mod portcheck;
pub mod relay;
pub mod server;
pub mod settings;
pub mod store;
pub mod tls;
pub mod token;
pub mod updater;
