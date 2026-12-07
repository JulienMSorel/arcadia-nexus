//! SQLite store: devices, guest access per owner device, one-time invites
//! and last endpoints.
//!
//! Only public keys, virtual IPs, names, roles, permitted ports and
//! endpoints live here (CLAUDE.md rule 2). Invite tokens and device secrets
//! are stored as SHA-256 hashes. The schema version is SQLite's
//! `user_version`; [`MIGRATIONS`] upgrade older files in place.
//!
//! A guest's ports are kept per owner device (`guest_access`, and
//! `invite_access` until the invite is used): a guest with 25565 on the PC
//! has no row for the laptop and so neither sees nor reaches it.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::identity::PublicKey;
use nexus_core::proto::{DeviceRecord, ErrorCode};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::api;
use crate::token;

/// Schema migrations; entry `n` upgrades version `n` to `n + 1`. Add
/// entries, never edit old ones.
pub const MIGRATIONS: &[&str] = &[
    // 0 -> 1: first schema (P1-02). Guests had one port list for every
    // owner device.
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
    // 1 -> 2: guest ports per owner device (P1-08, decided 2026-12-04).
    // Nothing is lost: every guest, and every unused guest invite, keeps
    // the ports it had on every owner device registered at upgrade time.
    // Owner devices registered later get nothing for old guests until a
    // new invite says so (least access, CLAUDE.md rule 3).
    "CREATE TABLE guest_access (
        guest_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
        owner_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
        ports       TEXT NOT NULL,
        PRIMARY KEY (guest_id, owner_id)
    );
    CREATE TABLE invite_access (
        invite_id   INTEGER NOT NULL REFERENCES invites(id) ON DELETE CASCADE,
        owner_id    INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
        ports       TEXT NOT NULL,
        PRIMARY KEY (invite_id, owner_id)
    );
    INSERT INTO guest_access (guest_id, owner_id, ports)
        SELECT g.id, o.id, g.ports FROM devices g, devices o
        WHERE g.role = 'guest' AND o.role = 'owner' AND g.ports <> '';
    INSERT INTO invite_access (invite_id, owner_id, ports)
        SELECT i.id, o.id, i.ports FROM invites i, devices o
        WHERE i.role = 'guest' AND i.used = 0 AND o.role = 'owner' AND i.ports <> '';
    ALTER TABLE devices DROP COLUMN ports;
    ALTER TABLE invites DROP COLUMN ports;",
    // 2 -> 3: what the DuckDNS updater and the outside port check last
    // found (P1-06), one JSON record per key (`crate::outside`). Public
    // data only: names, the public IP, port states and times; never the
    // DuckDNS token.
    "CREATE TABLE server_status (
        key         TEXT PRIMARY KEY,
        value       TEXT NOT NULL,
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

const ROLE_OWNER: &str = "owner";
const ROLE_GUEST: &str = "guest";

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
    /// A guest invite names a device that does not exist.
    UnknownDevice(DeviceId),
    /// A guest invite names a guest device: guests only get ports on
    /// owner devices.
    NotAnOwner(DeviceId),
    /// A guest invite without any port on any device.
    NoAccess,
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
            StoreError::UnknownDevice(id) => write!(f, "no device {id}"),
            StoreError::NotAnOwner(id) => write!(f, "device {id} is not an owner device"),
            StoreError::NoAccess => f.write_str("a guest invite needs ports on a device"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

impl From<StoreError> for ErrorCode {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::InviteUnknown => ErrorCode::InviteUnknown,
            StoreError::InviteUsed => ErrorCode::InviteUsed,
            StoreError::PublicKeyTaken => ErrorCode::PublicKeyTaken,
            StoreError::AddressSpaceFull => ErrorCode::AddressSpaceFull,
            StoreError::Sqlite(_)
            | StoreError::Io(_)
            | StoreError::NewerSchema(_)
            | StoreError::UnknownDevice(_)
            | StoreError::NotAnOwner(_)
            | StoreError::NoAccess => ErrorCode::Internal,
        }
    }
}

