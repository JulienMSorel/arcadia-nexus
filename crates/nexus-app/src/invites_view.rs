//! The Invites screen's logic, without egui or I/O (P2-04, mockup
//! `Invitaciones.dc.html`): the "New invite" form (who it is for, port
//! chips per owner device, validation), the pending invites and guest
//! lists built from the coordinator's answers, taking one port from a guest
//! or giving it one (P3-06), time-left texts, and the en/es messages for
//! what can go wrong. Everything here is unit tested;
//! `gui::invites` draws it and `invite_worker` talks to the coordinator.

use std::collections::{BTreeMap, BTreeSet};

use nexus_core::device::{DeviceId, GuestAccess, Role};
use nexus_core::proto::{self, ErrorCode, InviteInfo, InviteState};
use nexus_net::CoordError;

use crate::i18n::Texts;
use crate::view::{relative_time, MINECRAFT_PORT};

/// Most ports a guest invite may list per owner device: the coordinator
/// refuses more (`nexus_coord::api::MAX_GUEST_PORTS`, `invalid_access`).
pub const MAX_PORTS_PER_DEVICE: usize = 32;
/// An invite counts as "just created" this long.
const FRESH_SECS: u64 = 120;

// ------------------------------------------------------------------ texts

/// "vence en 24 h", "vence en 25 min", "vence en menos de 1 min", or
/// "vencida" for the time left until `expires_at` (Unix seconds).
pub fn time_left(t: &Texts, expires_at: i64, now: u64) -> String {
    let left = expires_at.saturating_sub(now as i64);
    let n = |v: i64| v.to_string();
    match left {
        i64::MIN..=0 => t.t("invites.left.expired"),
        1..=59 => t.t("invites.left.under_minute"),
        // Up to 90 min in minutes, rounded up ("vence en 1 min" at 61 s
        // would be wrong the other way round).
        60..=5399 => t.tf("invites.left.minutes", &[("n", &n((left + 59) / 60))]),
        // Then in whole hours, rounded: 24 h right after creation.
        _ => t.tf("invites.left.hours", &[("n", &n((left + 1800) / 3600))]),
    }
}

/// "recién creada" for the first two minutes, then "creada hace 3 h",
/// "creada ayer".
pub fn created_text(t: &Texts, created_at: i64, now: u64) -> String {
    let ago = (now as i64).saturating_sub(created_at).max(0) as u64;
    if ago < FRESH_SECS {
        t.t("invites.created.now")
    } else {
        t.tf("invites.created.ago", &[("when", &relative_time(t, ago))])
    }
}

/// "A", "A y B", "A, B y C".
pub fn join_names(t: &Texts, names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} {} {last}", rest.join(", "), t.t("invites.and")),
    }
}

/// The ports on one device: "Minecraft" for 25565 alone, "puerto 8080",
/// "puertos 25565, 25575".
pub fn ports_text(t: &Texts, ports: &BTreeSet<u16>) -> String {
    let list = ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    match ports.len() {
        0 => t.t("devices.access.none"),
        1 if ports.contains(&MINECRAFT_PORT) => t.t("invites.minecraft"),
        1 => t.tf("devices.access.port", &[("ports", &list)]),
        _ => t.tf("devices.access.ports", &[("ports", &list)]),
    }
}

/// What a role may use: "Acceso completo" for an owner device, "Minecraft
/// en ArcadiaPC, puerto 8080 en Laptop" for a guest. `name` gives an owner
/// device's name.
pub fn access_text(t: &Texts, role: &Role, name: &dyn Fn(DeviceId) -> String) -> String {
    let Role::Guest { access } = role else {
        return t.t("invites.access.full");
    };
    let parts: Vec<String> = access
        .iter()
        .filter(|(_, ports)| !ports.is_empty())
        .map(|(device, ports)| {
            t.tf(
                "invites.access.on",
                &[("what", &ports_text(t, ports)), ("device", &name(*device))],
            )
        })
        .collect();
    if parts.is_empty() {
        t.t("devices.access.none")
    } else {
        parts.join(", ")
    }
}

/// A device name, or "equipo #3" when this device does not know it (the
/// device was removed).
pub fn device_name(t: &Texts, names: &BTreeMap<DeviceId, String>, id: DeviceId) -> String {
    names
        .get(&id)
        .cloned()
        .unwrap_or_else(|| t.tf("invites.device_unknown", &[("id", &id.to_string())]))
}

// --------------------------------------------------------- port chips

/// Why a typed port was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortError {
    Empty,
    NotANumber,
    OutOfRange,
    TooMany,
}

impl PortError {
    pub fn key(self) -> &'static str {
        match self {
            PortError::Empty => "invites.port.empty",
            PortError::NotANumber => "invites.port.not_a_number",
            PortError::OutOfRange => "invites.port.out_of_range",
            PortError::TooMany => "invites.port.too_many",
        }
    }

    pub fn text(self, t: &Texts) -> String {
        t.tf(self.key(), &[("max", &MAX_PORTS_PER_DEVICE.to_string())])
    }
}

/// A port as typed: digits only (spaces around are fine), 1..=65535.
pub fn parse_port(text: &str) -> Result<u16, PortError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(PortError::Empty);
    }
    if !text.chars().all(|c| c.is_ascii_digit()) {
        return Err(PortError::NotANumber);
    }
    match text.parse::<u64>() {
        Ok(p @ 1..=65535) => Ok(p as u16),
        // Zero, too big, or too many digits for any number.
        _ => Err(PortError::OutOfRange),
    }
}

/// One port chip: Minecraft (25565) or a port typed with "+ Otro puerto".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chip {
    pub port: u16,
    pub on: bool,
}

impl Chip {
    /// "Minecraft · 25565" or "8080".
    pub fn label(&self, t: &Texts) -> String {
        if self.port == MINECRAFT_PORT {
            format!("{} · {}", t.t("invites.minecraft"), self.port)
        } else {
            self.port.to_string()
        }
    }
}

/// The ports a guest may use on one owner device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAccess {
    pub id: DeviceId,
    pub name: String,
    pub chips: Vec<Chip>,
    /// The "+ Otro puerto" field while it is open.
    pub draft: Option<String>,
    /// Why the last typed port was not added.
    pub error: Option<PortError>,
}

impl DeviceAccess {
    fn new(id: DeviceId, name: String, minecraft_on: bool) -> Self {
        DeviceAccess {
            id,
            name,
            chips: vec![Chip {
                port: MINECRAFT_PORT,
                on: minecraft_on,
            }],
            draft: None,
            error: None,
        }
    }

    pub fn selected(&self) -> BTreeSet<u16> {
        self.chips.iter().filter(|c| c.on).map(|c| c.port).collect()
    }
}

// -------------------------------------------------- one port of a guest

