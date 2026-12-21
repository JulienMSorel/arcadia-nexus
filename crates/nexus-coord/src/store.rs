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
use nexus_core::proto::{
    DeviceRecord, ErrorCode, InviteInfo, InviteState, INVITE_HISTORY_SECS, INVITE_TTL_SECS,
};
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
    // 3 -> 4: invites expire 24 h after they were made and can be revoked
    // (P2-02, decided 2026-12-07). Every existing invite gets
    // `created_at + 24 h`, so an unused one older than that is refused
    // from now on (`invite_expired`).
    "ALTER TABLE invites ADD COLUMN expires_at INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE invites ADD COLUMN revoked_at INTEGER;
    UPDATE invites SET expires_at = created_at + 86400;",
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
    /// Not used within 24 h.
    InviteExpired,
    /// Revoked by an owner.
    InviteRevoked,
    /// No invite with this id.
    InviteNotFound(u64),
    /// No device with this id.
    DeviceNotFound(DeviceId),
    /// Removing this device would leave no owner device.
    LastOwner,
    /// A device asked to remove itself.
    RemoveSelf,
    PublicKeyTaken,
    AddressSpaceFull,
    /// A guest invite names a device that does not exist.
    UnknownDevice(DeviceId),
    /// A guest invite names a guest device: guests only get ports on
    /// owner devices.
    NotAnOwner(DeviceId),
    /// A guest invite (or access change) without any port on any device.
    NoAccess,
    /// An access change for an owner device: only guests have ports.
    NotAGuest(DeviceId),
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
            StoreError::InviteExpired => f.write_str("invite expired"),
            StoreError::InviteRevoked => f.write_str("invite revoked"),
            StoreError::InviteNotFound(id) => write!(f, "no invite {id}"),
            StoreError::DeviceNotFound(id) => write!(f, "no device {id}"),
            StoreError::LastOwner => f.write_str("this is the last owner device"),
            StoreError::RemoveSelf => f.write_str("a device cannot remove itself"),
            StoreError::PublicKeyTaken => f.write_str("public key already registered"),
            StoreError::AddressSpaceFull => f.write_str("no free virtual IP"),
            StoreError::UnknownDevice(id) => write!(f, "no device {id}"),
            StoreError::NotAnOwner(id) => write!(f, "device {id} is not an owner device"),
            StoreError::NoAccess => f.write_str("a guest needs ports on a device"),
            StoreError::NotAGuest(id) => write!(f, "device {id} is not a guest"),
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
            StoreError::InviteExpired => ErrorCode::InviteExpired,
            StoreError::InviteRevoked => ErrorCode::InviteRevoked,
            StoreError::InviteNotFound(_) | StoreError::DeviceNotFound(_) => ErrorCode::NotFound,
            StoreError::LastOwner => ErrorCode::LastOwner,
            StoreError::NotAGuest(_) => ErrorCode::NotAGuest,
            StoreError::RemoveSelf => ErrorCode::RemoveSelf,
            StoreError::PublicKeyTaken => ErrorCode::PublicKeyTaken,
            StoreError::AddressSpaceFull => ErrorCode::AddressSpaceFull,
            StoreError::UnknownDevice(_) | StoreError::NotAnOwner(_) | StoreError::NoAccess => {
                ErrorCode::InvalidAccess
            }
            StoreError::Sqlite(_) | StoreError::Io(_) | StoreError::NewerSchema(_) => {
                ErrorCode::Internal
            }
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

/// An invite just created.
#[derive(Clone)]
pub struct NewInvite {
    pub id: u64,
    /// The one-time token, shown once (inside the code) and stored only
    /// as a hash.
    pub token: String,
    /// When it stops working if unused (Unix seconds).
    pub expires_at: i64,
}

