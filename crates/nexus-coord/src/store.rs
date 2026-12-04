//! SQLite store: devices, one-time invites and last endpoints.
//!
//! Only public keys, virtual IPs, names, roles, permitted ports and
//! endpoints live here (CLAUDE.md rule 2). Invite tokens and device secrets
//! are stored as SHA-256 hashes. The schema version is SQLite's
//! `user_version`; [`MIGRATIONS`] upgrade older files in place.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use crate::api::{self, Peer, Role};
use crate::token;

/// Schema migrations; entry `n` upgrades version `n` to `n + 1`.
pub const MIGRATIONS: &[&str] = &[
    // 0 -> 1: first schema.
    "CREATE TABLE devices (
        id          INTEGER PRIMARY KEY,
        name        TEXT NOT NULL,
        public_key  TEXT NOT NULL UNIQUE,
        virtual_ip  TEXT NOT NULL UNIQUE,
        role        TEXT NOT NULL,
        ports       TEXT NOT NULL DEFAULT '',
        secret_hash TEXT NOT NULL UNIQUE,
        created_at  INTEGER NOT NULL,
        last_seen   INTEGER
    );
    CREATE TABLE invites (
        id          INTEGER PRIMARY KEY,
        token_hash  TEXT NOT NULL UNIQUE,
        role        TEXT NOT NULL,
        ports       TEXT NOT NULL DEFAULT '',
        created_at  INTEGER NOT NULL,
        used        INTEGER NOT NULL DEFAULT 0,
        used_at     INTEGER,
        used_by     INTEGER REFERENCES devices(id) ON DELETE SET NULL
    );
    CREATE TABLE endpoints (
        device_id   INTEGER PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
        endpoint    TEXT NOT NULL,
        updated_at  INTEGER NOT NULL
    );",
];

/// Schema version this build writes.
pub fn schema_version() -> u32 {
    MIGRATIONS.len() as u32
}

/// The migrations to run on a file at `current`, or `Err(current)` when
/// the file is newer than this build understands.
pub fn pending_migrations(current: u32) -> Result<&'static [&'static str], u32> {
    MIGRATIONS.get(current as usize..).ok_or(current)
}

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// The database was written by a newer coordinator.
    NewerSchema(u32),
    InviteUnknown,
    InviteUsed,
    PublicKeyTaken,
    AddressSpaceFull,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "database: {e}"),
            StoreError::Io(e) => write!(f, "{e}"),
            StoreError::NewerSchema(v) => write!(
                f,
                "database schema {v} is newer than this coordinator ({})",
                schema_version()
            ),
            StoreError::InviteUnknown => f.write_str("unknown invite"),
            StoreError::InviteUsed => f.write_str("invite already used"),
            StoreError::PublicKeyTaken => f.write_str("public key already registered"),
            StoreError::AddressSpaceFull => f.write_str("no free virtual IP"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

impl From<StoreError> for api::ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::InviteUnknown => api::ApiError::InviteUnknown,
            StoreError::InviteUsed => api::ApiError::InviteUsed,
            StoreError::PublicKeyTaken => api::ApiError::PublicKeyTaken,
            StoreError::AddressSpaceFull => api::ApiError::AddressSpaceFull,
            StoreError::Sqlite(_) | StoreError::Io(_) | StoreError::NewerSchema(_) => {
                api::ApiError::Internal
            }
        }
    }
}

/// A device that just registered.
#[derive(Debug, Clone)]
pub struct Registered {
    pub device_id: i64,
    pub virtual_ip: Ipv4Addr,
    pub role: Role,
    pub ports: Vec<u16>,
    /// Bearer secret, returned once and never stored in clear.
    pub secret: String,
}

/// The coordinator database. One connection behind a mutex: requests are
/// small and few, and this keeps every write serialised.
pub struct Store {
    conn: Mutex<Connection>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn role_from_sql(text: String) -> rusqlite::Result<Role> {
    Role::parse(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("unknown role {text}").into(),
        )
    })
}

fn ports_from_sql(text: String) -> Vec<u16> {
    api::parse_ports(&text).unwrap_or_default()
}