/// One port a guest has (or gets) on one owner device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuestPort {
    pub guest: DeviceId,
    pub device: DeviceId,
    pub port: u16,
}

/// What is left of a guest's access without one port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Without {
    /// The guest does not have that port (any more): nothing to change.
    NotThere,
    /// It is the guest's only port on every device. The coordinator refuses
    /// an empty access, so the device has to be removed instead.
    Last,
    /// The whole new access: every other port, on every device.
    Keeps(GuestAccess),
}

/// `access` without `port` on `device`; everything else stays.
pub fn without_port(access: &GuestAccess, device: DeviceId, port: u16) -> Without {
    if !access.get(&device).is_some_and(|p| p.contains(&port)) {
        return Without::NotThere;
    }
    let mut left = access.clone();
    if let Some(ports) = left.get_mut(&device) {
        ports.remove(&port);
    }
    left.retain(|_, ports| !ports.is_empty());
    if left.is_empty() {
        Without::Last
    } else {
        Without::Keeps(left)
    }
}

/// `access` plus `port` on `device`; `None` when the guest has it already.
pub fn with_port(access: &GuestAccess, device: DeviceId, port: u16) -> Option<GuestAccess> {
    let mut more = access.clone();
    more.retain(|_, ports| !ports.is_empty());
    more.entry(device).or_default().insert(port).then_some(more)
}

/// Taking one port away from a guest, as its row asks about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortRemoval {
    pub at: GuestPort,
    /// The guest's last port on every device: the row offers to remove the
    /// whole device instead.
    pub last: bool,
    pub title: String,
    pub body: String,
}

/// The confirmation for taking the port `at` away from the guest `name`
/// with `access`: which port on which device and what stays, or, for the
/// last port, that the whole device goes. `None` when the guest does not
/// have it.
pub fn port_removal(
    t: &Texts,
    name: &str,
    access: &GuestAccess,
    at: GuestPort,
    device_name: &dyn Fn(DeviceId) -> String,
) -> Option<PortRemoval> {
    let device = device_name(at.device);
    let port = at.port.to_string();
    let args = [("name", name), ("port", &port), ("device", &device)];
    match without_port(access, at.device, at.port) {
        Without::NotThere => None,
        Without::Last => Some(PortRemoval {
            at,
            last: true,
            title: t.tf("invites.remove.confirm", &args),
            body: format!(
                "{} {}",
                t.tf("invites.port_remove.last", &args),
                t.t("invites.remove.confirm_body")
            ),
        }),
        Without::Keeps(access) => {
            let rest = access_text(t, &Role::Guest { access }, device_name);
            Some(PortRemoval {
                at,
                last: false,
                title: t.tf("invites.port_remove.confirm", &args),
                body: t.tf("invites.port_remove.keeps", &[("rest", &rest)]),
            })
        }
    }
}

/// An open confirmation for one port. It remembers whether the row said
/// "last port" when it opened: if that changes meanwhile (another of your
/// devices changed the guest), the question closes, so its button never
/// changes meaning under the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortConfirm {
    pub at: GuestPort,
    pub last: bool,
}

impl PortConfirm {
    /// Does the question still hold for the guest's current `access`?
    pub fn holds(&self, access: &GuestAccess) -> bool {
        match without_port(access, self.at.device, self.at.port) {
            Without::NotThere => false,
            Without::Last => self.last,
            Without::Keeps(_) => !self.last,
        }
    }
}

/// The "+ Otro puerto" field while it is open on an invited person's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestDraft {
    pub guest: DeviceId,
    pub device: DeviceId,
    pub text: String,
    /// Why the typed port was not added.
    pub error: Option<PortError>,
}

impl GuestDraft {
    pub fn new(guest: DeviceId, device: DeviceId) -> Self {
        GuestDraft {
            guest,
            device,
            text: String::new(),
            error: None,
        }
    }

    /// The port to add for a guest with `access`: `Ok(None)` when it has
    /// that port already (nothing to do).
    pub fn port(&self, access: &GuestAccess) -> Result<Option<GuestPort>, PortError> {
        let port = parse_port(&self.text)?;
        let has = access.get(&self.device);
        if has.is_some_and(|p| p.contains(&port)) {
            return Ok(None);
        }
        if has.is_some_and(|p| p.len() >= MAX_PORTS_PER_DEVICE) {
            return Err(PortError::TooMany);
        }
        Ok(Some(GuestPort {
            guest: self.guest,
            device: self.device,
            port,
        }))
    }
}

/// Who a new invite is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// "Una persona amiga": a guest, only the ports chosen below.
    Guest,
    /// "Un equipo mío": another owner device.
    Owner,
}

/// The "New invite" form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub audience: Audience,
    /// Owner devices, this device first.
    pub devices: Vec<DeviceAccess>,
}

impl Default for Form {
    fn default() -> Self {
        Form {
            audience: Audience::Guest,
            devices: Vec::new(),
        }
    }
}

impl Form {
    /// Follows the network's owner devices (`owners`, this device first):
    /// new ones get a Minecraft chip, switched on only for `this` device
    /// (the one hosting the server, usually); gone ones are dropped; the
    /// rest keep their chips and get the current name.
    pub fn sync_devices(&mut self, owners: &[(DeviceId, String)], this: Option<DeviceId>) {
        let mut old: BTreeMap<DeviceId, DeviceAccess> =
            self.devices.drain(..).map(|d| (d.id, d)).collect();
        self.devices = owners
            .iter()
            .map(|(id, name)| match old.remove(id) {
                Some(mut d) => {
                    d.name = name.clone();
                    d
                }
                None => DeviceAccess::new(*id, name.clone(), Some(*id) == this),
            })
            .collect();
    }

    /// Back to the start: a guest, Minecraft on `this` device only.
    pub fn reset(&mut self, this: Option<DeviceId>) {
        let owners: Vec<(DeviceId, String)> = self
            .devices
            .iter()
            .map(|d| (d.id, d.name.clone()))
            .collect();
        *self = Form::default();
        self.sync_devices(&owners, this);
    }

    fn device_mut(&mut self, id: DeviceId) -> Option<&mut DeviceAccess> {
        self.devices.iter_mut().find(|d| d.id == id)
    }

    /// Switches a chip on or off.
    pub fn toggle(&mut self, device: DeviceId, port: u16) {
        if let Some(chip) = self
            .device_mut(device)
            .and_then(|d| d.chips.iter_mut().find(|c| c.port == port))
        {
            chip.on = !chip.on;
        }
    }

    /// Opens "+ Otro puerto" on one device (and closes it elsewhere).
    pub fn open_draft(&mut self, device: DeviceId) {
        for d in &mut self.devices {
            d.draft = (d.id == device).then(String::new);
            d.error = None;
        }
    }

    pub fn close_draft(&mut self, device: DeviceId) {
        if let Some(d) = self.device_mut(device) {
            d.draft = None;
            d.error = None;
        }
    }