/// A device that just registered.
#[derive(Debug, Clone)]
pub struct Registered {
    pub device_id: DeviceId,
    pub virtual_ip: Ipv4Addr,
    pub role: Role,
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

fn bad_column(column: usize, what: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, what.into())
}

/// SQLite row ids are positive `i64`; device ids are `u64`.
fn sql_id(id: DeviceId) -> i64 {
    i64::try_from(id.0).unwrap_or(i64::MAX)
}

fn device_id(id: i64) -> DeviceId {
    DeviceId(u64::try_from(id).unwrap_or(0))
}

fn role_text(role: &Role) -> &'static str {
    match role {
        Role::Owner => ROLE_OWNER,
        Role::Guest { .. } => ROLE_GUEST,
    }
}

/// The role from its `role` column and the guest's access rows.
fn role_from_sql(text: &str, access: Option<GuestAccess>) -> rusqlite::Result<Role> {
    match text {
        ROLE_OWNER => Ok(Role::Owner),
        ROLE_GUEST => Ok(Role::Guest {
            access: access.unwrap_or_default(),
        }),
        other => Err(bad_column(4, format!("unknown role {other}"))),
    }
}

fn ports_from_sql(text: &str) -> BTreeSet<u16> {
    api::parse_ports(text).unwrap_or_default()
}