impl Store {
    /// Opens (creating if needed) and migrates the database at `path`.
    pub fn open(path: &Path) -> Result<Store, StoreError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(StoreError::Io)?;
        }
        Self::init(Connection::open(path)?)
    }

    /// An in-memory database, for tests.
    pub fn open_in_memory() -> Result<Store, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Store, StoreError> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let pending = pending_migrations(current).map_err(StoreError::NewerSchema)?;
        if !pending.is_empty() {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Exclusive)?;
            for sql in pending {
                tx.execute_batch(sql)?;
            }
            tx.pragma_update(None, "user_version", schema_version())?;
            tx.commit()?;
        }
        Ok(Store {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves SQLite consistent (the
        // transaction rolls back), so a poisoned lock is still usable.
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The schema version of the open file.
    pub fn version(&self) -> Result<u32, StoreError> {
        Ok(self
            .lock()
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    /// Creates a one-time invite and returns its token (shown once).
    pub fn create_invite(&self, role: Role, ports: &[u16]) -> Result<String, StoreError> {
        let token = token::generate().map_err(StoreError::Io)?;
        self.lock().execute(
            "INSERT INTO invites (token_hash, role, ports, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                token::hash(&token),
                role.as_str(),
                api::ports_to_text(ports),
                now()
            ],
        )?;
        Ok(token)
    }

    /// Redeems `invite` for a new device. `public_key` and `name` must be
    /// validated already. Marks the invite used in the same transaction.
    pub fn register(
        &self,
        invite: &str,
        public_key: &str,
        name: &str,
    ) -> Result<Registered, StoreError> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(i64, String, String, bool)> = tx
            .query_row(
                "SELECT id, role, ports, used FROM invites WHERE token_hash = ?1",
                [token::hash(invite)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (invite_id, role, ports, used) = row.ok_or(StoreError::InviteUnknown)?;
        if used {
            return Err(StoreError::InviteUsed);
        }
        let role = role_from_sql(role)?;
        let ports = ports_from_sql(ports);

        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE public_key = ?1)",
            [public_key],
            |r| r.get(0),
        )?;
        if taken {
            return Err(StoreError::PublicKeyTaken);
        }

        let used_ips: BTreeSet<Ipv4Addr> = tx
            .prepare("SELECT virtual_ip FROM devices")?
            .query_map([], |r| r.get::<_, String>(0))?
            .filter_map(|ip| ip.ok()?.parse().ok())
            .collect();
        let virtual_ip =
            nexus_core::vip::next_free(&used_ips).ok_or(StoreError::AddressSpaceFull)?;

        let secret = token::generate().map_err(StoreError::Io)?;
        let at = now();
        tx.execute(
            "INSERT INTO devices (name, public_key, virtual_ip, role, ports, secret_hash, created_at, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                name,
                public_key,
                virtual_ip.to_string(),
                role.as_str(),
                api::ports_to_text(&ports),
                token::hash(&secret),
                at
            ],
        )?;
        let device_id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE invites SET used = 1, used_at = ?1, used_by = ?2 WHERE id = ?3",
            params![at, device_id, invite_id],
        )?;
        tx.commit()?;
        Ok(Registered {
            device_id,
            virtual_ip,
            role,
            ports,
            secret,
        })
    }

    /// The device whose bearer secret is `secret`, and marks it seen.
    pub fn authenticate(&self, secret: &str) -> Result<Option<Peer>, StoreError> {
        let conn = self.lock();
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM devices WHERE secret_hash = ?1",
                [token::hash(secret)],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else { return Ok(None) };
        conn.execute(
            "UPDATE devices SET last_seen = ?1 WHERE id = ?2",
            params![now(), id],
        )?;
        Ok(Self::devices_where(&conn, Some(id))?.into_iter().next())
    }

    /// Every device with its last endpoint, ordered by id.
    pub fn devices(&self) -> Result<Vec<Peer>, StoreError> {
        Self::devices_where(&self.lock(), None)
    }

    fn devices_where(conn: &Connection, id: Option<i64>) -> Result<Vec<Peer>, StoreError> {
        let mut stmt = conn.prepare(
            "SELECT d.id, d.name, d.public_key, d.virtual_ip, d.role, d.ports,
                    e.endpoint, e.updated_at
             FROM devices d LEFT JOIN endpoints e ON e.device_id = d.id
             WHERE ?1 IS NULL OR d.id = ?1
             ORDER BY d.id",
        )?;
        let rows = stmt.query_map([id], |r| {
            let ip: String = r.get(3)?;
            let endpoint: Option<String> = r.get(6)?;
            Ok(Peer {
                device_id: r.get(0)?,
                name: r.get(1)?,
                public_key: r.get(2)?,
                virtual_ip: ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED),
                role: role_from_sql(r.get(4)?)?,
                ports: ports_from_sql(r.get(5)?),
                endpoint: endpoint.and_then(|e| e.parse::<SocketAddr>().ok()),
                endpoint_updated: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records the WireGuard endpoint `device_id` reported.
    pub fn set_endpoint(&self, device_id: i64, endpoint: SocketAddr) -> Result<(), StoreError> {
        self.lock().execute(
            "INSERT INTO endpoints (device_id, endpoint, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET endpoint = excluded.endpoint,
                                                  updated_at = excluded.updated_at",
            params![device_id, endpoint.to_string(), now()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=";
    const KEY_B: &str = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=";

    #[test]
    fn migrations_from_any_known_version() {
        assert_eq!(pending_migrations(0).unwrap().len(), MIGRATIONS.len());
        assert!(pending_migrations(schema_version()).unwrap().is_empty());
        assert_eq!(
            pending_migrations(schema_version() + 1),
            Err(schema_version() + 1)
        );
    }

    #[test]
    fn new_database_is_at_current_version() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.version().unwrap(), schema_version());
    }

    #[test]
    fn reopening_keeps_data_and_refuses_newer_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coordinator.db");
        let token = Store::open(&path)
            .unwrap()
            .create_invite(Role::Owner, &[])
            .unwrap();
        let store = Store::open(&path).unwrap();
        store.register(&token, KEY_A, "pc").unwrap();
        drop(store);

        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", schema_version() + 1)
            .unwrap();
        drop(conn);
        assert!(matches!(
            Store::open(&path),
            Err(StoreError::NewerSchema(_))
        ));
    }

    #[test]
    fn invites_are_one_time_and_keys_unique() {
        let store = Store::open_in_memory().unwrap();
        let owner = store.create_invite(Role::Owner, &[]).unwrap();
        let guest = store.create_invite(Role::Guest, &[25565]).unwrap();
        let again = store.create_invite(Role::Guest, &[25565]).unwrap();

        let a = store.register(&owner, KEY_A, "pc").unwrap();
        assert_eq!(a.virtual_ip, nexus_core::vip::FIRST);
        assert_eq!(a.role, Role::Owner);
        assert!(matches!(
            store.register(&owner, KEY_B, "x"),
            Err(StoreError::InviteUsed)
        ));
        assert!(matches!(
            store.register(&"z".repeat(43), KEY_B, "x"),
            Err(StoreError::InviteUnknown)
        ));
        assert!(matches!(
            store.register(&guest, KEY_A, "x"),
            Err(StoreError::PublicKeyTaken)
        ));
        // A failed registration leaves the invite usable.
        let b = store.register(&guest, KEY_B, "friend").unwrap();
        assert_eq!(b.virtual_ip, Ipv4Addr::new(100, 64, 0, 2));
        assert_eq!(b.ports, vec![25565]);
        assert!(store.register(&again, KEY_B, "x").is_err());
    }

    #[test]
    fn secrets_authenticate_and_endpoints_update() {
        let store = Store::open_in_memory().unwrap();
        let token = store.create_invite(Role::Owner, &[]).unwrap();
        let reg = store.register(&token, KEY_A, "pc").unwrap();
        assert!(store.authenticate(&"q".repeat(43)).unwrap().is_none());
        let me = store.authenticate(&reg.secret).unwrap().unwrap();
        assert_eq!(me.device_id, reg.device_id);
        assert_eq!(me.endpoint, None);

        let ep: SocketAddr = "203.0.113.7:41641".parse().unwrap();
        store.set_endpoint(reg.device_id, ep).unwrap();
        let ep2: SocketAddr = "198.51.100.9:41641".parse().unwrap();
        store.set_endpoint(reg.device_id, ep2).unwrap();
        let all = store.devices().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].endpoint, Some(ep2));
        assert!(all[0].endpoint_updated.is_some());
    }

    #[test]
    fn secrets_are_not_stored_in_clear() {
        let store = Store::open_in_memory().unwrap();
        let token = store.create_invite(Role::Owner, &[]).unwrap();
        let reg = store.register(&token, KEY_A, "pc").unwrap();
        let conn = store.lock();
        let dump: String = conn
            .query_row(
                "SELECT group_concat(secret_hash) || (SELECT group_concat(token_hash) FROM invites) FROM devices",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!dump.contains(&reg.secret));
        assert!(!dump.contains(&token));
    }
}