    /// Adds the port typed in `device`'s field as a chip, switched on (a
    /// port already there is switched on). Closes the field on success;
    /// keeps it with the error otherwise.
    pub fn commit_draft(&mut self, device: DeviceId) -> Result<u16, PortError> {
        let Some(d) = self.device_mut(device) else {
            return Err(PortError::Empty);
        };
        let text = d.draft.clone().unwrap_or_default();
        let result = parse_port(&text).and_then(|port| {
            if let Some(chip) = d.chips.iter_mut().find(|c| c.port == port) {
                chip.on = true;
                Ok(port)
            } else if d.chips.len() >= MAX_PORTS_PER_DEVICE {
                Err(PortError::TooMany)
            } else {
                d.chips.push(Chip { port, on: true });
                Ok(port)
            }
        });
        match result {
            Ok(_) => {
                d.draft = None;
                d.error = None;
            }
            Err(e) => d.error = Some(e),
        }
        result
    }

    /// The role to ask for: an owner, or a guest with the chosen ports.
    /// `None` for a guest with no port chosen (the button stays off).
    pub fn role(&self) -> Option<Role> {
        match self.audience {
            Audience::Owner => Some(Role::Owner),
            Audience::Guest => {
                let access: Vec<(DeviceId, BTreeSet<u16>)> = self
                    .devices
                    .iter()
                    .map(|d| (d.id, d.selected()))
                    .filter(|(_, ports)| !ports.is_empty())
                    .collect();
                (!access.is_empty()).then(|| Role::guest(access))
            }
        }
    }

    /// The sentence under the ports: what the code will allow.
    pub fn summary(&self, t: &Texts) -> String {
        if self.audience == Audience::Owner {
            return t.t("invites.summary.owner");
        }
        let chosen: Vec<(&str, BTreeSet<u16>)> = self
            .devices
            .iter()
            .map(|d| (d.name.as_str(), d.selected()))
            .filter(|(_, ports)| !ports.is_empty())
            .collect();
        match chosen.as_slice() {
            [] => t.t("invites.summary.none"),
            [(device, ports)] if ports.len() == 1 => t.tf(
                "invites.summary.one_port",
                &[
                    ("device", device),
                    ("port", &ports.iter().next().unwrap().to_string()),
                ],
            ),
            [(device, ports)] => {
                let list: Vec<String> = ports.iter().map(u16::to_string).collect();
                t.tf(
                    "invites.summary.ports",
                    &[("device", device), ("ports", &join_names(t, &list))],
                )
            }
            many => {
                let names: Vec<String> = many.iter().map(|(n, _)| n.to_string()).collect();
                t.tf(
                    "invites.summary.devices",
                    &[("devices", &join_names(t, &names))],
                )
            }
        }
    }
}

// ------------------------------------------------------------ the lists

/// What the coordinator said at the last refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub peers: proto::PeersResponse,
    /// Empty for a guest (it may not list invites).
    pub invites: Vec<InviteInfo>,
}

impl Snapshot {
    /// Device names by id (this device and every peer).
    pub fn names(&self) -> BTreeMap<DeviceId, String> {
        std::iter::once(&self.peers.me)
            .chain(self.peers.peers.iter().map(|p| &p.device))
            .map(|d| (d.device_id, d.name.clone()))
            .collect()
    }

    /// Owner devices for the form: this device first, then by name.
    pub fn owners(&self) -> Vec<(DeviceId, String)> {
        let me = &self.peers.me;
        let mut others: Vec<(DeviceId, String)> = self
            .peers
            .peers
            .iter()
            .filter(|p| p.device.role.is_owner())
            .map(|p| (p.device.device_id, p.device.name.clone()))
            .collect();
        others.sort_by(|a, b| {
            a.1.to_lowercase()
                .cmp(&b.1.to_lowercase())
                .then(a.0.cmp(&b.0))
        });
        let mut list = Vec::new();
        if me.role.is_owner() {
            list.push((me.device_id, me.name.clone()));
        }
        list.extend(others);
        list
    }

    /// Guest `id`'s ports per owner device; `None` when no such guest is in
    /// the network.
    pub fn guest_access(&self, id: DeviceId) -> Option<&GuestAccess> {
        guest_access(&self.peers, id)
    }

    /// Is invite `id` still waiting to be used at `now`?
    pub fn is_pending(&self, id: u64, now: u64) -> Option<bool> {
        self.invites
            .iter()
            .find(|i| i.id == id)
            .map(|i| is_pending(i, now))
    }
}

/// Guest `id`'s ports per owner device in the coordinator's answer.
pub fn guest_access(peers: &proto::PeersResponse, id: DeviceId) -> Option<&GuestAccess> {
    peers
        .peers
        .iter()
        .find(|p| p.device.device_id == id)
        .and_then(|p| match &p.device.role {
            Role::Guest { access } => Some(access),
            Role::Owner => None,
        })
}

fn is_pending(invite: &InviteInfo, now: u64) -> bool {
    invite.state == InviteState::Pending && invite.expires_at > now as i64
}

/// A row of "Pendientes".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRow {
    pub id: u64,
    /// "Para una persona amiga" / "Para un equipo tuyo".
    pub title: String,
    /// "Minecraft en ArcadiaPC · recién creada".
    pub subtitle: String,
    /// "vence en 24 h".
    pub left: String,
    /// The invite whose code the card shows: highlighted.
    pub fresh: bool,
}

/// A row of "Personas invitadas".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestRow {
    pub id: DeviceId,
    pub name: String,
    /// The virtual IP, "100.64.0.9".
    pub subtitle: String,
    pub access: GuestAccess,
    /// Its ports per owner device, as chips (Minecraft first): every owner
    /// device, this one first, then any other the access names.
    pub devices: Vec<DeviceAccess>,
}

/// The chips of a guest with `access`; `draft` is the open "+ Otro puerto"
/// field, if it is this guest's.
fn guest_devices(
    t: &Texts,
    access: &GuestAccess,
    owners: &[(DeviceId, String)],
    draft: Option<&GuestDraft>,
) -> Vec<DeviceAccess> {
    let unknown = access
        .iter()
        .filter(|(id, ports)| !ports.is_empty() && !owners.iter().any(|(o, _)| o == *id))
        .map(|(id, _)| (*id, device_name(t, &BTreeMap::new(), *id)));
    owners
        .iter()
        .cloned()
        .chain(unknown)
        .map(|(id, name)| {
            let mut ports: Vec<u16> = access.get(&id).into_iter().flatten().copied().collect();
            ports.sort_by_key(|p| (*p != MINECRAFT_PORT, *p));
            let draft = draft.filter(|d| d.device == id);
            DeviceAccess {
                id,
                name,
                chips: ports
                    .into_iter()
                    .map(|port| Chip { port, on: true })
                    .collect(),
                draft: draft.map(|d| d.text.clone()),
                error: draft.and_then(|d| d.error),
            }
        })
        .collect()
}