/// Access rows of `table` (`guest_access` or `invite_access`), grouped by
/// their first column. `only` limits them to one key.
fn access_rows(
    conn: &Connection,
    table: &str,
    key: &str,
    only: Option<i64>,
) -> rusqlite::Result<BTreeMap<i64, GuestAccess>> {
    let sql = format!(
        "SELECT {key}, owner_id, ports FROM {table} WHERE ?1 IS NULL OR {key} = ?1 ORDER BY {key}, owner_id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([only], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out: BTreeMap<i64, GuestAccess> = BTreeMap::new();
    for row in rows {
        let (key, owner, ports) = row?;
        let ports = ports_from_sql(&ports);
        if !ports.is_empty() {
            out.entry(key)
                .or_default()
                .entry(device_id(owner))
                .or_default()
                .extend(ports);
        }
    }
    Ok(out)
}

/// Checks that every device a guest invite names is an owner device.
fn check_owner_devices(tx: &Transaction<'_>, access: &GuestAccess) -> Result<(), StoreError> {
    if access.values().all(BTreeSet::is_empty) {
        return Err(StoreError::NoAccess);
    }
    for id in access.keys() {
        let role: Option<String> = tx
            .query_row(
                "SELECT role FROM devices WHERE id = ?1",
                [sql_id(*id)],
                |r| r.get(0),
            )
            .optional()?;
        match role.as_deref() {
            None => return Err(StoreError::UnknownDevice(*id)),
            Some(ROLE_OWNER) => {}
            Some(_) => return Err(StoreError::NotAnOwner(*id)),
        }
    }
    Ok(())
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

    /// Creates a one-time invite and returns its token (shown once). A
    /// guest invite must name only existing owner devices, with ports.
    pub fn create_invite(&self, role: &Role) -> Result<String, StoreError> {
        let token = token::generate().map_err(StoreError::Io)?;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Role::Guest { access } = role {
            check_owner_devices(&tx, access)?;
        }
        tx.execute(
            "INSERT INTO invites (token_hash, role, created_at) VALUES (?1, ?2, ?3)",
            params![token::hash(&token), role_text(role), now()],
        )?;
        let invite_id = tx.last_insert_rowid();
        if let Role::Guest { access } = role {
            for (owner, ports) in access.iter().filter(|(_, p)| !p.is_empty()) {
                tx.execute(
                    "INSERT INTO invite_access (invite_id, owner_id, ports) VALUES (?1, ?2, ?3)",
                    params![invite_id, sql_id(*owner), api::ports_to_text(ports)],
                )?;
            }
        }
        tx.commit()?;
        Ok(token)
    }

    /// Redeems `invite` for a new device. `name` must be validated
    /// already. Marks the invite used in the same transaction; a guest
    /// gets the invite's ports per owner device.
    pub fn register(
        &self,
        invite: &str,
        public_key: &PublicKey,
        name: &str,
    ) -> Result<Registered, StoreError> {
        let public_key = public_key.to_base64();
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(i64, String, bool)> = tx
            .query_row(
                "SELECT id, role, used FROM invites WHERE token_hash = ?1",
                [token::hash(invite)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (invite_id, role, used) = row.ok_or(StoreError::InviteUnknown)?;
        if used {
            return Err(StoreError::InviteUsed);
        }
        let access =
            access_rows(&tx, "invite_access", "invite_id", Some(invite_id))?.remove(&invite_id);
        let role = role_from_sql(&role, access)?;

        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE public_key = ?1)",
            [&public_key],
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
            "INSERT INTO devices (name, public_key, virtual_ip, role, secret_hash, created_at, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![
                name,
                public_key,
                virtual_ip.to_string(),
                role_text(&role),
                token::hash(&secret),
                at
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO guest_access (guest_id, owner_id, ports)
             SELECT ?1, owner_id, ports FROM invite_access WHERE invite_id = ?2",
            params![id, invite_id],
        )?;
        tx.execute(
            "UPDATE invites SET used = 1, used_at = ?1, used_by = ?2 WHERE id = ?3",
            params![at, id, invite_id],
        )?;
        tx.commit()?;
        Ok(Registered {
            device_id: device_id(id),
            virtual_ip,
            role,
            secret,
        })
    }

    /// The device whose bearer secret is `secret`, and marks it seen.
    pub fn authenticate(&self, secret: &str) -> Result<Option<DeviceRecord>, StoreError> {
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

    /// Every device with its role and last endpoint, ordered by id.
    pub fn devices(&self) -> Result<Vec<DeviceRecord>, StoreError> {
        Self::devices_where(&self.lock(), None)
    }

    fn devices_where(conn: &Connection, id: Option<i64>) -> Result<Vec<DeviceRecord>, StoreError> {
        let mut access = access_rows(conn, "guest_access", "guest_id", id)?;
        let mut stmt = conn.prepare(
            "SELECT d.id, d.name, d.public_key, d.virtual_ip, d.role,
                    e.endpoint, e.updated_at
             FROM devices d LEFT JOIN endpoints e ON e.device_id = d.id
             WHERE ?1 IS NULL OR d.id = ?1
             ORDER BY d.id",
        )?;
        let rows = stmt.query_map([id], |r| {
            let id: i64 = r.get(0)?;
            let key: String = r.get(2)?;
            let ip: String = r.get(3)?;
            let role: String = r.get(4)?;
            let endpoint: Option<String> = r.get(5)?;
            Ok(DeviceRecord {
                device_id: device_id(id),
                name: r.get(1)?,
                public_key: PublicKey::from_base64(&key)
                    .map_err(|e| bad_column(2, e.to_string()))?,
                virtual_ip: ip.parse().unwrap_or(Ipv4Addr::UNSPECIFIED),
                role: role_from_sql(&role, access.remove(&id))?,
                endpoint: endpoint.and_then(|e| e.parse::<SocketAddr>().ok()),
                endpoint_updated: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records the WireGuard endpoint `device` reported.
    pub fn set_endpoint(&self, device: DeviceId, endpoint: SocketAddr) -> Result<(), StoreError> {
        self.lock().execute(
            "INSERT INTO endpoints (device_id, endpoint, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET endpoint = excluded.endpoint,
                                                  updated_at = excluded.updated_at",
            params![sql_id(device), endpoint.to_string(), now()],
        )?;
        Ok(())
    }

    /// A `server_status` record (see [`crate::outside`]), `None` when
    /// missing or unreadable.
    pub fn server_record<T: serde::de::DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, StoreError> {
        let text: Option<String> = self
            .lock()
            .query_row(
                "SELECT value FROM server_status WHERE key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
    }

    /// Writes a `server_status` record.
    pub fn set_server_record<T: serde::Serialize>(
        &self,
        key: &str,
        value: &T,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(value)
            .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
        self.lock().execute(
            "INSERT INTO server_status (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                                            updated_at = excluded.updated_at",
            params![key, json, now()],
        )?;
        Ok(())
    }

    /// Removes a `server_status` record.
    pub fn clear_server_record(&self, key: &str) -> Result<(), StoreError> {
        self.lock()
            .execute("DELETE FROM server_status WHERE key = ?1", [key])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> PublicKey {
        PublicKey::from_bytes([n; 32])
    }

    fn owner(store: &Store, n: u8, name: &str) -> DeviceId {
        let token = store.create_invite(&Role::Owner).unwrap();
        store.register(&token, &key(n), name).unwrap().device_id
    }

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
        assert_eq!(store.version().unwrap(), 3);
        assert_eq!(store.version().unwrap(), schema_version());
    }

    #[test]
    fn server_records_are_written_replaced_and_cleared() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.server_record::<Vec<u32>>("k").unwrap(), None);
        store.set_server_record("k", &vec![1u32]).unwrap();
        store.set_server_record("k", &vec![2u32, 3]).unwrap();
        assert_eq!(
            store.server_record::<Vec<u32>>("k").unwrap(),
            Some(vec![2, 3])
        );
        // A record of another shape reads as missing.
        assert_eq!(store.server_record::<String>("k").unwrap(), None);
        store.clear_server_record("k").unwrap();
        assert_eq!(store.server_record::<Vec<u32>>("k").unwrap(), None);
    }

    #[test]
    fn reopening_keeps_data_and_refuses_newer_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coordinator.db");
        let token = Store::open(&path)
            .unwrap()
            .create_invite(&Role::Owner)
            .unwrap();
        let store = Store::open(&path).unwrap();
        store.register(&token, &key(1), "pc").unwrap();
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
        let first = store.create_invite(&Role::Owner).unwrap();
        let a = store.register(&first, &key(1), "pc").unwrap();
        assert_eq!(a.virtual_ip, nexus_core::vip::FIRST);
        assert_eq!(a.role, Role::Owner);
        assert!(matches!(
            store.register(&first, &key(2), "x"),
            Err(StoreError::InviteUsed)
        ));
        assert!(matches!(
            store.register(&"z".repeat(43), &key(2), "x"),
            Err(StoreError::InviteUnknown)
        ));

        let role = Role::guest([(a.device_id, [25565])]);
        let guest = store.create_invite(&role).unwrap();
        let again = store.create_invite(&role).unwrap();
        assert!(matches!(
            store.register(&guest, &key(1), "x"),
            Err(StoreError::PublicKeyTaken)
        ));
        // A failed registration leaves the invite usable.
        let b = store.register(&guest, &key(2), "friend").unwrap();
        assert_eq!(b.virtual_ip, Ipv4Addr::new(100, 64, 0, 2));
        assert_eq!(b.role, role);
        assert!(store.register(&again, &key(2), "x").is_err());
    }

    #[test]
    fn guest_access_is_stored_per_owner_device() {
        let store = Store::open_in_memory().unwrap();
        let pc = owner(&store, 1, "PC");
        let laptop = owner(&store, 2, "Laptop");
        let role = Role::guest([(pc, vec![25565, 25566]), (laptop, vec![8080])]);
        let token = store.create_invite(&role).unwrap();
        let friend = store.register(&token, &key(3), "Friend").unwrap();
        assert_eq!(friend.role, role);
        let all = store.devices().unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].role, Role::Owner);
        assert_eq!(all[2].role, role);
        let me = store.authenticate(&friend.secret).unwrap().unwrap();
        assert_eq!(me.role, role);
    }

    #[test]
    fn guest_invites_need_existing_owner_devices_with_ports() {
        let store = Store::open_in_memory().unwrap();
        let pc = owner(&store, 1, "PC");
        let token = store.create_invite(&Role::guest([(pc, [25565])])).unwrap();
        let friend = store.register(&token, &key(2), "Friend").unwrap();

        assert!(matches!(
            store.create_invite(&Role::guest([(DeviceId(99), [25565])])),
            Err(StoreError::UnknownDevice(DeviceId(99)))
        ));
        assert!(matches!(
            store.create_invite(&Role::guest([(friend.device_id, [25565])])),
            Err(StoreError::NotAnOwner(id)) if id == friend.device_id
        ));
        assert!(matches!(
            store.create_invite(&Role::default()),
            Err(StoreError::NoAccess)
        ));
        assert!(matches!(
            store.create_invite(&Role::guest([(pc, Vec::<u16>::new())])),
            Err(StoreError::NoAccess)
        ));
        // Nothing half-written: only the two invites made above exist.
        let count: i64 = store
            .lock()
            .query_row("SELECT count(*) FROM invites", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    /// A version 1 file: PC and laptop (owners), a guest with global ports
    /// 25565,25566, an owner invite and a guest invite not used yet.
    fn write_v1(path: &Path, guest_secret: &str, guest_invite: &str) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        let add = |id: i64, name: &str, n: u8, role: &str, ports: &str, secret: &str| {
            conn.execute(
                "INSERT INTO devices (id, name, public_key, virtual_ip, role, ports, secret_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                params![
                    id,
                    name,
                    key(n).to_base64(),
                    format!("100.64.0.{id}"),
                    role,
                    ports,
                    token::hash(secret)
                ],
            )
            .unwrap();
        };
        add(1, "PC", 1, "owner", "", "s1");
        add(2, "Friend", 2, "guest", "25565,25566", guest_secret);
        add(3, "Laptop", 3, "owner", "", "s3");
        conn.execute(
            "INSERT INTO invites (token_hash, role, ports, created_at) VALUES (?1, 'guest', '25565', 0)",
            [token::hash(guest_invite)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO invites (token_hash, role, ports, created_at, used, used_by)
             VALUES ('used', 'guest', '80', 0, 1, 2)",
            [],
        )
        .unwrap();
    }

    #[test]
    fn version_1_guests_keep_their_ports_on_every_owner_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coordinator.db");
        let (secret, invite) = ("g".repeat(43), "i".repeat(43));
        write_v1(&path, &secret, &invite);

        let store = Store::open(&path).unwrap();
        assert_eq!(store.version().unwrap(), 3);
        let all = store.devices().unwrap();
        let names: Vec<_> = all.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["PC", "Friend", "Laptop"]);
        let both = Role::guest([
            (DeviceId(1), vec![25565, 25566]),
            (DeviceId(3), vec![25565, 25566]),
        ]);
        assert_eq!(all[1].role, both);
        assert_eq!(all[0].role, Role::Owner);
        assert_eq!(store.authenticate(&secret).unwrap().unwrap().role, both);

        // The unused guest invite still works, now per owner device.
        let reg = store.register(&invite, &key(9), "New friend").unwrap();
        assert_eq!(
            reg.role,
            Role::guest([(DeviceId(1), [25565]), (DeviceId(3), [25565])])
        );
        drop(store);
        // Opening again does not migrate twice.
        assert_eq!(Store::open(&path).unwrap().devices().unwrap().len(), 4);
    }

    #[test]
    fn secrets_authenticate_and_endpoints_update() {
        let store = Store::open_in_memory().unwrap();
        let token = store.create_invite(&Role::Owner).unwrap();
        let reg = store.register(&token, &key(1), "pc").unwrap();
        assert!(store.authenticate(&"q".repeat(43)).unwrap().is_none());
        let me = store.authenticate(&reg.secret).unwrap().unwrap();
        assert_eq!(me.device_id, reg.device_id);
        assert_eq!(me.public_key, key(1));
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
        let token = store.create_invite(&Role::Owner).unwrap();
        let reg = store.register(&token, &key(1), "pc").unwrap();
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