impl std::fmt::Debug for NewInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewInvite")
            .field("id", &self.id)
            .field("token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// The coordinator database. One connection behind a mutex: requests are
/// small and few, and this keeps every write serialised.
pub struct Store {
    conn: Mutex<Connection>,
}

/// The current time in Unix seconds.
pub fn now() -> i64 {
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

    /// Creates a one-time invite and returns its token (shown once). See
    /// [`Store::new_invite`].
    pub fn create_invite(&self, role: &Role) -> Result<String, StoreError> {
        Ok(self.new_invite(role, now())?.token)
    }

    /// Creates a one-time invite at `now`, valid for
    /// [`INVITE_TTL_SECS`]. A guest invite must name only existing owner
    /// devices, with ports.
    pub fn new_invite(&self, role: &Role, now: i64) -> Result<NewInvite, StoreError> {
        let token = token::generate().map_err(StoreError::Io)?;
        let expires_at = now + INVITE_TTL_SECS;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Role::Guest { access } = role {
            check_owner_devices(&tx, access)?;
        }
        tx.execute(
            "INSERT INTO invites (token_hash, role, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![token::hash(&token), role_text(role), now, expires_at],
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
        Ok(NewInvite {
            id: u64::try_from(invite_id).unwrap_or(0),
            token,
            expires_at,
        })
    }

    /// Redeems `invite` for a new device now. See [`Store::register_at`].
    pub fn register(
        &self,
        invite: &str,
        public_key: &PublicKey,
        name: &str,
    ) -> Result<Registered, StoreError> {
        self.register_at(invite, public_key, name, now())
    }

    /// Redeems `invite` for a new device at `now`. `name` must be validated
    /// already. A used, revoked or expired invite is refused with its own
    /// error. Marks the invite used in the same transaction; a guest gets
    /// the invite's ports per owner device.
    pub fn register_at(
        &self,
        invite: &str,
        public_key: &PublicKey,
        name: &str,
        now: i64,
    ) -> Result<Registered, StoreError> {
        let public_key = public_key.to_base64();
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(i64, String, bool, i64, Option<i64>)> = tx
            .query_row(
                "SELECT id, role, used, expires_at, revoked_at FROM invites WHERE token_hash = ?1",
                [token::hash(invite)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (invite_id, role, used, expires_at, revoked_at) =
            row.ok_or(StoreError::InviteUnknown)?;
        match InviteState::at(used, revoked_at.is_some(), expires_at, now) {
            InviteState::Used => return Err(StoreError::InviteUsed),
            InviteState::Revoked => return Err(StoreError::InviteRevoked),
            InviteState::Expired => return Err(StoreError::InviteExpired),
            InviteState::Pending | InviteState::Unknown => {}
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
        let at = now;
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

    /// The invites to show at `now`: every pending one, plus those used,
    /// revoked or expired in the last [`INVITE_HISTORY_SECS`]; oldest
    /// first. Never a token.
    pub fn invites(&self, now: i64) -> Result<Vec<InviteInfo>, StoreError> {
        let conn = self.lock();
        let mut access = access_rows(&conn, "invite_access", "invite_id", None)?;
        let mut stmt = conn.prepare(
            "SELECT i.id, i.role, i.used, i.created_at, i.expires_at, i.used_at, i.used_by,
                    i.revoked_at, d.name
             FROM invites i LEFT JOIN devices d ON d.id = i.used_by
             WHERE (i.used = 0 AND i.revoked_at IS NULL AND i.expires_at > ?1)
                OR (CASE WHEN i.used = 1 THEN coalesce(i.used_at, i.created_at)
                         WHEN i.revoked_at IS NOT NULL THEN i.revoked_at
                         ELSE i.expires_at END) >= ?2
             ORDER BY i.id",
        )?;
        let rows = stmt.query_map(params![now, now - INVITE_HISTORY_SECS], |r| {
            let id: i64 = r.get(0)?;
            let role: String = r.get(1)?;
            let used: bool = r.get(2)?;
            let expires_at: i64 = r.get(4)?;
            let revoked_at: Option<i64> = r.get(7)?;
            Ok(InviteInfo {
                id: u64::try_from(id).unwrap_or(0),
                role: role_from_sql(&role, access.remove(&id))?,
                state: InviteState::at(used, revoked_at.is_some(), expires_at, now),
                created_at: r.get(3)?,
                expires_at,
                used_at: r.get(5)?,
                used_by: r.get::<_, Option<i64>>(6)?.map(device_id),
                used_by_name: r.get(8)?,
                revoked_at,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Revokes unused invite `id` at `now`: its code stops working. An
    /// already revoked or expired invite is fine (nothing changes for an
    /// expired one but its state); a used one is refused.
    pub fn revoke_invite(&self, id: u64, now: i64) -> Result<(), StoreError> {
        let sql_invite = i64::try_from(id).map_err(|_| StoreError::InviteNotFound(id))?;
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(bool, Option<i64>)> = tx
            .query_row(
                "SELECT used, revoked_at FROM invites WHERE id = ?1",
                [sql_invite],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => return Err(StoreError::InviteNotFound(id)),
            Some((true, _)) => return Err(StoreError::InviteUsed),
            Some((false, Some(_))) => return Ok(()),
            Some((false, None)) => {}
        }
        tx.execute(
            "UPDATE invites SET revoked_at = ?1 WHERE id = ?2",
            params![now, sql_invite],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Removes device `id`: its secret stops working, it leaves every
    /// peers list, and its endpoint and access rows go with it (an owner
    /// device also leaves the access of every guest and pending invite).
    /// `by` is the owner device asking (`None` from the command line): a
    /// device cannot remove itself, and the last owner device cannot be
    /// removed. Returns the removed device.
    pub fn remove_device(
        &self,
        id: DeviceId,
        by: Option<DeviceId>,
    ) -> Result<DeviceRecord, StoreError> {
        if by == Some(id) {
            return Err(StoreError::RemoveSelf);
        }
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let device = Self::devices_where(&tx, Some(sql_id(id)))?
            .into_iter()
            .next()
            .ok_or(StoreError::DeviceNotFound(id))?;
        if device.role.is_owner() {
            let owners: i64 = tx.query_row(
                "SELECT count(*) FROM devices WHERE role = ?1",
                [ROLE_OWNER],
                |r| r.get(0),
            )?;
            if owners <= 1 {
                return Err(StoreError::LastOwner);
            }
        }
        tx.execute("DELETE FROM devices WHERE id = ?1", [sql_id(id)])?;
        tx.commit()?;
        Ok(device)
    }

    /// Replaces the ports guest device `id` may reach with `access` (per
    /// owner device), in one transaction: either every old row of
    /// `guest_access` goes and the new ones are in, or nothing changes.
    /// The same rules as a guest invite: every device named must be an
    /// existing owner device, with at least one port overall (port lists
    /// are checked by the caller, [`api::check_guest_access`]). An owner
    /// device as `id` is refused (`NotAGuest`). Returns the device as it
    /// is now. Every device sees the change at its next sync.
    pub fn set_guest_access(
        &self,
        id: DeviceId,
        access: &GuestAccess,
    ) -> Result<DeviceRecord, StoreError> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let device = Self::devices_where(&tx, Some(sql_id(id)))?
            .into_iter()
            .next()
            .ok_or(StoreError::DeviceNotFound(id))?;
        if device.role.is_owner() {
            return Err(StoreError::NotAGuest(id));
        }
        check_owner_devices(&tx, access)?;
        tx.execute("DELETE FROM guest_access WHERE guest_id = ?1", [sql_id(id)])?;
        for (owner, ports) in access.iter().filter(|(_, p)| !p.is_empty()) {
            tx.execute(
                "INSERT INTO guest_access (guest_id, owner_id, ports) VALUES (?1, ?2, ?3)",
                params![sql_id(id), sql_id(*owner), api::ports_to_text(ports)],
            )?;
        }
        let device = Self::devices_where(&tx, Some(sql_id(id)))?
            .into_iter()
            .next()
            .ok_or(StoreError::DeviceNotFound(id))?;
        tx.commit()?;
        Ok(device)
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
        assert_eq!(store.version().unwrap(), 4);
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
            "INSERT INTO invites (token_hash, role, ports, created_at) VALUES (?1, 'guest', '25565', ?2)",
            // Made an hour ago: still valid after the 3 -> 4 upgrade.
            params![token::hash(guest_invite), now() - 3600],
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
        assert_eq!(store.version().unwrap(), 4);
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

    const T0: i64 = 1_800_000_000;

    #[test]
    fn invites_expire_after_24_hours() {
        let store = Store::open_in_memory().unwrap();
        let a = store.new_invite(&Role::Owner, T0).unwrap();
        assert_eq!(a.expires_at, T0 + INVITE_TTL_SECS);
        assert!(!format!("{a:?}").contains(&a.token));
        // One second before the end it works; at the end it does not.
        let b = store.new_invite(&Role::Owner, T0).unwrap();
        assert!(matches!(
            store.register_at(&b.token, &key(1), "pc", T0 + INVITE_TTL_SECS),
            Err(StoreError::InviteExpired)
        ));
        let pc = store
            .register_at(&a.token, &key(1), "pc", T0 + INVITE_TTL_SECS - 1)
            .unwrap();
        assert_eq!(pc.device_id, DeviceId(1));
        // A used invite stays "used", even after it would have expired.
        assert!(matches!(
            store.register_at(&a.token, &key(2), "x", T0 + 10 * INVITE_TTL_SECS),
            Err(StoreError::InviteUsed)
        ));
    }

    #[test]
    fn revoked_invites_are_refused_and_listed() {
        let store = Store::open_in_memory().unwrap();
        let pc = owner(&store, 1, "PC");
        let role = Role::guest([(pc, [25565])]);
        let pending = store.new_invite(&role, T0).unwrap();
        let revoked = store.new_invite(&role, T0).unwrap();
        let used = store.new_invite(&Role::Owner, T0).unwrap();
        let old = store.new_invite(&Role::Owner, T0 - 30 * 86_400).unwrap();
        store
            .register_at(&used.token, &key(2), "Laptop", T0 + 5)
            .unwrap();

        store.revoke_invite(revoked.id, T0 + 10).unwrap();
        store.revoke_invite(revoked.id, T0 + 20).unwrap(); // again: fine
        assert!(matches!(
            store.register_at(&revoked.token, &key(3), "x", T0 + 30),
            Err(StoreError::InviteRevoked)
        ));
        assert!(matches!(
            store.revoke_invite(used.id, T0),
            Err(StoreError::InviteUsed)
        ));
        assert!(matches!(
            store.revoke_invite(999, T0),
            Err(StoreError::InviteNotFound(999))
        ));

        let list = store.invites(T0 + 60).unwrap();
        let states: Vec<(u64, InviteState)> = list.iter().map(|i| (i.id, i.state)).collect();
        assert!(states.contains(&(pending.id, InviteState::Pending)));
        assert!(states.contains(&(revoked.id, InviteState::Revoked)));
        assert!(states.contains(&(used.id, InviteState::Used)));
        assert!(
            !states.iter().any(|(id, _)| *id == old.id),
            "a month-old expired invite is not listed: {states:?}"
        );
        let p = list.iter().find(|i| i.id == pending.id).unwrap();
        assert_eq!(p.role, role);
        assert_eq!(p.expires_at, T0 + INVITE_TTL_SECS);
        let u = list.iter().find(|i| i.id == used.id).unwrap();
        assert_eq!(u.used_by_name.as_deref(), Some("Laptop"));
        assert_eq!(u.used_at, Some(T0 + 5));
        assert_eq!(
            list.iter().find(|i| i.id == revoked.id).unwrap().revoked_at,
            Some(T0 + 10)
        );

        // A day later the pending one shows as expired; a week later it is
        // gone from the list.
        let later = store.invites(T0 + INVITE_TTL_SECS).unwrap();
        assert_eq!(
            later.iter().find(|i| i.id == pending.id).unwrap().state,
            InviteState::Expired
        );
        let much_later = store
            .invites(T0 + INVITE_TTL_SECS + INVITE_HISTORY_SECS + 1)
            .unwrap();
        assert!(!much_later.iter().any(|i| i.id == pending.id));
    }

    #[test]
    fn removed_devices_lose_their_secret_and_access() {
        let store = Store::open_in_memory().unwrap();
        let pc = owner(&store, 1, "PC");
        let laptop = owner(&store, 2, "Laptop");
        let both = Role::guest([(pc, vec![25565]), (laptop, vec![8080])]);
        let token = store.create_invite(&both).unwrap();
        let friend = store.register(&token, &key(3), "Friend").unwrap();
        store
            .set_endpoint(friend.device_id, "203.0.113.9:41641".parse().unwrap())
            .unwrap();
        let pending = store
            .create_invite(&Role::guest([(laptop, [8080])]))
            .unwrap();

        assert!(matches!(
            store.remove_device(pc, Some(pc)),
            Err(StoreError::RemoveSelf)
        ));
        assert!(matches!(
            store.remove_device(DeviceId(99), Some(pc)),
            Err(StoreError::DeviceNotFound(DeviceId(99)))
        ));

        // The guest goes: its secret stops working, it is gone.
        let removed = store.remove_device(friend.device_id, Some(pc)).unwrap();
        assert_eq!(removed.name, "Friend");
        assert!(store.authenticate(&friend.secret).unwrap().is_none());
        assert_eq!(store.devices().unwrap().len(), 2);

        // The laptop goes: guests and invites lose their ports on it.
        let token = store.create_invite(&both).unwrap();
        let other = store.register(&token, &key(4), "Other").unwrap();
        store.remove_device(laptop, None).unwrap();
        let me = store.authenticate(&other.secret).unwrap().unwrap();
        assert_eq!(me.role, Role::guest([(pc, [25565])]));
        let reg = store.register(&pending, &key(5), "Late").unwrap();
        assert_eq!(reg.role, Role::default(), "no access left");

        // The PC is the last owner device now.
        assert!(matches!(
            store.remove_device(pc, None),
            Err(StoreError::LastOwner)
        ));
        assert!(matches!(
            store.remove_device(pc, Some(other.device_id)),
            Err(StoreError::LastOwner)
        ));
    }

    fn access_rows_of(store: &Store, guest: DeviceId) -> Vec<(i64, String)> {
        let conn = store.lock();
        let mut stmt = conn
            .prepare(
                "SELECT owner_id, ports FROM guest_access WHERE guest_id = ?1 ORDER BY owner_id",
            )
            .unwrap();
        stmt.query_map([sql_id(guest)], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn guest_access_is_replaced_in_place() {
        let store = Store::open_in_memory().unwrap();
        let pc = owner(&store, 1, "PC");
        let laptop = owner(&store, 2, "Laptop");
        let token = store.create_invite(&Role::guest([(pc, [25565])])).unwrap();
        let friend = store.register(&token, &key(3), "Friend").unwrap();
        let token = store.create_invite(&Role::guest([(pc, [8080])])).unwrap();
        let other = store.register(&token, &key(4), "Other").unwrap();

        // More ports on the PC and a port on the laptop.
        let both = GuestAccess::from([(pc, [25565, 25575].into()), (laptop, [8080].into())]);
        let now = store.set_guest_access(friend.device_id, &both).unwrap();
        assert_eq!(now.name, "Friend");
        assert_eq!(now.role, Role::Guest { access: both });
        assert_eq!(
            store.authenticate(&friend.secret).unwrap().unwrap().role,
            now.role
        );
        assert_eq!(
            access_rows_of(&store, friend.device_id),
            [(1, "25565,25575".into()), (2, "8080".into())]
        );

        // Down to the laptop only: the PC row goes; an empty entry is not
        // written.
        let laptop_only = GuestAccess::from([(pc, BTreeSet::new()), (laptop, [8080].into())]);
        let now = store
            .set_guest_access(friend.device_id, &laptop_only)
            .unwrap();
        assert_eq!(now.role, Role::guest([(laptop, [8080])]));
        assert_eq!(
            access_rows_of(&store, friend.device_id),
            [(2, "8080".into())]
        );
        // The other guest is untouched.
        assert_eq!(
            store.authenticate(&other.secret).unwrap().unwrap().role,
            Role::guest([(pc, [8080])])
        );
    }

    #[test]
    fn guest_access_changes_are_checked_and_all_or_nothing() {
        let store = Store::open_in_memory().unwrap();
        let pc = owner(&store, 1, "PC");
        let token = store.create_invite(&Role::guest([(pc, [25565])])).unwrap();
        let friend = store.register(&token, &key(2), "Friend").unwrap();
        let token = store.create_invite(&Role::guest([(pc, [80])])).unwrap();
        let other = store.register(&token, &key(3), "Other").unwrap();
        let before = access_rows_of(&store, friend.device_id);
        let ports = |p: &[u16]| p.iter().copied().collect::<BTreeSet<u16>>();

        // Each refusal by its error text (`StoreError` has no `PartialEq`).
        let cases = [
            (
                DeviceId(99),
                GuestAccess::from([(pc, ports(&[1]))]),
                "no device 99",
            ),
            (
                pc,
                GuestAccess::from([(pc, ports(&[1]))]),
                "device 1 is not a guest",
            ),
            (
                friend.device_id,
                GuestAccess::new(),
                "a guest needs ports on a device",
            ),
            (
                friend.device_id,
                GuestAccess::from([(pc, ports(&[]))]),
                "a guest needs ports on a device",
            ),
            // A good entry next to an unknown device: nothing is written.
            (
                friend.device_id,
                GuestAccess::from([(pc, ports(&[25566])), (DeviceId(42), ports(&[1]))]),
                "no device 42",
            ),
            (
                friend.device_id,
                GuestAccess::from([(pc, ports(&[25566])), (other.device_id, ports(&[1]))]),
                "device 3 is not an owner device",
            ),
        ];
        for (target, access, expected) in cases {
            let e = store.set_guest_access(target, &access).unwrap_err();
            assert_eq!(e.to_string(), expected, "{target} {access:?}");
            assert_eq!(access_rows_of(&store, friend.device_id), before);
        }
        assert!(matches!(
            store.set_guest_access(pc, &GuestAccess::from([(pc, ports(&[1]))])),
            Err(StoreError::NotAGuest(DeviceId(1)))
        ));
        assert_eq!(
            ErrorCode::from(StoreError::NotAGuest(pc)),
            ErrorCode::NotAGuest
        );
        assert_eq!(
            ErrorCode::from(StoreError::DeviceNotFound(pc)),
            ErrorCode::NotFound
        );
    }

    /// A version 3 file (P1-06): the PC, an invite made an hour ago, one
    /// made two days ago, and one used two days ago.
    #[test]
    fn version_3_invites_get_24_hours_from_when_they_were_made() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coordinator.db");
        let (fresh, stale) = ("f".repeat(43), "s".repeat(43));
        let at = now();
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..3] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", 3).unwrap();
            conn.execute(
                "INSERT INTO devices (id, name, public_key, virtual_ip, role, secret_hash, created_at)
                 VALUES (1, 'PC', ?1, '100.64.0.1', 'owner', 'h1', 0)",
                [key(1).to_base64()],
            )
            .unwrap();
            let invite = |hash: &str, created: i64, used: bool| {
                conn.execute(
                    "INSERT INTO invites (token_hash, role, created_at, used, used_at, used_by)
                     VALUES (?1, 'owner', ?2, ?3, ?4, ?5)",
                    params![
                        hash,
                        created,
                        used,
                        used.then_some(created + 60),
                        used.then_some(1)
                    ],
                )
                .unwrap();
            };
            invite(&token::hash(&fresh), at - 3600, false);
            invite(&token::hash(&stale), at - 2 * 86_400, false);
            invite("used", at - 2 * 86_400, true);
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(store.version().unwrap(), 4);
        let list = store.invites(at).unwrap();
        let state = |id: u64| list.iter().find(|i| i.id == id).unwrap();
        assert_eq!(state(1).state, InviteState::Pending);
        assert_eq!(state(1).expires_at, at - 3600 + INVITE_TTL_SECS);
        assert_eq!(state(2).state, InviteState::Expired);
        assert_eq!(state(3).state, InviteState::Used);
        assert_eq!(state(3).used_by_name.as_deref(), Some("PC"));

        assert!(matches!(
            store.register(&stale, &key(2), "Old"),
            Err(StoreError::InviteExpired)
        ));
        store.register(&fresh, &key(2), "Laptop").unwrap();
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