/// Pending invites, newest first (used, expired and revoked ones are left
/// out, as in the mockup). `fresh` is the invite whose code is on screen.
pub fn pending_rows(t: &Texts, snap: &Snapshot, now: u64, fresh: Option<u64>) -> Vec<PendingRow> {
    let names = snap.names();
    let name = |id: DeviceId| device_name(t, &names, id);
    let mut invites: Vec<&InviteInfo> =
        snap.invites.iter().filter(|i| is_pending(i, now)).collect();
    invites.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    invites
        .into_iter()
        .map(|i| PendingRow {
            id: i.id,
            title: t.t(if i.role.is_owner() {
                "invites.pending.owner"
            } else {
                "invites.pending.guest"
            }),
            subtitle: format!(
                "{} · {}",
                access_text(t, &i.role, &name),
                created_text(t, i.created_at, now)
            ),
            left: time_left(t, i.expires_at, now),
            fresh: Some(i.id) == fresh,
        })
        .collect()
}

/// Guest devices, by name; `draft` is the open "+ Otro puerto" field.
pub fn guest_rows(t: &Texts, snap: &Snapshot, draft: Option<&GuestDraft>) -> Vec<GuestRow> {
    let owners = snap.owners();
    let mut rows: Vec<GuestRow> = snap
        .peers
        .peers
        .iter()
        .filter_map(|p| match &p.device.role {
            Role::Guest { access } => Some((&p.device, access)),
            Role::Owner => None,
        })
        .map(|(d, access)| GuestRow {
            id: d.device_id,
            name: d.name.clone(),
            subtitle: d.virtual_ip.to_string(),
            access: access.clone(),
            devices: guest_devices(t, access, &owners, draft.filter(|x| x.guest == d.device_id)),
        })
        .collect();
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.id.cmp(&b.id))
    });
    rows
}

/// Should the nav show "Invitaciones"? Only on an owner device: the live
/// answer from the coordinator wins over `status.json`; unknown hides it.
pub fn nav_visible(status_role: Option<&Role>, live_role: Option<&Role>) -> bool {
    live_role.or(status_role).is_some_and(Role::is_owner)
}

// -------------------------------------------------------------- problems

/// What went wrong talking to the coordinator, as the screen tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// `no_public_address`: no `public_address` and no DuckDNS name.
    NoPublicAddress,
    /// `invalid_access`: bad ports or devices in the guest invite.
    InvalidAccess,
    /// `forbidden`: this device is a guest.
    Forbidden,
    /// No connection, timeout, broken connection.
    Network,
    /// The coordinator's certificate is not the pinned one.
    Certificate,
    /// `unauthorized`: the coordinator no longer knows this device.
    Unauthorized,
    /// `not_found`: the invite or device is gone already.
    NotFound,
    /// `invite_used`: revoking a used invite.
    InviteUsed,
    /// `last_owner`, `remove_self`.
    LastOwner,
    RemoveSelf,
    /// `not_a_guest`: an owner device has no ports to change.
    NotAGuest,
    /// The port asked away turned out to be the guest's last one, so
    /// nothing was changed (no code: the app checks before asking).
    LastPort,
    /// The coordinator does not know the call that changes ports: it is
    /// older than 0.2.0.
    OldCoordinator,
    /// Anything else (internal errors, odd answers, newer codes).
    Other,
}

impl Problem {
    pub fn of(e: &CoordError) -> Problem {
        match e {
            CoordError::Refused { code, .. } => match code {
                ErrorCode::NoPublicAddress => Problem::NoPublicAddress,
                ErrorCode::InvalidAccess => Problem::InvalidAccess,
                ErrorCode::Forbidden => Problem::Forbidden,
                ErrorCode::Unauthorized => Problem::Unauthorized,
                ErrorCode::NotFound => Problem::NotFound,
                ErrorCode::InviteUsed => Problem::InviteUsed,
                ErrorCode::LastOwner => Problem::LastOwner,
                ErrorCode::RemoveSelf => Problem::RemoveSelf,
                ErrorCode::NotAGuest => Problem::NotAGuest,
                _ => Problem::Other,
            },
            CoordError::Resolve { .. } | CoordError::Connect { .. } | CoordError::Io(_) => {
                Problem::Network
            }
            CoordError::WrongCertificate => Problem::Certificate,
            CoordError::BadAddress(_)
            | CoordError::BadFingerprint
            | CoordError::Tls(_)
            | CoordError::BadResponse(_) => Problem::Other,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Problem::NoPublicAddress => "invites.error.no_public_address",
            Problem::InvalidAccess => "invites.error.invalid_access",
            Problem::Forbidden => "invites.error.forbidden",
            Problem::Network => "invites.error.network",
            Problem::Certificate => "invites.error.certificate",
            Problem::Unauthorized => "invites.error.unauthorized",
            Problem::NotFound => "invites.error.not_found",
            Problem::InviteUsed => "invites.error.invite_used",
            Problem::LastOwner => "invites.error.last_owner",
            Problem::RemoveSelf => "invites.error.remove_self",
            Problem::NotAGuest => "invites.error.not_a_guest",
            Problem::LastPort => "invites.error.last_port",
            Problem::OldCoordinator => "invites.error.old_coordinator",
            Problem::Other => "invites.error.other",
        }
    }

    /// The message; `address` is the coordinator's `host:port`.
    pub fn text(self, t: &Texts, address: &str) -> String {
        t.tf(
            self.key(),
            &[
                ("address", address),
                ("max", &MAX_PORTS_PER_DEVICE.to_string()),
                (
                    "command",
                    "ArcadiaNexusCoord.exe address set example.duckdns.org:8443",
                ),
            ],
        )
    }
}

/// Why the window cannot manage invites at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// No `device.toml` or no coordinator in `config.toml`: not joined.
    NotJoined,
    /// `device.toml` exists but this Windows user may not read it.
    NoAccess { path: String },
    /// A file is damaged or holds no usable coordinator.
    Damaged { path: String },
}

impl Unavailable {
    /// Title and body of the notice.
    pub fn texts(&self, t: &Texts) -> (String, String) {
        match self {
            Unavailable::NotJoined => (
                t.t("invites.unavailable.not_joined.title"),
                t.t("invites.unavailable.not_joined.body"),
            ),
            Unavailable::NoAccess { path } => (
                t.t("invites.unavailable.no_access.title"),
                t.tf("invites.unavailable.no_access.body", &[("path", path)]),
            ),
            Unavailable::Damaged { path } => (
                t.t("invites.unavailable.damaged.title"),
                t.tf("invites.unavailable.damaged.body", &[("path", path)]),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use nexus_core::identity::PublicKey;
    use nexus_core::proto::{DeviceRecord, Peer, PeersResponse, Reach};
    use std::net::Ipv4Addr;

    fn en() -> Texts {
        Texts::new(Lang::En)
    }
    fn es() -> Texts {
        Texts::new(Lang::Es)
    }

    const NOW: u64 = 2_000_000_000;
    const PC: DeviceId = DeviceId(1);
    const LAPTOP: DeviceId = DeviceId(2);

    fn record(id: u64, name: &str, role: Role) -> DeviceRecord {
        DeviceRecord {
            device_id: DeviceId(id),
            name: name.into(),
            public_key: PublicKey::from_bytes([id as u8; 32]),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        }
    }

    fn peer(id: u64, name: &str, role: Role) -> Peer {
        Peer {
            device: record(id, name, role),
            reach: Reach::All,
        }
    }

    fn invite(id: u64, role: Role, state: InviteState, created_ago: i64) -> InviteInfo {
        let created_at = NOW as i64 - created_ago;
        InviteInfo {
            id,
            role,
            state,
            created_at,
            expires_at: created_at + proto::INVITE_TTL_SECS,
            used_at: None,
            used_by: None,
            used_by_name: None,
            revoked_at: None,
        }
    }

    fn minecraft_on(device: DeviceId) -> Role {
        Role::guest([(device, [MINECRAFT_PORT])])
    }

    /// The mockup's network: ArcadiaPC (this device), Arcadia_Laptop,
    /// guests Pablo and Sofi with Minecraft on the PC; one guest invite
    /// just made, one owner invite from yesterday, plus history.
    fn mockup() -> Snapshot {
        Snapshot {
            peers: PeersResponse {
                me: record(1, "ArcadiaPC", Role::Owner),
                peers: vec![
                    peer(10, "Sofi", minecraft_on(PC)),
                    peer(2, "Arcadia_Laptop", Role::Owner),
                    peer(9, "Pablo", minecraft_on(PC)),
                ],
            },
            invites: vec![
                invite(3, Role::Owner, InviteState::Pending, 21 * 3600),
                invite(4, minecraft_on(PC), InviteState::Pending, 10),
                invite(1, minecraft_on(PC), InviteState::Used, 3 * 86_400),
                invite(2, Role::Owner, InviteState::Revoked, 2 * 86_400),
            ],
        }
    }

    #[test]
    fn time_left_counts_down_the_24_hours() {
        let t = es();
        let at = |left: i64| time_left(&t, NOW as i64 + left, NOW);
        assert_eq!(at(86_400), "vence en 24 h");
        assert_eq!(at(86_399), "vence en 24 h");
        assert_eq!(at(3 * 3600 + 600), "vence en 3 h");
        assert_eq!(at(2 * 3600 + 1799), "vence en 2 h");
        assert_eq!(at(5400), "vence en 2 h");
        assert_eq!(at(5399), "vence en 90 min");
        assert_eq!(at(61), "vence en 2 min");
        assert_eq!(at(60), "vence en 1 min");
        assert_eq!(at(59), "vence en menos de 1 min");
        assert_eq!(at(1), "vence en menos de 1 min");
        assert_eq!(at(0), "vencida");
        assert_eq!(at(-500), "vencida");
        assert_eq!(
            time_left(&en(), NOW as i64 + 86_400, NOW),
            "expires in 24 h"
        );
        assert_eq!(
            time_left(&en(), NOW as i64 + 1500, NOW),
            "expires in 25 min"
        );
        assert_eq!(time_left(&en(), NOW as i64, NOW), "expired");
        // A clock far in the future does not overflow.
        assert_eq!(time_left(&en(), i64::MIN, u64::MAX), "expired");
    }

    #[test]
    fn creation_time_reads_like_the_mockup() {
        let t = es();
        assert_eq!(created_text(&t, NOW as i64 - 10, NOW), "recién creada");
        assert_eq!(created_text(&t, NOW as i64 + 30, NOW), "recién creada");
        assert_eq!(
            created_text(&t, NOW as i64 - 3 * 3600, NOW),
            "creada hace 3 h"
        );
        assert_eq!(created_text(&t, NOW as i64 - 30 * 3600, NOW), "creada ayer");
        assert_eq!(
            created_text(&en(), NOW as i64 - 600, NOW),
            "created 10 min ago"
        );
        assert_eq!(created_text(&en(), NOW as i64, NOW), "just created");
    }

    #[test]
    fn ports_are_parsed_and_checked() {
        assert_eq!(parse_port("25565"), Ok(25565));
        assert_eq!(parse_port("  8080 "), Ok(8080));
        assert_eq!(parse_port("1"), Ok(1));
        assert_eq!(parse_port("65535"), Ok(65535));
        assert_eq!(parse_port("00080"), Ok(80));
        assert_eq!(parse_port(""), Err(PortError::Empty));
        assert_eq!(parse_port("   "), Err(PortError::Empty));
        assert_eq!(parse_port("0"), Err(PortError::OutOfRange));
        assert_eq!(parse_port("65536"), Err(PortError::OutOfRange));
        assert_eq!(
            parse_port("99999999999999999999999"),
            Err(PortError::OutOfRange)
        );
        for bad in ["-1", "+80", "80a", "8 080", "80,81", "0x50", "８０"] {
            assert_eq!(parse_port(bad), Err(PortError::NotANumber), "{bad}");
        }
        // Every error has a sentence in both languages.
        for e in [
            PortError::Empty,
            PortError::NotANumber,
            PortError::OutOfRange,
            PortError::TooMany,
        ] {
            assert_ne!(e.text(&en()), e.key());
            assert_ne!(e.text(&es()), e.text(&en()));
        }
        assert!(PortError::TooMany.text(&es()).contains("32"));
    }

    fn mockup_form() -> Form {
        let mut form = Form::default();
        form.sync_devices(&mockup().owners(), Some(PC));
        form
    }

    #[test]
    fn the_form_starts_with_minecraft_on_this_device() {
        let form = mockup_form();
        assert_eq!(form.audience, Audience::Guest);
        let names: Vec<&str> = form.devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["ArcadiaPC", "Arcadia_Laptop"]);
        assert_eq!(form.devices[0].selected(), BTreeSet::from([25565]));
        assert!(form.devices[1].selected().is_empty());
        assert_eq!(form.devices[1].chips.len(), 1, "Minecraft offered, off");
        assert_eq!(form.role(), Some(minecraft_on(PC)));
        assert_eq!(
            form.summary(&es()),
            "La otra persona solo verá ArcadiaPC y solo podrá entrar por el puerto 25565."
        );
        assert_eq!(form.devices[0].chips[0].label(&es()), "Minecraft · 25565");
    }

    #[test]
    fn chips_toggle_and_typed_ports_are_added_once() {
        let mut form = mockup_form();
        form.toggle(LAPTOP, MINECRAFT_PORT);
        form.open_draft(LAPTOP);
        assert!(form.devices[1].draft.is_some());
        assert!(form.devices[0].draft.is_none());
        form.devices[1].draft = Some("8080".into());
        assert_eq!(form.commit_draft(LAPTOP), Ok(8080));
        assert_eq!(form.devices[1].draft, None);
        assert_eq!(form.devices[1].chips[1].label(&en()), "8080");

        // A bad port keeps the field open with the reason.
        form.open_draft(LAPTOP);
        form.devices[1].draft = Some("70000".into());
        assert_eq!(form.commit_draft(LAPTOP), Err(PortError::OutOfRange));
        assert_eq!(form.devices[1].error, Some(PortError::OutOfRange));
        assert!(form.devices[1].draft.is_some());
        form.close_draft(LAPTOP);
        assert_eq!(form.devices[1].error, None);

        // Typing a port that is there switches it on, no duplicate.
        form.toggle(LAPTOP, 8080);
        form.open_draft(LAPTOP);
        form.devices[1].draft = Some("8080".into());
        assert_eq!(form.commit_draft(LAPTOP), Ok(8080));
        assert_eq!(form.devices[1].chips.len(), 2);
        assert_eq!(
            form.role(),
            Some(Role::guest([
                (PC, vec![25565]),
                (LAPTOP, vec![25565, 8080]),
            ]))
        );
        assert_eq!(
            form.summary(&en()),
            "Your friend will only see ArcadiaPC and Arcadia_Laptop, and on each one only the ports chosen here."
        );
        // Unknown devices and ports change nothing.
        let before = form.clone();
        form.toggle(DeviceId(99), 1);
        form.toggle(PC, 1);
        assert_eq!(form, before);
        assert_eq!(form.commit_draft(DeviceId(99)), Err(PortError::Empty));
    }

    #[test]
    fn at_most_32_ports_per_device() {
        let mut form = mockup_form();
        for port in 1..MAX_PORTS_PER_DEVICE as u16 {
            form.open_draft(PC);
            form.devices[0].draft = Some(port.to_string());
            assert_eq!(form.commit_draft(PC), Ok(port));
        }
        assert_eq!(form.devices[0].chips.len(), MAX_PORTS_PER_DEVICE);
        form.open_draft(PC);
        form.devices[0].draft = Some("40000".into());
        assert_eq!(form.commit_draft(PC), Err(PortError::TooMany));
        // One already there is still fine.
        form.devices[0].draft = Some("5".into());
        assert_eq!(form.commit_draft(PC), Ok(5));
        let Some(Role::Guest { access }) = form.role() else {
            panic!("guest")
        };
        assert_eq!(access[&PC].len(), MAX_PORTS_PER_DEVICE);
    }

    #[test]
    fn a_guest_needs_a_port_an_owner_does_not() {
        let mut form = mockup_form();
        form.toggle(PC, MINECRAFT_PORT);
        assert_eq!(form.role(), None);
        assert_eq!(
            form.summary(&es()),
            "Elige al menos un puerto en uno de tus equipos."
        );
        form.audience = Audience::Owner;
        assert_eq!(form.role(), Some(Role::Owner));
        assert_eq!(
            form.summary(&en()),
            "This device will see and reach all your devices, with full access."
        );
        // Two ports on one device.
        form.audience = Audience::Guest;
        form.toggle(PC, MINECRAFT_PORT);
        form.open_draft(PC);
        form.devices[0].draft = Some("25575".into());
        form.commit_draft(PC).unwrap();
        assert_eq!(
            form.summary(&es()),
            "La otra persona solo verá ArcadiaPC y solo podrá entrar por los puertos 25565 y 25575."
        );
        // Reset: back to a guest with Minecraft on this device; the devices
        // stay.
        form.reset(Some(PC));
        assert_eq!(form, mockup_form());
    }

    #[test]
    fn the_form_follows_the_owner_devices() {
        let mut form = mockup_form();
        form.toggle(LAPTOP, MINECRAFT_PORT);
        // The laptop is renamed, a new owner device joins, the PC leaves.
        form.sync_devices(
            &[(LAPTOP, "Laptop".into()), (DeviceId(5), "Phone".into())],
            Some(PC),
        );
        assert_eq!(form.devices.len(), 2);
        assert_eq!(form.devices[0].name, "Laptop");
        assert_eq!(form.devices[0].selected(), BTreeSet::from([25565]));
        assert!(form.devices[1].selected().is_empty());
        assert_eq!(form.role(), Some(minecraft_on(LAPTOP)));
    }

    #[test]
    fn lists_match_the_mockup() {
        let snap = mockup();
        let t = es();
        let rows = pending_rows(&t, &snap, NOW, Some(4));
        assert_eq!(rows.len(), 2, "used and revoked ones are left out");
        assert_eq!(rows[0].title, "Para una persona amiga");
        assert_eq!(rows[0].subtitle, "Minecraft en ArcadiaPC · recién creada");
        assert_eq!(rows[0].left, "vence en 24 h");
        assert!(rows[0].fresh);
        assert_eq!(rows[1].title, "Para un equipo tuyo");
        assert_eq!(rows[1].subtitle, "Acceso completo · creada hace 21 h");
        assert_eq!(rows[1].left, "vence en 3 h");
        assert!(!rows[1].fresh);

        let guests = guest_rows(&t, &snap, None);
        let names: Vec<&str> = guests.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Pablo", "Sofi"]);
        assert_eq!(guests[0].subtitle, "100.64.0.9");
        assert_eq!(guests[0].id, DeviceId(9));
        assert_eq!(
            chips(&t, &guests[0]),
            ["ArcadiaPC: Minecraft · 25565", "Arcadia_Laptop: "]
        );

        let en_rows = pending_rows(&en(), &snap, NOW, None);
        assert_eq!(en_rows[0].title, "For a friend");
        assert_eq!(en_rows[0].subtitle, "Minecraft on ArcadiaPC · just created");
        assert_eq!(en_rows[1].title, "For one of your devices");
    }

    /// "device: chip, chip" per device of a guest's row.
    fn chips(t: &Texts, row: &GuestRow) -> Vec<String> {
        row.devices
            .iter()
            .map(|d| {
                let labels: Vec<String> = d.chips.iter().map(|c| c.label(t)).collect();
                format!("{}: {}", d.name, labels.join(", "))
            })
            .collect()
    }

    const SOFI: DeviceId = DeviceId(10);

    /// Sofi with two ports on the PC and one on the laptop.
    fn three_ports() -> GuestAccess {
        GuestAccess::from([
            (PC, BTreeSet::from([8080, MINECRAFT_PORT])),
            (LAPTOP, BTreeSet::from([25575])),
        ])
    }

    fn at(device: DeviceId, port: u16) -> GuestPort {
        GuestPort {
            guest: SOFI,
            device,
            port,
        }
    }

    #[test]
    fn guest_rows_show_every_port_per_device() {
        let t = es();
        let mut snap = mockup();
        let mut access = three_ports();
        // A device that is not in the network (any more).
        access.insert(DeviceId(7), BTreeSet::from([80]));
        // An empty entry is no access.
        access.insert(DeviceId(8), BTreeSet::new());
        snap.peers.peers[0].device.role = Role::Guest { access };
        let rows = guest_rows(&t, &snap, None);
        assert_eq!(
            chips(&t, &rows[1]),
            [
                "ArcadiaPC: Minecraft · 25565, 8080",
                "Arcadia_Laptop: 25575",
                "equipo #7: 80"
            ]
        );

        // The open field shows on its guest and device only.
        let mut draft = GuestDraft::new(SOFI, LAPTOP);
        draft.text = "70000".into();
        draft.error = Some(PortError::OutOfRange);
        let rows = guest_rows(&t, &snap, Some(&draft));
        assert!(rows[0].devices.iter().all(|d| d.draft.is_none()));
        assert_eq!(rows[1].devices[0].draft, None);
        assert_eq!(rows[1].devices[1].draft.as_deref(), Some("70000"));
        assert_eq!(rows[1].devices[1].error, Some(PortError::OutOfRange));
    }

    #[test]
    fn one_port_goes_and_the_others_stay() {
        let access = three_ports();
        assert_eq!(
            without_port(&access, PC, MINECRAFT_PORT),
            Without::Keeps(GuestAccess::from([
                (PC, BTreeSet::from([8080])),
                (LAPTOP, BTreeSet::from([25575])),
            ]))
        );
        // A device's only port: the device leaves the access.
        assert_eq!(
            without_port(&access, LAPTOP, 25575),
            Without::Keeps(GuestAccess::from([(
                PC,
                BTreeSet::from([8080, MINECRAFT_PORT])
            )]))
        );
        // Not there: another device's port, an unknown device.
        assert_eq!(without_port(&access, LAPTOP, 8080), Without::NotThere);
        assert_eq!(without_port(&access, DeviceId(7), 8080), Without::NotThere);

        // The last one on every device, empty entries aside.
        let one = GuestAccess::from([
            (PC, BTreeSet::from([MINECRAFT_PORT])),
            (LAPTOP, BTreeSet::new()),
        ]);
        assert_eq!(without_port(&one, PC, MINECRAFT_PORT), Without::Last);
        assert_eq!(
            without_port(&GuestAccess::new(), PC, MINECRAFT_PORT),
            Without::NotThere
        );
    }

    #[test]
    fn one_port_is_added_to_what_is_there() {
        let access = three_ports();
        let more = with_port(&access, LAPTOP, MINECRAFT_PORT).unwrap();
        assert_eq!(more[&LAPTOP], BTreeSet::from([25575, MINECRAFT_PORT]));
        assert_eq!(more[&PC], access[&PC]);
        assert_eq!(with_port(&access, PC, 8080), None, "already there");
        assert_eq!(
            with_port(&GuestAccess::from([(PC, BTreeSet::new())]), LAPTOP, 80),
            Some(GuestAccess::from([(LAPTOP, BTreeSet::from([80]))]))
        );
    }

    #[test]
    fn a_typed_port_for_a_guest_is_checked() {
        let access = three_ports();
        let draft = |text: &str| GuestDraft {
            text: text.into(),
            ..GuestDraft::new(SOFI, PC)
        };
        assert_eq!(draft("9000").port(&access), Ok(Some(at(PC, 9000))));
        assert_eq!(draft("8080").port(&access), Ok(None), "already there");
        assert_eq!(draft("").port(&access), Err(PortError::Empty));
        assert_eq!(draft("0").port(&access), Err(PortError::OutOfRange));
        let full = GuestAccess::from([(PC, (1..=MAX_PORTS_PER_DEVICE as u16).collect())]);
        assert_eq!(draft("9000").port(&full), Err(PortError::TooMany));
        assert_eq!(draft("5").port(&full), Ok(None));
    }

    #[test]
    fn taking_a_port_says_what_goes_and_what_stays() {
        let names = mockup().names();
        let ask = |t: &Texts, access: &GuestAccess, at: GuestPort| {
            port_removal(t, "Sofi", access, at, &|id| device_name(t, &names, id))
        };
        let access = three_ports();
        let r = ask(&es(), &access, at(PC, MINECRAFT_PORT)).unwrap();
        assert!(!r.last);
        assert_eq!(
            r.title,
            "¿Quitar el acceso de Sofi al puerto 25565 en ArcadiaPC?"
        );
        assert_eq!(
            r.body,
            "En unos segundos deja de poder entrar por ese puerto. Conserva: puerto 8080 en \
             ArcadiaPC, puerto 25575 en Arcadia_Laptop."
        );
        let r = ask(&en(), &access, at(LAPTOP, 25575)).unwrap();
        assert_eq!(
            r.title,
            "Remove Sofi's access to port 25575 on Arcadia_Laptop?"
        );
        assert_eq!(
            r.body,
            "That port stops working for them within seconds. They keep: ports 8080, 25565 on \
             ArcadiaPC."
        );

        // The last port: the device goes, with the removal's own words.
        let one = GuestAccess::from([(PC, BTreeSet::from([MINECRAFT_PORT]))]);
        let r = ask(&es(), &one, at(PC, MINECRAFT_PORT)).unwrap();
        assert!(r.last);
        assert_eq!(r.title, "¿Quitar a Sofi de tu red?");
        assert_eq!(
            r.body,
            "El puerto 25565 en ArcadiaPC es el último que puede usar: para quitarlo hay que \
             quitar su equipo de tu red. Su conexión se corta al momento y su código deja de \
             servir."
        );
        assert!(!ask(&en(), &one, at(PC, MINECRAFT_PORT))
            .unwrap()
            .body
            .contains('{'));
        assert_eq!(ask(&es(), &one, at(PC, 8080)), None);
    }

    #[test]
    fn an_open_question_closes_when_its_meaning_changes() {
        let one = GuestAccess::from([(PC, BTreeSet::from([MINECRAFT_PORT]))]);
        let normal = PortConfirm {
            at: at(PC, MINECRAFT_PORT),
            last: false,
        };
        let last = PortConfirm {
            last: true,
            ..normal
        };
        assert!(normal.holds(&three_ports()));
        assert!(!normal.holds(&one), "it became the last port");
        assert!(last.holds(&one));
        assert!(!last.holds(&three_ports()), "another port was added");
        assert!(!normal.holds(&GuestAccess::new()), "gone already");
    }

    #[test]
    fn a_guests_access_is_read_from_the_peers() {
        let snap = mockup();
        assert_eq!(
            snap.guest_access(DeviceId(9)),
            Some(&GuestAccess::from([(PC, BTreeSet::from([MINECRAFT_PORT]))]))
        );
        assert_eq!(snap.guest_access(LAPTOP), None, "an owner device");
        assert_eq!(snap.guest_access(DeviceId(99)), None);
    }

    #[test]
    fn a_pending_invite_past_its_time_leaves_the_list() {
        let snap = mockup();
        let later = NOW + 4 * 3600;
        let rows = pending_rows(&en(), &snap, later, None);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [4]);
        assert_eq!(snap.is_pending(3, later), Some(false));
        assert_eq!(snap.is_pending(4, later), Some(true));
        assert_eq!(snap.is_pending(1, NOW), Some(false));
        assert_eq!(snap.is_pending(77, NOW), None);
    }

    #[test]
    fn access_texts_name_ports_per_device() {
        let snap = mockup();
        let names = snap.names();
        let t = es();
        let name = |id: DeviceId| device_name(&t, &names, id);
        let role = Role::guest([
            (PC, vec![25565]),
            (LAPTOP, vec![8080]),
            (DeviceId(7), vec![80, 443]),
        ]);
        assert_eq!(
            access_text(&t, &role, &name),
            "Minecraft en ArcadiaPC, puerto 8080 en Arcadia_Laptop, puertos 80, 443 en equipo #7"
        );
        assert_eq!(access_text(&t, &Role::default(), &name), "sin acceso");
        assert_eq!(access_text(&t, &Role::Owner, &name), "Acceso completo");
        assert_eq!(
            ports_text(&en(), &BTreeSet::from([25565, 25575])),
            "ports 25565, 25575"
        );
        assert_eq!(
            join_names(&en(), &["A".into(), "B".into(), "C".into()]),
            "A, B and C"
        );
        assert_eq!(join_names(&es(), &["A".into(), "B".into()]), "A y B");
        assert_eq!(join_names(&es(), &[]), "");
    }

    #[test]
    fn owners_list_puts_this_device_first() {
        let snap = mockup();
        assert!(snap.peers.me.role.is_owner());
        assert_eq!(
            snap.owners(),
            vec![
                (PC, "ArcadiaPC".to_string()),
                (LAPTOP, "Arcadia_Laptop".to_string())
            ]
        );
        // A guest's own view: no owner list of its own, no invites.
        let guest = Snapshot {
            peers: PeersResponse {
                me: record(9, "Pablo", minecraft_on(PC)),
                peers: vec![peer(1, "ArcadiaPC", Role::Owner)],
            },
            invites: vec![],
        };
        assert!(!guest.peers.me.role.is_owner());
        assert_eq!(guest.owners(), vec![(PC, "ArcadiaPC".to_string())]);
    }

    #[test]
    fn only_owner_devices_see_the_invites_item() {
        let guest = minecraft_on(PC);
        assert!(nav_visible(Some(&Role::Owner), None));
        assert!(!nav_visible(Some(&guest), None));
        assert!(!nav_visible(None, None));
        assert!(nav_visible(None, Some(&Role::Owner)));
        // The coordinator's live answer wins over the file.
        assert!(!nav_visible(Some(&Role::Owner), Some(&guest)));
        assert!(nav_visible(Some(&guest), Some(&Role::Owner)));
    }

    #[test]
    fn coordinator_errors_become_sentences_never_codes() {
        let refused = |code| CoordError::Refused { status: 400, code };
        let cases = [
            (
                refused(ErrorCode::NoPublicAddress),
                Problem::NoPublicAddress,
            ),
            (refused(ErrorCode::InvalidAccess), Problem::InvalidAccess),
            (refused(ErrorCode::Forbidden), Problem::Forbidden),
            (refused(ErrorCode::Unauthorized), Problem::Unauthorized),
            (refused(ErrorCode::NotFound), Problem::NotFound),
            (refused(ErrorCode::InviteUsed), Problem::InviteUsed),
            (refused(ErrorCode::LastOwner), Problem::LastOwner),
            (refused(ErrorCode::RemoveSelf), Problem::RemoveSelf),
            (refused(ErrorCode::NotAGuest), Problem::NotAGuest),
            (refused(ErrorCode::Internal), Problem::Other),
            (refused(ErrorCode::Unknown), Problem::Other),
            (
                CoordError::Connect {
                    address: "example.duckdns.org:8443".into(),
                    error: "refused".into(),
                },
                Problem::Network,
            ),
            (
                CoordError::Resolve {
                    host: "example.duckdns.org".into(),
                    error: "no such host".into(),
                },
                Problem::Network,
            ),
            (CoordError::Io("timed out".into()), Problem::Network),
            (CoordError::WrongCertificate, Problem::Certificate),
            (CoordError::Tls("alert".into()), Problem::Other),
            (CoordError::BadResponse("x".into()), Problem::Other),
        ];
        let codes = [
            "no_public_address",
            "invalid_access",
            "forbidden",
            "unauthorized",
            "not_found",
            "invite_used",
            "last_owner",
            "remove_self",
            "not_a_guest",
            "internal",
        ];
        for problem in [Problem::LastPort, Problem::OldCoordinator] {
            assert_ne!(problem.text(&en(), ""), problem.key());
            assert_ne!(problem.text(&es(), ""), problem.text(&en(), ""));
        }
        for (error, problem) in cases {
            assert_eq!(Problem::of(&error), problem, "{error}");
            for t in [en(), es()] {
                let text = problem.text(&t, "example.duckdns.org:8443");
                assert_ne!(text, problem.key(), "missing text");
                for code in codes {
                    assert!(!text.contains(code), "{text} shows {code}");
                }
                assert!(!text.contains('{'), "{text}");
            }
        }
        assert!(Problem::Network
            .text(&es(), "example.duckdns.org:8443")
            .contains("example.duckdns.org:8443"));
        assert!(Problem::NoPublicAddress
            .text(&en(), "")
            .contains("address set"));
    }

    #[test]
    fn unavailable_states_explain_themselves() {
        for t in [en(), es()] {
            for u in [
                Unavailable::NotJoined,
                Unavailable::NoAccess {
                    path: "C:\\ProgramData\\Arcadia Nexus\\Agent\\device.toml".into(),
                },
                Unavailable::Damaged {
                    path: "C:\\x\\config.toml".into(),
                },
            ] {
                let (title, body) = u.texts(&t);
                assert!(!title.starts_with("invites."), "{title}");
                assert!(!body.starts_with("invites."), "{body}");
                if let Unavailable::NoAccess { path } | Unavailable::Damaged { path } = &u {
                    assert!(body.contains(path.as_str()));
                }
            }
        }
    }
}
