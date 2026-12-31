//! The send half of [`Lane::Carried`]: a message the relay must never read (claim
//! C-24) rides inside one device's Olm session as `MessageEnvelope::Carried`.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use crate::crypto::{CryptoStore, OlmManager};
use crate::identity::native_identity::NativeKeypair;

use super::types::*;
use super::ws_client::WsCommand;

/// What happens to a message for a device we hold no Olm session with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoSession {
    /// Park it until a session exists (drained with every other queued envelope)
    /// and start a key exchange.
    Queue,
    /// Lose it: a live signal that means nothing once late.
    Drop,
    /// As `Drop`, for a note its device may miss without harm (`NodeHealth`): it leaves
    /// quiet, so a device that went away since we saw it is not woken for it.
    DropQuiet,
    /// Park it without encrypting it now: an Olm frame held back because the save of
    /// the session that encrypted it did not land. A live signal is lost instead.
    Park,
    /// As `Queue`, and with no route seen to the device, the key request goes through the
    /// pinned room (HOL-SEC-286: a member the relay hides and the owner device it asks
    /// see no route to each other). At most one such request per device per
    /// [`PINNED_KEY_REQUEST_GAP`].
    Reach,
}

/// Between two key requests a [`NoSession::Reach`] carry sends through its pinned room.
pub(crate) const PINNED_KEY_REQUEST_GAP: std::time::Duration = std::time::Duration::from_secs(600);

/// Where a quiet pinned key request stamps its gap: apart from the device's own stamp,
/// since the relay drops a quiet one for an away device and a durable carry's request
/// right after must still go. Never a peer id (those are hex).
fn quiet_key_request(device: &str) -> String {
    format!("~quiet:{device}")
}

/// How long the sealing stage waits for the session save an Olm frame needs before it
/// keeps the frame back.
pub(crate) const SAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Saves asked of the node for one MLS frame before the frame is given up.
const MLS_SAVE_TRIES: usize = 3;

/// How long one MLS frame waits for its group state to land, every save and ask
/// together: a disk that never answers holds the sealing stage no longer than this.
const MLS_SAVE_PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// What the sealing stage knows of the MLS saves, so the copies of one ciphertext (the
/// room frame, its offline pushes) and every frame a landed save covers wait once.
pub(crate) struct MlsReleases {
    /// The newest take a landed save holds: the state of every frame encrypted before
    /// it is on disk, as group state only ever moves forward.
    landed: u64,
    /// The take of the last frame given up, so its copies follow it at once.
    given_up: Option<u64>,
    patience: std::time::Duration,
}

impl Default for MlsReleases {
    fn default() -> Self {
        Self { landed: 0, given_up: None, patience: MLS_SAVE_PATIENCE }
    }
}

/// The take of a landed save that holds `saved`'s frame: `saved` itself, or a whole
/// save the node makes after it failed. A save still pending is waited on, never
/// replaced.
async fn mls_save_lands(mut saved: crate::crypto::MlsSaved, node: &super::frame_auth::CarryTx, patience: std::time::Duration) -> Option<u64> {
    let deadline = Instant::now() + patience;
    let mut asks = 0;
    loop {
        match saved.settled(deadline.saturating_duration_since(Instant::now())).await {
            crate::crypto::Saved::Stored => return Some(saved.take()),
            crate::crypto::Saved::Pending => {
                hollow_log!("[HOLLOW-MLS] The save an MLS frame waits on is still not on disk after {patience:?}");
                return None;
            }
            outcome => hollow_log!("[HOLLOW-MLS] The save an MLS frame waits on did not land ({outcome:?}); asking for a whole one"),
        }
        let after = saved.take();
        saved = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if asks == MLS_SAVE_TRIES || left.is_zero() {
                return None;
            }
            asks += 1;
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            if node.send((WsCommand::MlsSaveAgain { after }, done_tx)).is_err() {
                return None;
            }
            match tokio::time::timeout(SAVE_WAIT.min(left), done_rx).await {
                Ok(Ok(answer)) => match answer.into_iter().next() {
                    Some(WsCommand::AfterMlsSave { saved: again, .. }) => break again,
                    _ => return None,
                },
                Ok(Err(_)) => return None,
                // A late answer costs one try; its save, if made, is what the next ask gets.
                Err(_) => hollow_log!("[HOLLOW-MLS] The node did not answer an MLS save ask in time"),
            }
        };
    }
}

/// What the sealing stage sends for `cmd`: a [`WsCommand::AfterSave`] frame once its
/// session save is on disk, nothing when the save failed, was refused or did not land
/// within [`SAVE_WAIT`], in which case its plaintext goes back to the node through
/// `node`, to wait in the resend queue. A [`WsCommand::AfterMlsSave`] frame goes once
/// its save, or a later one, landed; it is lost only when [`MLS_SAVE_TRIES`] whole
/// saves asked after it did not land either, or nothing landed within
/// [`MLS_SAVE_PATIENCE`], and then the channel's sync serves its message. Anything else
/// passes unchanged.
pub(crate) async fn released(cmd: WsCommand, node: &super::frame_auth::CarryTx, mls: &mut MlsReleases) -> Option<WsCommand> {
    if let WsCommand::AfterMlsSave { saved, frame } = cmd {
        let take = saved.take();
        let landed = if take <= mls.landed {
            true
        } else if mls.given_up == Some(take) {
            false
        } else if let Some(landed) = mls_save_lands(saved, node, mls.patience).await {
            mls.landed = mls.landed.max(landed);
            true
        } else {
            mls.given_up = Some(take);
            false
        };
        if !landed {
            hollow_log!("[HOLLOW-SECURITY] Kept back an MLS frame: no save of its group state landed");
        }
        return landed.then_some(*frame);
    }
    let WsCommand::AfterSave { saved, frame, device, plaintext } = cmd else {
        return Some(cmd);
    };
    match saved.settled(SAVE_WAIT).await {
        crate::crypto::Saved::Stored => Some(*frame),
        outcome => {
            hollow_log!("[HOLLOW-SECURITY] Kept back an Olm frame to {device}: its session save did not land ({outcome:?})");
            // Its room goes with it, so the node judges a refusal of that room as it would have.
            let room = match *frame {
                WsCommand::SendDirect { room_code, .. } | WsCommand::SendDirectImage { room_code, .. } => Some(room_code),
                _ => None,
            };
            let park = WsCommand::Carry { device, room, json: plaintext, no_session: NoSession::Park, ticket: None };
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            if node.send((park, done_tx)).is_ok() {
                let _ = tokio::time::timeout(SAVE_WAIT, done_rx).await;
            }
            None
        }
    }
}

/// Carry `msg` to one DEVICE from anywhere that holds the relay sender; the node
/// encrypts it on its next turn (see [`OlmLane::deliver`]). `room` pins the relay
/// room, so a device that is offline gets the frame from the relay's buffer when it
/// next joins it; `None` takes the first room we share with the device.
pub(crate) fn carry(ws_cmd_tx: &WsCmdTx, device: &str, room: Option<&str>, msg: &HavenMessage, no_session: NoSession) {
    if let Some(json) = carried_json(msg) {
        carry_json(ws_cmd_tx, device, room, json, no_session);
    }
}

/// [`carry`] for an envelope already built with [`carried_json`].
pub(crate) fn carry_json(ws_cmd_tx: &WsCmdTx, device: &str, room: Option<&str>, json: String, no_session: NoSession) {
    // A refused server's envelope takes no place in the carry book: a direct send would
    // encrypt it and nothing would ever send it.
    if super::relay_denial::current().refuses_carry(room, &json) {
        return;
    }
    let ticket = WAITING.try_with(|waiting| waiting.borrow_mut().enter(device, &json)).ok();
    let _ = ws_cmd_tx.send(WsCommand::Carry {
        device: device.to_string(),
        room: room.map(str::to_string),
        json,
        no_session,
        ticket,
    });
}

/// Carry `msg` to every online device of our own identity except this one.
/// Returns how many there were.
pub(crate) fn carry_to_own_siblings(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    local_master: &str,
    local_device: &str,
    msg: &HavenMessage,
    no_session: NoSession,
) -> usize {
    let Some(json) = carried_json(msg) else { return 0 };
    let siblings: Vec<String> = super::crypto_handler::online_devices_for(ws_room_peers, local_master)
        .into_iter()
        .filter(|d| d != local_device && super::resolver::is_own_unrevoked_device(d, local_master))
        .collect();
    for device in &siblings {
        carry_json(ws_cmd_tx, device, None, json.clone(), no_session);
    }
    siblings.len()
}

/// [`carry_to_own_siblings`], plus every other device our roster counts through our own
/// inbox: one the relay hides (a phone put away) is in no presence list but still takes
/// frames, and an offline one gets it from the relay's buffer. One copy per device.
pub(crate) fn carry_to_every_own_device(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    local_master: &str,
    local_device: &str,
    msg: &HavenMessage,
) -> usize {
    let Some(json) = carried_json(msg) else { return 0 };
    let present = super::crypto_handler::online_devices_for(ws_room_peers, local_master);
    let own_inbox = format!("inbox:{local_master}");
    let mut sent = 0;
    for device in &present {
        if device != local_device && super::resolver::is_own_unrevoked_device(device, local_master) {
            // The route is fixed now, as the away ones' is: a device gone by delivery
            // would else be parked in our memory, lost if we quit before it returns.
            let room = own_device_room(ws_room_peers, local_master, device);
            carry_json(ws_cmd_tx, device, Some(&room), json.clone(), NoSession::Queue);
            sent += 1;
        }
    }
    for device in super::resolver::devices_for(local_master) {
        if device != local_device && !present.contains(&device) && !super::resolver::is_revoked(&device) {
            carry_json(ws_cmd_tx, &device, Some(&own_inbox), json.clone(), NoSession::Queue);
            sent += 1;
        }
    }
    sent
}

/// The room a carry to our own `device` is pinned to: our own room when it shows the
/// device (every device of ours joins it, a waiting one too), else our inbox. The relay
/// holds a direct for a device gone from a room only while the sender is in it, and
/// replays it when the device joins that room again: a server or DM room we share
/// with the device may be one either of us is leaving.
fn own_device_room(ws_room_peers: &WsRoomPeers, local_master: &str, device: &str) -> String {
    let own = super::roster_book::own_room(local_master);
    if ws_room_peers.get(&own).is_some_and(|peers| peers.contains(device)) {
        own
    } else {
        format!("inbox:{local_master}")
    }
}

/// Carry an envelope to every online device of one identity (a master or a device
/// id), the Olm counterpart of `send_raw_to_identity`. Returns how many there were.
pub(crate) fn carry_to_identity(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    identity: &str,
    json: &str,
    no_session: NoSession,
) -> usize {
    let mut devices = super::crypto_handler::online_devices_for(ws_room_peers, identity);
    if devices.is_empty() && super::crypto_handler::ws_room_for_peer(ws_room_peers, identity).is_some() {
        devices.push(identity.to_string());
    }
    for device in &devices {
        carry_json(ws_cmd_tx, device, None, json.to_string(), no_session);
    }
    devices.len()
}

/// [`carry_to_identity`] for each of `identities` except our own.
pub(crate) fn carry_to_identities<'i>(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    identities: impl IntoIterator<Item = &'i String>,
    local_master: &str,
    json: &str,
    no_session: NoSession,
) {
    for identity in identities {
        if !super::resolver::same_identity(identity, local_master) {
            carry_to_identity(ws_cmd_tx, ws_room_peers, identity, json, no_session);
        }
    }
}

/// `msg` wrapped for the Olm lane, serialized once for a fan-out.
pub(crate) fn carried_json(msg: &HavenMessage) -> Option<String> {
    debug_assert_eq!(msg.lane(), Lane::Carried, "only a Carried-lane message rides the Olm lane");
    serde_json::to_string(&MessageEnvelope::Carried {
        msg: Box::new(msg.clone()),
        at_ms: super::frame_auth::seal_stamp_ms(),
    })
    .ok()
}

/// Most envelopes parked for one device: a device that never answers a key exchange
/// must not grow the queue forever. Our own DM copies for a friend away ride this queue
/// too, so it holds a real backlog (256 dropped copies of a 300-DM absence); the total
/// caps below are what bound memory.
pub(crate) const QUEUE_CAP: usize = 2048;

/// Most envelopes the whole resend queue keeps, and their bytes; past either the
/// identity holding the most gives up its oldest (`bound_queue`).
const QUEUE_TOTAL_CAP: usize = 8192;
const QUEUE_BYTES_CAP: usize = 32 * 1024 * 1024;

/// Keep the resend queue bounded after `device`'s entry grew: its own cap first, then
/// the whole queue's, so no one identity's backlog (devices are free) pushes out
/// another's.
pub(crate) fn bound_queue(pending_messages: &mut HashMap<String, Vec<String>>, device: &str) {
    if let Some(queue) = pending_messages.get_mut(device)
        && queue.len() > QUEUE_CAP
    {
        let over = queue.len() - QUEUE_CAP;
        queue.drain(..over);
        hollow_log!("[HOLLOW-CRYPTO] The resend queue for {device} is full: {over} oldest lost");
    }
    let mut count: usize = pending_messages.values().map(Vec::len).sum();
    let mut bytes: usize = pending_messages.values().flatten().map(String::len).sum();
    while count > QUEUE_TOTAL_CAP || bytes > QUEUE_BYTES_CAP {
        let weights = pending_messages.iter().map(|(d, q)| (d, q.iter().map(String::len).sum()));
        let Some(heavy) = heaviest(weights) else { break };
        let Some(queue) = pending_messages.get_mut(&heavy) else { break };
        if !queue.is_empty() {
            let gone = queue.remove(0);
            count -= 1;
            bytes -= gone.len();
            hollow_log!("[HOLLOW-CRYPTO] The resend queue is full: one frame for {heavy} is lost");
        }
        if queue.is_empty() {
            pending_messages.remove(&heavy);
        }
    }
}

tokio::task_local! {
    /// The node's carried frames that hold a wire slot and have not been delivered.
    static WAITING: RefCell<Waiting>;
}

/// Most waiting carried frames a node tracks; past it the oldest is encrypted when
/// it is reached, unordered against direct sends.
const WAITING_CAP: usize = 4096;

#[derive(Default)]
struct Waiting {
    next_ticket: u64,
    carries: VecDeque<WaitingCarry>,
}

/// A carried frame between its queueing and its delivery, with its ciphertext once a
/// direct send to the same device had to encrypt it first.
struct WaitingCarry {
    ticket: u64,
    device: String,
    json: String,
    sealed: Option<(usize, Vec<u8>)>,
}

impl Waiting {
    fn enter(&mut self, device: &str, json: &str) -> u64 {
        if self.carries.len() >= WAITING_CAP {
            self.carries.pop_front();
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.carries.push_back(WaitingCarry { ticket, device: device.to_string(), json: json.to_string(), sealed: None });
        ticket
    }

    fn take(&mut self, ticket: u64) -> Option<WaitingCarry> {
        let at = self.carries.iter().position(|c| c.ticket == ticket)?;
        self.carries.remove(at)
    }
}

/// Run a node loop with its own book of waiting carried frames ([`encrypt_in_turn`])
/// and of routes for frames that wait in its resend queue ([`RouteBook`]).
pub(crate) fn with_carry_book<F: std::future::Future>(loop_: F) -> impl std::future::Future<Output = F::Output> {
    WAITING.scope(RefCell::new(Waiting::default()), ROUTES.scope(RefCell::new(RouteBook::default()), loop_))
}

tokio::task_local! {
    /// The node's frames that wait for a route: pinned rooms of parked carries, and
    /// frames that found no room to the device when they were due.
    static ROUTES: RefCell<RouteBook>;
}

/// Most entries of each kind a [`RouteBook`] keeps; past it the device with the most
/// gives up its oldest, so no one peer's backlog pushes out another's.
const ROUTE_ENTRIES_CAP: usize = 4096;

/// Most bytes of held frames a [`RouteBook`] keeps, evicted the same way.
const HELD_BYTES_CAP: usize = 16 * 1024 * 1024;

/// What a node keeps so a frame waiting in its resend queue is never lost for want of
/// a room: the room a carry pinned (a hidden peer's server room, an offline device's
/// inbox) is lost when the carry parks for a key exchange, and a frame due for a device
/// we share no room with yet (a key bundle that beat the room's presence) has nowhere
/// to go. Pins go out with the frame; held frames go back into the queue drain.
#[derive(Default)]
struct RouteBook {
    /// Per device: the frame's digest, its room, and whether it leaves quiet there.
    pins: HashMap<String, VecDeque<([u8; 32], String, bool)>>,
    pin_count: usize,
    held: HashMap<String, VecDeque<String>>,
    held_count: usize,
    held_bytes: usize,
}

fn frame_digest(json: &str) -> [u8; 32] {
    use sha2::Digest as _;
    sha2::Sha256::digest(json.as_bytes()).into()
}

/// Of `(device, weight)`, the heaviest device of the IDENTITY whose devices weigh the
/// most (fair eviction: devices are free, so a share is an identity's).
fn heaviest<'a>(weights: impl Iterator<Item = (&'a String, usize)>) -> Option<String> {
    let weights: Vec<(&String, String, usize)> = weights.map(|(d, w)| (d, super::resolver::resolve(d), w)).collect();
    let mut by_identity: HashMap<&str, usize> = HashMap::new();
    for (_, identity, w) in &weights {
        *by_identity.entry(identity.as_str()).or_default() += w;
    }
    let identity = by_identity.into_iter().max_by_key(|(id, w)| (*w, std::cmp::Reverse(*id)))?.0;
    weights
        .iter()
        .filter(|(_, id, _)| id == identity)
        .max_by_key(|(d, _, w)| (*w, std::cmp::Reverse(*d)))
        .map(|(d, _, _)| (*d).clone())
}

impl RouteBook {
    fn pin(&mut self, device: &str, json: &str, room: &str, quiet: bool) {
        let digest = frame_digest(json);
        let queue = self.pins.entry(device.to_string()).or_default();
        if queue.iter().any(|(d, r, _)| *d == digest && r == room) {
            return;
        }
        queue.push_back((digest, room.to_string(), quiet));
        self.pin_count += 1;
        while self.pin_count > ROUTE_ENTRIES_CAP {
            let Some(device) = heaviest(self.pins.iter().map(|(d, q)| (d, q.len()))) else { break };
            self.take_pin_at(&device, 0);
        }
    }

    fn pinned(&self, device: &str, json: &str) -> Option<usize> {
        let digest = frame_digest(json);
        self.pins.get(device)?.iter().position(|(d, _, _)| *d == digest)
    }

    fn take_pin_at(&mut self, device: &str, at: usize) -> Option<(String, bool)> {
        let queue = self.pins.get_mut(device)?;
        let (_, room, quiet) = queue.remove(at)?;
        self.pin_count -= 1;
        if queue.is_empty() {
            self.pins.remove(device);
        }
        Some((room, quiet))
    }

    fn hold(&mut self, device: &str, json: &str) {
        self.held.entry(device.to_string()).or_default().push_back(json.to_string());
        self.held_count += 1;
        self.held_bytes += json.len();
        while self.held_count > ROUTE_ENTRIES_CAP || self.held_bytes > HELD_BYTES_CAP {
            let Some(device) = heaviest(self.held.iter().map(|(d, q)| (d, q.iter().map(String::len).sum()))) else { break };
            let Some(queue) = self.held.get_mut(&device) else { break };
            if let Some(gone) = queue.pop_front() {
                self.held_count -= 1;
                self.held_bytes -= gone.len();
                hollow_log!("[HOLLOW-CRYPTO] The frames waiting for a route are full: one for {device} is lost");
            }
            if queue.is_empty() {
                self.held.remove(&device);
            }
        }
    }

    fn take_held(&mut self, device: &str) -> Vec<String> {
        let Some(queue) = self.held.remove(device) else { return Vec::new() };
        self.held_count -= queue.len();
        self.held_bytes -= queue.iter().map(String::len).sum::<usize>();
        queue.into()
    }
}

/// Remember that the carry `json` to `device`, parked for want of a session, was pinned
/// to `room`, and whether it leaves there quiet (`OlmFrame::direct_as`).
pub(crate) fn pin_parked(device: &str, json: &str, room: &str, quiet: bool) {
    let _ = ROUTES.try_with(|book| book.borrow_mut().pin(device, json, room, quiet));
}

/// Whether a parked frame to `device` carries a pinned room.
pub(crate) fn has_pin(device: &str, json: &str) -> bool {
    ROUTES.try_with(|book| book.borrow().pinned(device, json).is_some()).unwrap_or(false)
}

/// The room a parked frame to `device` was pinned to and whether it leaves there quiet,
/// given up as it is sent.
pub(crate) fn take_pin(device: &str, json: &str) -> Option<(String, bool)> {
    ROUTES
        .try_with(|book| {
            let mut book = book.borrow_mut();
            let at = book.pinned(device, json)?;
            book.take_pin_at(device, at)
        })
        .ok()
        .flatten()
}

/// Keep a frame due for `device` with no room to send it in, unencrypted, for the next
/// drain of its resend queue. False when no book runs here (the frame is lost).
pub(crate) fn hold_unrouted(device: &str, json: &str) -> bool {
    ROUTES.try_with(|book| book.borrow_mut().hold(device, json)).is_ok()
}

/// The frames held for `device` by [`hold_unrouted`], oldest first, taken out.
pub(crate) fn take_held(device: &str) -> Vec<String> {
    ROUTES.try_with(|book| book.borrow_mut().take_held(device)).unwrap_or_default()
}

/// Olm-encrypt a direct frame to `device` after the carried frames queued for it
/// before it. Those go out first, and a receiver keeps only 40 message keys for
/// frames that arrive behind later ones, so the ratchet must follow the wire.
pub(crate) fn encrypt_in_turn(olm: &mut OlmManager, device: &str, plaintext: &[u8]) -> Result<(usize, Vec<u8>), String> {
    let _ = WAITING.try_with(|waiting| {
        for carry in waiting.borrow_mut().carries.iter_mut().filter(|c| c.device == device && c.sealed.is_none()) {
            match olm.encrypt(device, carry.json.as_bytes()) {
                Ok(sealed) => carry.sealed = Some(sealed),
                Err(_) => break,
            }
        }
    });
    olm.encrypt(device, plaintext)
}

/// Devices whose node leaves its waiting carried frames alone, as a busy event loop does.
#[cfg(test)]
static HELD_LANES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// TEST-ONLY: stop or restart the node of `device` taking carried frames.
#[cfg(test)]
pub(crate) fn hold_carry_lane(device: &str, held: bool) {
    let mut lanes = HELD_LANES.lock().unwrap_or_else(|e| e.into_inner());
    lanes.retain(|d| d != device);
    if held {
        lanes.push(device.to_string());
    }
}

/// Whether the node of `device` takes its next carried frame now; always, outside tests.
pub(crate) fn carry_lane_open(device: &str) -> bool {
    #[cfg(test)]
    {
        !HELD_LANES.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|d| d == device)
    }
    #[cfg(not(test))]
    {
        let _ = device;
        true
    }
}

/// The event loop's half: the state one [`WsCommand::Carry`](super::ws_client::WsCommand::Carry)
/// needs, borrowed for one delivery.
pub(crate) struct OlmLane<'a> {
    olm: &'a mut OlmManager,
    crypto_store: &'a CryptoStore,
    ws_room_peers: &'a WsRoomPeers,
    pending_messages: &'a mut HashMap<String, Vec<String>>,
    key_request_in_flight: &'a mut HashMap<String, Instant>,
    device_keypair: &'a NativeKeypair,
    device_peer_id: &'a str,
}

impl<'a> OlmLane<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        olm: &'a mut OlmManager,
        crypto_store: &'a CryptoStore,
        ws_room_peers: &'a WsRoomPeers,
        pending_messages: &'a mut HashMap<String, Vec<String>>,
        key_request_in_flight: &'a mut HashMap<String, Instant>,
        device_keypair: &'a NativeKeypair,
        device_peer_id: &'a str,
    ) -> Self {
        Self { olm, crypto_store, ws_room_peers, pending_messages, key_request_in_flight, device_keypair, device_peer_id }
    }

    /// Encrypt one carried envelope to `device` and return the frames to send in its
    /// place. A device in no room we share, with no `room` pinned, is treated like one
    /// without a session.
    pub(crate) fn deliver(&mut self, device: &str, room: Option<&str>, json: &str, no_session: NoSession, ticket: Option<u64>) -> Vec<WsCommand> {
        // Refused since it was queued: its place in the book goes, nothing is encrypted.
        if super::relay_denial::current().refuses_carry(room, json) {
            if let Some(ticket) = ticket {
                let _ = WAITING.try_with(|waiting| waiting.borrow_mut().take(ticket));
            }
            return Vec::new();
        }
        if no_session == NoSession::Park {
            let live = serde_json::from_str::<MessageEnvelope>(json).is_ok_and(|env| env.live_only());
            if !live && !self.pending_messages.get(device).is_some_and(|queue| queue.iter().any(|q| q == json)) {
                self.park(device, json);
                if let Some(room) = room {
                    pin_parked(device, json, room, false);
                }
            }
            return Vec::new();
        }
        // A direct send queued behind this carry may have encrypted it already.
        let sealed = ticket
            .and_then(|ticket| WAITING.try_with(|waiting| waiting.borrow_mut().take(ticket)).ok().flatten())
            .and_then(|carry| carry.sealed);
        let online = super::crypto_handler::send_room_for_peer(self.ws_room_peers, device);
        let pinned = room.map(str::to_string);
        let room = pinned.clone().or(online.clone());
        // A reach into a pinned room may find the device away; a live-only carry parked
        // there would be dropped unread when it comes back, and its deposit would wake a
        // phone for nothing.
        let quiet = matches!(no_session, NoSession::Reach | NoSession::DropQuiet)
            && serde_json::from_str::<MessageEnvelope>(json).is_ok_and(|env| env.live_only());
        if self.olm.has_session(device)
            && let Some(room) = room
        {
            match sealed.map_or_else(|| self.olm.encrypt(device, json.as_bytes()), Ok) {
                Ok((msg_type, ciphertext)) => {
                    let frame = super::crypto_handler::olm_frame(self.olm, self.crypto_store, device, msg_type, &ciphertext, json);
                    return vec![frame.direct_as(room, quiet)];
                }
                Err(e) => hollow_log!("[HOLLOW-CRYPTO] Olm lane encrypt to {device} failed: {e}"),
            }
        }
        // A parked carry keeps its pinned room for its drain (a device the relay hides
        // from us has no other route).
        let drops = matches!(no_session, NoSession::Drop | NoSession::DropQuiet);
        if !drops
            && let Some(pin) = &pinned
        {
            pin_parked(device, json, pin, quiet);
        }
        if drops {
            return Vec::new();
        }
        self.park(device, json);
        let since = self.key_request_in_flight.get(device).map(|t| t.elapsed());
        let fresh = since.is_some_and(|t| t < std::time::Duration::from_secs(10));
        let in_gap = |since: Option<std::time::Duration>| since.is_some_and(|t| t < PINNED_KEY_REQUEST_GAP);
        let gapped = in_gap(since) || (quiet && in_gap(self.key_request_in_flight.get(&quiet_key_request(device)).map(|t| t.elapsed())));
        let key_room = match (online, pinned) {
            (Some(room), _) => Some((room, false)),
            (None, Some(room)) if no_session == NoSession::Reach && !gapped => Some((room, quiet)),
            _ => None,
        };
        match key_room {
            Some((room, quiet)) if !fresh && !self.olm.has_session(device) => {
                let stamp = if quiet { quiet_key_request(device) } else { device.to_string() };
                self.key_request_in_flight.insert(stamp, Instant::now());
                let request = super::crypto_handler::signed_key_request(self.device_keypair, self.device_peer_id, device);
                vec![WsCommand::SendDirect {
                    room_code: room,
                    target_peer: device.to_string(),
                    data: serde_json::to_vec(&request).unwrap_or_default(),
                    quiet,
                }]
            }
            _ => Vec::new(),
        }
    }

    fn park(&mut self, device: &str, json: &str) {
        self.pending_messages.entry(device.to_string()).or_default().push(json.to_string());
        bound_queue(self.pending_messages, device);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alice and Bob with a session both have read on.
    fn established() -> (OlmManager, OlmManager) {
        let (mut alice, mut bob) = (OlmManager::new(), OlmManager::new());
        let key = bob.generate_one_time_key();
        alice.create_outbound_session("bob", &bob.identity_key_base64(), &key).unwrap();
        let (_, hello) = alice.encrypt("bob", b"hello").unwrap();
        bob.open_prekey("alice", &alice.identity_key_base64(), &hello, "bob").unwrap();
        let (kind, reply) = bob.encrypt("alice", b"reply").unwrap();
        alice.decrypt("bob", kind, &reply).unwrap();
        (alice, bob)
    }

    /// A carried change is judged by min(its stamp, its frame's seal): both must rise.
    #[test]
    fn carried_stamps_strictly_increase_within_a_millisecond() {
        let msg = HavenMessage::StatusUpdate { status: "x".into() };
        let stamps: Vec<i64> = (0..200)
            .map(|_| match serde_json::from_str(&carried_json(&msg).unwrap()).unwrap() {
                MessageEnvelope::Carried { at_ms, .. } => at_ms,
                _ => unreachable!(),
            })
            .collect();
        assert!(stamps.windows(2).all(|w| w[1] > w[0]), "two carried envelopes shared a stamp: {stamps:?}");
    }

    #[tokio::test]
    async fn a_direct_burst_encrypts_the_carries_queued_before_it_first() {
        with_carry_book(async {
            let (mut alice, mut bob) = established();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            carry_json(&tx, "bob", None, "carried".to_string(), NoSession::Queue);
            carry_json(&tx, "carol", None, "for carol".to_string(), NoSession::Queue);
            let Ok(WsCommand::Carry { ticket: Some(ticket), .. }) = rx.try_recv() else {
                panic!("a carry queued in the node loop holds a ticket");
            };

            let burst: Vec<_> = (0..60).map(|i| encrypt_in_turn(&mut alice, "bob", format!("d{i}").as_bytes()).unwrap()).collect();
            let carried = WAITING.with(|waiting| waiting.borrow_mut().take(ticket)).and_then(|carry| carry.sealed);
            let carried = carried.expect("the carried frame was encrypted before the burst");
            assert!(
                WAITING.with(|waiting| waiting.borrow().carries.iter().all(|carry| carry.sealed.is_none())),
                "another device's carry waits for its own turn"
            );

            // Bob reads them in wire order: the carried frame, then the burst.
            for (i, (kind, ciphertext)) in std::iter::once(carried).chain(burst).enumerate() {
                assert!(bob.decrypt("alice", kind, &ciphertext).is_ok(), "frame {i} on the wire did not decrypt");
            }
        })
        .await;
    }

    /// Reviewer scope (HOL-SEC-286 key requests): with no session and no route seen, only a
    /// `Reach` carry asks for keys through its pinned room, at most once per device per
    /// `PINNED_KEY_REQUEST_GAP`; a `Queue` carry never does.
    #[tokio::test]
    async fn a_reach_carry_asks_for_keys_through_its_pinned_room_once_per_gap() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lane.db").to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6d".repeat(32)).unwrap();
        let mut olm = OlmManager::new();
        let peers = WsRoomPeers::default();
        let (mut pending, mut in_flight) = (HashMap::new(), HashMap::new());
        let kp = NativeKeypair::from_secret_bytes(&[7u8; 32]);
        let me = kp.peer_id();
        let live = carried_json(&HavenMessage::StatusUpdate { status: "x".into() }).unwrap();
        let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
        let mut lane = OlmLane::new(&mut olm, &store, &peers, &mut pending, &mut in_flight, &kp, &me);
        let key_requests = |out: &[WsCommand]| out.iter().filter(|c| matches!(c, WsCommand::SendDirect { room_code, target_peer, .. } if room_code == "srv" && target_peer == "bob")).count();
        // A quiet (live-only) request keeps its gap under its own stamp.
        for (json, stamp) in [(&live, quiet_key_request("bob")), (&durable, "bob".to_string())] {
            lane.key_request_in_flight.clear();
            assert_eq!(key_requests(&lane.deliver("bob", Some("srv"), json, NoSession::Queue, None)), 0, "a queued carry with no route asks nobody");
            assert_eq!(key_requests(&lane.deliver("bob", Some("srv"), json, NoSession::Reach, None)), 1, "a reach carry asks through its pinned room");
            lane.key_request_in_flight.insert(stamp.clone(), Instant::now() - std::time::Duration::from_secs(60));
            assert_eq!(key_requests(&lane.deliver("bob", Some("srv"), json, NoSession::Reach, None)), 0, "not again within the gap");
            lane.key_request_in_flight.insert(stamp, Instant::now() - PINNED_KEY_REQUEST_GAP - std::time::Duration::from_secs(1));
            assert_eq!(key_requests(&lane.deliver("bob", Some("srv"), json, NoSession::Reach, None)), 1, "again once the gap passed");
            assert_eq!(key_requests(&lane.deliver("carol", None, json, NoSession::Reach, None)), 0, "nothing pinned, nothing reached");
        }
    }

    /// x2-wakes: a live-only carry reaching through a pinned room (the HOL-SEC-286 ask)
    /// goes quiet, frame and key request alike: a parked copy is dropped unread and its
    /// deposit only wakes a phone. A durable reach (the owner's notice) and an ordinary
    /// carry stay ordinary directs.
    #[tokio::test]
    async fn only_a_live_only_reach_carry_goes_quiet() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lane.db").to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6e".repeat(32)).unwrap();
        let peers = WsRoomPeers::default();
        let (mut pending, mut in_flight) = (HashMap::new(), HashMap::new());
        let kp = NativeKeypair::from_secret_bytes(&[8u8; 32]);
        let me = kp.peer_id();
        let live = carried_json(&HavenMessage::StatusUpdate { status: "x".into() }).unwrap();
        let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
        assert!(serde_json::from_str::<MessageEnvelope>(&live).unwrap().live_only());
        assert!(!serde_json::from_str::<MessageEnvelope>(&durable).unwrap().live_only());
        let quiet_of = |out: &[WsCommand]| -> Vec<bool> {
            out.iter()
                .filter_map(|c| match c {
                    WsCommand::SendDirect { quiet, .. } => Some(*quiet),
                    WsCommand::AfterSave { frame, .. } => match frame.as_ref() {
                        WsCommand::SendDirect { quiet, .. } => Some(*quiet),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        };
        // No session: the key request through the pinned room.
        let mut olm = OlmManager::new();
        {
            let mut lane = OlmLane::new(&mut olm, &store, &peers, &mut pending, &mut in_flight, &kp, &me);
            assert_eq!(quiet_of(&lane.deliver("bob", Some("srv"), &live, NoSession::Reach, None)), vec![true], "the ask's key request");
            assert!(quiet_of(&lane.deliver("bob", Some("srv"), &live, NoSession::Reach, None)).is_empty(), "a second ask inside the gap");
            // The quiet request may have been dropped for an away device: the notice still asks.
            assert_eq!(quiet_of(&lane.deliver("bob", Some("srv"), &durable, NoSession::Reach, None)), vec![false], "the notice's key request");
            assert!(quiet_of(&lane.deliver("bob", Some("srv"), &durable, NoSession::Reach, None)).is_empty(), "a second notice inside the gap");
            assert!(quiet_of(&lane.deliver("bob", Some("srv"), &live, NoSession::Reach, None)).is_empty(), "an ask behind a durable request");
        }
        // A session: the carried frame itself.
        let (mut alice, _bob) = established();
        let mut lane = OlmLane::new(&mut alice, &store, &peers, &mut pending, &mut in_flight, &kp, &me);
        assert_eq!(quiet_of(&lane.deliver("bob", Some("srv"), &live, NoSession::Reach, None)), vec![true], "the ask");
        assert_eq!(quiet_of(&lane.deliver("bob", Some("srv"), &durable, NoSession::Reach, None)), vec![false], "the notice");
        assert_eq!(quiet_of(&lane.deliver("bob", Some("srv"), &live, NoSession::Queue, None)), vec![false], "an ordinary carry");
        // e16-catchup: a storage node health note never wakes a phone that just went away.
        let health = carried_json(&HavenMessage::NodeHealth {
            note: Box::new(crate::node::node_offer::NodeHealthNote { addr: "ad".repeat(32), side: "owner".into(), ok: true, age_ms: 0 }),
        })
        .unwrap();
        assert_eq!(quiet_of(&lane.deliver("bob", Some("dm"), &health, NoSession::DropQuiet, None)), vec![true], "a health note");
        assert!(lane.deliver("carol", Some("dm"), &health, NoSession::DropQuiet, None).is_empty(), "no session: lost, no key request");
        assert!(!lane.pending_messages.contains_key("carol"), "and not parked");
    }

    const REFUSED: &str = "0123456789abcdef0123456789abcdef01234567";

    fn refused_carry_json() -> String {
        carried_json(&HavenMessage::CrdtOpBroadcast { server_id: REFUSED.into(), op_json: "{}".into() }).unwrap()
    }

    /// A refused server's envelope never takes a carry-book place, so no direct send
    /// to the device encrypts it.
    #[tokio::test]
    async fn a_refused_carry_leaves_no_waiting_ticket() {
        super::super::relay_denial::with_denials(with_carry_book(async {
            super::super::relay_denial::current().deny(REFUSED, Instant::now());
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            carry_json(&tx, "bob", None, refused_carry_json(), NoSession::Queue);
            assert!(rx.try_recv().is_err(), "a refused carry went to the sealing stage");
            assert!(WAITING.with(|waiting| waiting.borrow().carries.is_empty()), "a refused carry holds a ticket");
        }))
        .await;
    }

    /// Refused after it was queued: the node frees its place and encrypts nothing.
    #[tokio::test]
    async fn a_carry_refused_after_queueing_is_released_unencrypted() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lane.db").to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6c".repeat(32)).unwrap();
        super::super::relay_denial::with_denials(with_carry_book(async {
            let (mut alice, _bob) = established();
            let keypair = NativeKeypair::from_secret_bytes(&[9; 32]);
            let (rooms, mut pending, mut asked) = (WsRoomPeers::new(), HashMap::new(), HashMap::new());
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let json = refused_carry_json();
            carry_json(&tx, "bob", Some("dm:1"), json.clone(), NoSession::Queue);
            let Ok(WsCommand::Carry { ticket: Some(ticket), .. }) = rx.try_recv() else {
                panic!("precondition: queued before the refusal, the carry holds a ticket");
            };
            super::super::relay_denial::current().deny(REFUSED, Instant::now());
            let mut lane = OlmLane::new(&mut alice, &store, &rooms, &mut pending, &mut asked, &keypair, "alice");
            assert!(lane.deliver("bob", Some("dm:1"), &json, NoSession::Queue, Some(ticket)).is_empty(), "a refused carry was encrypted");
            assert!(pending.is_empty(), "a refused carry was parked for later");
            assert!(WAITING.with(|waiting| waiting.borrow().carries.is_empty()), "a refused carry kept its ticket");
        }))
        .await;
    }

    /// Devices a sibling carry went to, in order.
    fn carried_devices(rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let WsCommand::Carry { device, .. } = cmd {
                out.push(device);
            }
        }
        out.sort();
        out
    }

    /// A device the roster removed hears nothing meant for our own devices, even with
    /// its link kept, and neither does the bare master in a room. Each fan-out alone.
    #[test]
    fn a_removed_device_hears_no_sibling_share() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let (master, us, sib, gone) = ("m-master", "m-us", "m-sib", "m-gone");
        crate::node::resolver::seed_self(master, &[us.into(), sib.into(), gone.into()]);
        crate::node::resolver::mark_revoked(&[gone.to_string()]);
        crate::node::resolver::seed_self(master, &[gone.into()]);
        crate::node::resolver::note_roster(master);
        let peers: WsRoomPeers = [("inbox:m-master".to_string(), [us, sib, gone, master].iter().map(|s| s.to_string()).collect())].into();
        let msg = HavenMessage::FriendListRequest;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        carry_to_own_siblings(&tx, &peers, master, us, &msg, NoSession::Queue);
        assert_eq!(carried_devices(&mut rx), vec![sib.to_string()], "carry_to_own_siblings reached a device that is not ours");
        carry_to_every_own_device(&tx, &peers, master, us, &msg);
        assert_eq!(carried_devices(&mut rx), vec![sib.to_string()], "carry_to_every_own_device reached a device that is not ours");
        crate::node::resolver::clear_for_test();
    }

    /// A device of ours seen present at the fan-out that leaves before the node delivers
    /// the carry is still sent it, through a room it rejoins on every connect (our own
    /// room when it showed there, else our inbox), never a room we share by chance:
    /// parked, it would wait in our memory for a return we may quit before (a phone
    /// going away misses the age gate's OFF), and the relay holds nothing for a server
    /// or DM room the sender has left.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn an_own_device_that_leaves_before_delivery_still_gets_the_carry() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lane.db").to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6d".repeat(32)).unwrap();
        let (master, us, sib) = ("m-master", "alice", "bob");
        crate::node::resolver::seed_self(master, &[us.into(), sib.into()]);
        let (own, inbox) = (crate::node::roster_book::own_room(master), format!("inbox:{master}"));
        let cases = [
            (vec![own.as_str(), "a-server", inbox.as_str()], own.as_str()),
            (vec!["a-server", inbox.as_str()], inbox.as_str()),
            (vec!["a-server"], inbox.as_str()),
            (vec!["a-dm-room"], inbox.as_str()),
        ];
        with_carry_book(async {
            let (mut alice, _bob) = established();
            let keypair = NativeKeypair::from_secret_bytes(&[9; 32]);
            for (seen_in, expected) in cases {
                let present: WsRoomPeers =
                    seen_in.iter().map(|room| (room.to_string(), [us, sib].iter().map(|s| s.to_string()).collect())).collect();
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                carry_to_every_own_device(&tx, &present, master, us, &HavenMessage::StatusUpdate { status: "x".into() });
                let Ok(WsCommand::Carry { device, room, json, no_session, ticket }) = rx.try_recv() else {
                    panic!("precondition: the present sibling is carried to");
                };
                assert!(rx.try_recv().is_err(), "one copy per device, seen in {seen_in:?}");
                let (gone, mut pending, mut asked) = (WsRoomPeers::new(), HashMap::new(), HashMap::new());
                let mut lane = OlmLane::new(&mut alice, &store, &gone, &mut pending, &mut asked, &keypair, us);
                let frames = lane.deliver(&device, room.as_deref(), &json, no_session, ticket);
                let [WsCommand::AfterSave { frame, .. }] = frames.as_slice() else {
                    panic!("a sibling seen in {seen_in:?} that left before delivery was sent {frames:?}");
                };
                let WsCommand::SendDirect { room_code, target_peer, .. } = frame.as_ref() else {
                    panic!("the carry left as {frame:?}");
                };
                assert_eq!((room_code.as_str(), target_peer.as_str()), (expected, sib), "seen in {seen_in:?}");
                assert!(pending.is_empty(), "a sibling that left before delivery waits in our memory");
            }
        })
        .await;
        crate::node::resolver::clear_for_test();
    }

    fn after_mls_save(saved: crate::crypto::MlsSaved) -> WsCommand {
        WsCommand::AfterMlsSave { saved, frame: Box::new(WsCommand::SendToRoom { room_code: "r".into(), data: b"mls".to_vec() }) }
    }

    /// The node side of an MLS save ask: answers each with `outcome` of the ask's
    /// `after`, counts the asks.
    pub(super) fn answer_save_asks(
        mut asks: tokio::sync::mpsc::UnboundedReceiver<super::super::frame_auth::CarryRequest>,
        outcome: impl Fn(u64) -> crate::crypto::MlsSaved + Send + 'static,
    ) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = count.clone();
        tokio::spawn(async move {
            while let Some((ask, done)) = asks.recv().await {
                let WsCommand::MlsSaveAgain { after } = ask else { panic!("{ask:?}") };
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = done.send(vec![after_mls_save(outcome(after))]);
            }
        });
        count
    }

    /// An MLS frame whose save did not land is never dropped while a later save can
    /// land: the node saves again and the frame goes once that one is on disk. Copies of
    /// one ciphertext wait on its save once.
    #[tokio::test]
    async fn an_mls_frame_goes_once_a_save_lands_and_its_copies_follow() {
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = answer_save_asks(asks, |after| crate::crypto::MlsSaved::stored_for_test(after + 1));
        let mut memo = MlsReleases::default();
        let failed = crate::crypto::MlsSaved::failed(1);
        let sent = released(after_mls_save(failed.clone()), &node, &mut memo).await;
        assert!(matches!(sent, Some(WsCommand::SendToRoom { .. })), "a frame whose first save failed was dropped: {sent:?}");
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        let copy = released(after_mls_save(failed), &node, &mut memo).await;
        assert!(copy.is_some(), "a copy of a released frame was kept back");
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1, "a copy asked for its own save");
    }

    /// When no save lands at all, the frame and every copy of it stay back.
    #[tokio::test]
    async fn an_mls_frame_no_save_covers_stays_back_with_its_copies() {
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = answer_save_asks(asks, |after| crate::crypto::MlsSaved::failed(after + 1));
        let mut memo = MlsReleases::default();
        let failed = crate::crypto::MlsSaved::failed(1);
        assert!(released(after_mls_save(failed.clone()), &node, &mut memo).await.is_none());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), MLS_SAVE_TRIES);
        assert!(released(after_mls_save(failed), &node, &mut memo).await.is_none(), "a copy left without its save");
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), MLS_SAVE_TRIES);
        let fresh = released(after_mls_save(crate::crypto::MlsSaved::stored_for_test(10)), &node, &mut memo).await;
        assert!(fresh.is_some(), "a later frame with its own landed save stayed back");
    }

    fn after_save(saved: crate::crypto::SessionSaved, plaintext: &str) -> WsCommand {
        WsCommand::AfterSave {
            saved,
            frame: Box::new(WsCommand::SendDirect { room_code: "r".into(), target_peer: "bob".into(), data: b"olm".to_vec(), quiet: false }),
            device: "bob".into(),
            plaintext: plaintext.into(),
        }
    }

    /// AR-30: the sealing stage sends an Olm frame only once its session save landed,
    /// and hands one whose save did not land back to the node, never to the relay.
    #[tokio::test]
    async fn a_frame_goes_out_only_on_a_landed_save_and_is_handed_back_otherwise() {
        let (node, mut asks) = tokio::sync::mpsc::unbounded_channel();
        let sent = released(after_save(crate::crypto::SessionSaved::stored_for_test(), "{}"), &node, &mut MlsReleases::default()).await;
        assert!(matches!(sent, Some(WsCommand::SendDirect { .. })), "a saved frame must go: {sent:?}");
        let plain = WsCommand::JoinRoom { room_code: "r".into() };
        assert!(matches!(released(plain, &node, &mut MlsReleases::default()).await, Some(WsCommand::JoinRoom { .. })));
        assert!(asks.try_recv().is_err());

        let kept = tokio::spawn(async move { released(after_save(crate::crypto::SessionSaved::failed(), "the plaintext"), &node, &mut MlsReleases::default()).await });
        let (park, done) = asks.recv().await.expect("the node is asked to keep it");
        assert!(
            matches!(&park, WsCommand::Carry { device, room: Some(room), json, no_session: NoSession::Park, ticket: None } if device == "bob" && room == "r" && json == "the plaintext"),
            "{park:?}"
        );
        done.send(Vec::new()).unwrap();
        assert!(kept.await.unwrap().is_none(), "a frame whose save failed went to the relay");
    }

    /// What the node keeps of a frame held back: a durable message waits in the resend
    /// queue, once; a live signal, meaningless when late, is lost.
    #[tokio::test]
    async fn a_held_back_frame_waits_in_the_resend_queue_unless_it_is_live() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lane.db").to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6c".repeat(32)).unwrap();
        let (mut alice, _bob) = established();
        let keypair = NativeKeypair::from_secret_bytes(&[9; 32]);
        let (rooms, mut pending, mut asked) = (WsRoomPeers::new(), HashMap::new(), HashMap::new());
        let durable = serde_json::to_string(&MessageEnvelope::SessionAck).unwrap();
        let live = serde_json::to_string(&MessageEnvelope::Typing { sid: "s".into(), cid: "c".into() }).unwrap();
        let mut lane = OlmLane::new(&mut alice, &store, &rooms, &mut pending, &mut asked, &keypair, "alice");
        for json in [&durable, &durable, &live] {
            assert!(lane.deliver("bob", None, json, NoSession::Park, None).is_empty(), "a held-back frame is never re-sent at once");
        }
        assert_eq!(pending.get("bob"), Some(&vec![durable]), "kept once, the live signal dropped");
    }

    /// A frame held back on its way to a room the relay has since refused waits for no
    /// other route: its room comes back with it and is judged as any carry's.
    #[tokio::test]
    async fn a_held_back_frame_for_a_refused_room_is_not_kept() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lane.db").to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6c".repeat(32)).unwrap();
        super::super::relay_denial::with_denials(async {
            let (mut alice, _bob) = established();
            let keypair = NativeKeypair::from_secret_bytes(&[9; 32]);
            let (rooms, mut pending, mut asked) = (WsRoomPeers::new(), HashMap::new(), HashMap::new());
            let durable = serde_json::to_string(&MessageEnvelope::SessionAck).unwrap();
            super::super::relay_denial::current().deny(REFUSED, Instant::now());
            {
                let mut lane = OlmLane::new(&mut alice, &store, &rooms, &mut pending, &mut asked, &keypair, "alice");
                assert!(lane.deliver("bob", Some(REFUSED), &durable, NoSession::Park, None).is_empty());
            }
            assert!(pending.is_empty(), "a frame held back from a refused room was kept to leave by another");
            let mut lane = OlmLane::new(&mut alice, &store, &rooms, &mut pending, &mut asked, &keypair, "alice");
            assert!(lane.deliver("bob", Some("dm:1"), &durable, NoSession::Park, None).is_empty());
            assert_eq!(pending.get("bob"), Some(&vec![durable]), "control: held back from another room, it is kept");
        })
        .await;
    }

    /// Node code reaches Olm only through [`encrypt_in_turn`], so no direct frame takes
    /// a ratchet step ahead of a carry queued before it.
    #[test]
    fn node_code_encrypts_olm_only_in_turn() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node");
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("read src/node") {
            let path = entry.expect("dir entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            if !name.ends_with(".rs") || name == "olm_lane.rs" || name == "test_harness.rs" {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read source").replace("\r\n", "\n");
            let code = source.split("\n#[cfg(test)]\nmod tests").next().unwrap_or_default();
            let code: String = code
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .flat_map(|line| line.chars().filter(|c| !c.is_whitespace()))
                .collect();
            if code.contains("olm.encrypt(") {
                offenders.push(name);
            }
        }
        assert!(offenders.is_empty(), "Olm encrypt outside olm_lane::encrypt_in_turn in {offenders:?}");
    }

    /// AR-30: node code builds an Olm frame only through `crypto_handler::olm_frame`,
    /// which binds it to its session save, so no frame reaches the sealing stage
    /// without one to wait for.
    #[test]
    fn node_code_builds_olm_frames_only_bound_to_their_save() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node");
        let mut uses = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("read src/node") {
            let path = entry.expect("dir entry").path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            if !name.ends_with(".rs") || name == "test_harness.rs" {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read source").replace("\r\n", "\n");
            let code = source.split("\n#[cfg(test)]\nmod tests").next().unwrap_or_default();
            for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
                if line.contains("encrypted_frame(") {
                    uses.push(format!("{name}: {}", line.trim()));
                }
            }
            // A frame built by hand skips the save; the receive arms only match one.
            let built = code.matches("HavenMessage::Encrypted {").count();
            let receive_arms = ["swarm.rs", "fetch.rs"].contains(&name.as_str()) as usize;
            let own = (name == "crypto_handler.rs") as usize;
            assert_eq!(built, receive_arms + own, "{name} builds an Olm frame of its own");
        }
        let expected = [
            "crypto_handler.rs: pub(crate) fn encrypted_frame(olm: &OlmManager, message_type: usize, ciphertext: &[u8]) -> HavenMessage {",
            "crypto_handler.rs: data: serde_json::to_vec(&encrypted_frame(olm, message_type, ciphertext)).unwrap_or_default(),",
        ];
        assert_eq!(uses, expected, "an Olm frame built outside crypto_handler::olm_frame");
    }
}

/// The sealer's MLS save retries: one failure, one whole save.
#[cfg(test)]
mod g13_mls_save_retry {
    use super::*;
    use crate::crypto::{MlsSaved, Saved};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    const SOON: std::time::Duration = std::time::Duration::from_secs(10);

    struct Disk {
        _tmp: crate::test_tmp::TestDir,
        path: String,
        pass: String,
    }

    impl Disk {
        fn new() -> Self {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let path = tmp.path().join("m.db").to_string_lossy().into_owned();
            let pass = "ab".repeat(32);
            crate::storage::MessageStore::open(&path, &pass).unwrap();
            Disk { _tmp: tmp, path, pass }
        }

        fn sql(&self, sql: &str) {
            crate::storage::MessageStore::open(&self.path, &self.pass).unwrap().conn_execute_for_test(sql);
        }

        /// Every MLS save from now on fails at the disk.
        fn refuse_mls(&self) {
            self.sql("CREATE TRIGGER mls_down BEFORE INSERT ON mls_identity BEGIN SELECT RAISE(ABORT, 'down'); END;");
        }

        fn accept_mls(&self) {
            self.sql("DROP TRIGGER IF EXISTS mls_down;");
        }

        /// The MLS rows a restart would load.
        fn stored_state(&self) -> Vec<(String, Vec<u8>, Vec<u8>)> {
            let rows = crate::storage::MessageStore::open(&self.path, &self.pass).unwrap().load_mls_rows().unwrap();
            let mut rows: Vec<_> = rows.into_iter().map(|(s, k, v)| (s, k, v.to_vec())).collect();
            rows.sort();
            rows
        }

        /// Accepts MLS saves again when called, from anywhere.
        fn healer(&self) -> impl Fn() + Send + 'static {
            let (path, pass) = (self.path.clone(), self.pass.clone());
            move || crate::storage::MessageStore::open(&path, &pass).unwrap().conn_execute_for_test("DROP TRIGGER IF EXISTS mls_down;")
        }
    }

    /// Every row of the live group state, as a whole save would write it.
    fn live_state(mls: &Shared) -> Vec<(String, Vec<u8>, Vec<u8>)> {
        let save = mls.lock().unwrap().take_whole_save().unwrap();
        let mut rows: Vec<_> = save.rows.into_iter().filter_map(|(scope, k, v)| Some((scope, k, v?.to_vec()))).collect();
        rows.sort();
        rows
    }

    type Shared = Arc<Mutex<crate::crypto::MlsManager>>;

    /// The node's half of a save ask, as swarm.rs answers it; counts the asks. `before`
    /// runs ahead of each answer with the ask's number, from 1.
    fn node_answers(
        mut asks: tokio::sync::mpsc::UnboundedReceiver<super::super::frame_auth::CarryRequest>,
        mls: Shared,
        store: Arc<CryptoStore>,
        before: impl Fn(usize) + Send + 'static,
    ) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        tokio::spawn(async move {
            while let Some((ask, done)) = asks.recv().await {
                let WsCommand::MlsSaveAgain { after } = ask else { panic!("{ask:?}") };
                before(seen.fetch_add(1, Ordering::SeqCst) + 1);
                let saved = super::super::crypto_handler::mls_save_again(&mls.lock().unwrap(), &store, after);
                let _ = done.send(vec![WsCommand::AfterMlsSave { saved, frame: Box::new(WsCommand::MlsSaveAgain { after }) }]);
            }
        });
        count
    }

    fn frame(saved: MlsSaved, i: usize) -> WsCommand {
        WsCommand::AfterMlsSave { saved, frame: Box::new(WsCommand::SendToRoom { room_code: "srv".into(), data: vec![i as u8] }) }
    }

    /// An encrypt and the save the frame it made waits on.
    fn encrypt(mls: &Shared, store: &CryptoStore) -> MlsSaved {
        let mut mgr = mls.lock().unwrap();
        mgr.encrypt("srv", b"post").unwrap();
        super::super::crypto_handler::persist_mls_state_awaited(&mgr, store)
    }

    async fn setup() -> (Disk, Shared, Arc<CryptoStore>) {
        let disk = Disk::new();
        let store = Arc::new(CryptoStore::open(disk.path.clone(), disk.pass.clone()).unwrap());
        let (mut mls, _) = crate::crypto::mls_manager_test_keys::bound(1, 2);
        mls.create_group("srv").unwrap();
        let mls = Arc::new(Mutex::new(mls));
        assert_eq!(super::super::crypto_handler::persist_mls_state_awaited(&mls.lock().unwrap(), &store).settled(SOON).await, Saved::Stored);
        (disk, mls, store)
    }

    /// Five frames whose saves all failed at the disk.
    async fn failed_burst(disk: &Disk, mls: &Shared, store: &CryptoStore) -> Vec<MlsSaved> {
        disk.refuse_mls();
        let saves: Vec<_> = (0..5).map(|_| encrypt(mls, store)).collect();
        for saved in &saves {
            assert_eq!(saved.settled(SOON).await, Saved::Failed);
        }
        saves
    }

    fn sent(out: &Option<WsCommand>, i: usize) -> bool {
        matches!(out, Some(WsCommand::SendToRoom { data, .. }) if data == &[i as u8])
    }

    /// A burst of frames after one failed save costs one whole save, every frame goes
    /// in order, and what went is what a restart loads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_burst_after_one_failed_save_asks_for_one_whole_save() {
        let (disk, mls, store) = setup().await;
        let saves = failed_burst(&disk, &mls, &store).await;
        disk.accept_mls();
        let wholes = store.whole_saves_for_test();
        let live = live_state(&mls);
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = node_answers(asks, mls.clone(), store.clone(), |_| {});
        let mut memo = MlsReleases::default();
        for (i, saved) in saves.into_iter().enumerate() {
            let out = released(frame(saved, i), &node, &mut memo).await;
            assert!(sent(&out, i), "frame {i}: {out:?}");
        }
        assert_eq!(count.load(Ordering::SeqCst), 1, "a burst behind one failed save asked for a whole save per frame");
        assert_eq!(store.whole_saves_for_test() - wholes, 1);
        assert_eq!(disk.stored_state(), live, "a frame went before the state that encrypted it was on disk");
    }

    /// Each further failure costs one more whole save, never one per frame.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_whole_save_costs_one_more() {
        let (disk, mls, store) = setup().await;
        let saves = failed_burst(&disk, &mls, &store).await;
        let wholes = store.whole_saves_for_test();
        let live = live_state(&mls);
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let heal = disk.healer();
        let count = node_answers(asks, mls.clone(), store.clone(), move |n| if n == 2 { heal() });
        let mut memo = MlsReleases::default();
        for (i, saved) in saves.into_iter().enumerate() {
            let out = released(frame(saved, i), &node, &mut memo).await;
            assert!(sent(&out, i), "frame {i}: {out:?}");
        }
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert_eq!(store.whole_saves_for_test() - wholes, 2, "one whole save per failure");
        assert_eq!(disk.stored_state(), live);
    }

    /// A whole save the node already queued after the failure is the one waited on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_whole_save_queued_since_the_failure_is_reused() {
        let (disk, mls, store) = setup().await;
        let saves = failed_burst(&disk, &mls, &store).await;
        disk.accept_mls();
        // The next encrypt after a failure takes a whole save on its own.
        let wholes = store.whole_saves_for_test();
        let later = encrypt(&mls, &store);
        assert_eq!(store.whole_saves_for_test() - wholes, 1);
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = node_answers(asks, mls.clone(), store.clone(), |_| {});
        let mut memo = MlsReleases::default();
        for (i, saved) in saves.into_iter().chain([later]).enumerate() {
            let out = released(frame(saved, i), &node, &mut memo).await;
            assert!(sent(&out, i), "frame {i}: {out:?}");
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(store.whole_saves_for_test() - wholes, 1, "a second whole save was taken behind the first");
    }

    /// A disk that keeps failing gives a frame up after its tries, and its copies with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_disk_that_keeps_failing_gives_the_frame_up() {
        let (disk, mls, store) = setup().await;
        let mut saves = failed_burst(&disk, &mls, &store).await;
        let wholes = store.whole_saves_for_test();
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = node_answers(asks, mls.clone(), store.clone(), |_| {});
        let mut memo = MlsReleases::default();
        let first = saves.remove(0);
        assert!(released(frame(first.clone(), 0), &node, &mut memo).await.is_none(), "a frame went with no save of it on disk");
        assert_eq!(count.load(Ordering::SeqCst), MLS_SAVE_TRIES);
        assert_eq!(store.whole_saves_for_test() - wholes, MLS_SAVE_TRIES);
        assert!(released(frame(first, 0), &node, &mut memo).await.is_none(), "a copy went without its save");
        assert_eq!(count.load(Ordering::SeqCst), MLS_SAVE_TRIES, "a copy asked again");
        // The next frame tries again on its own, and never waits on a whole save that failed.
        assert!(released(frame(saves.remove(0), 1), &node, &mut memo).await.is_none());
        assert_eq!(store.whole_saves_for_test() - wholes, 2 * MLS_SAVE_TRIES, "a failed whole save was waited on again");
    }

    /// A save that is only slow is waited on, never answered with a whole save.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_save_is_waited_on_without_asking_again() {
        let (disk, mls, store) = setup().await;
        crate::crypto::held_saves::hold_mls(&disk.path);
        let saved = encrypt(&mls, &store);
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = node_answers(asks, mls.clone(), store.clone(), |_| {});
        let sealer = tokio::spawn(async move { released(frame(saved, 0), &node, &mut MlsReleases::default()).await });
        tokio::time::sleep(SAVE_WAIT + std::time::Duration::from_secs(1)).await;
        assert!(!sealer.is_finished(), "a frame went before its save landed");
        assert_eq!(count.load(Ordering::SeqCst), 0, "a slow save was answered with a whole save");
        crate::crypto::held_saves::release(&disk.path, &disk.pass);
        assert!(sealer.await.unwrap().is_some(), "the frame stayed back once its save landed");
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    /// A disk that never answers holds the sealer only for its patience.
    #[tokio::test]
    async fn a_save_that_never_settles_holds_the_sealer_for_its_patience() {
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = super::tests::answer_save_asks(asks, |after| MlsSaved::stored_for_test(after + 1));
        let (_hung, saved) = MlsSaved::pending_for_test(1);
        let mut memo = MlsReleases { patience: std::time::Duration::from_millis(300), ..Default::default() };
        let out = tokio::time::timeout(SOON, released(frame(saved, 0), &node, &mut memo)).await.expect("the sealer stayed held");
        assert!(out.is_none(), "a frame went with its save still pending");
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    /// A landed save covers only the frames encrypted before it was taken.
    #[tokio::test]
    async fn a_landed_save_covers_only_frames_taken_before_it() {
        let (node, asks) = tokio::sync::mpsc::unbounded_channel();
        let count = super::tests::answer_save_asks(asks, |after| if after < 5 { MlsSaved::stored_for_test(5) } else { MlsSaved::failed(after + 1) });
        let mut memo = MlsReleases::default();
        assert!(sent(&released(frame(MlsSaved::failed(1), 1), &node, &mut memo).await, 1));
        assert!(sent(&released(frame(MlsSaved::failed(3), 3), &node, &mut memo).await, 3), "a frame the landed save covers stayed back");
        assert_eq!(count.load(Ordering::SeqCst), 1, "a covered frame asked again");
        assert!(released(frame(MlsSaved::failed(7), 7), &node, &mut memo).await.is_none(), "a save taken before a frame released it");
        assert_eq!(count.load(Ordering::SeqCst), 1 + MLS_SAVE_TRIES);
    }

    /// An ask the node answers late counts as one try; the next ask still saves the frame.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_late_answer_to_a_save_ask_costs_one_try() {
        let (node, mut asks) = tokio::sync::mpsc::unbounded_channel::<super::super::frame_auth::CarryRequest>();
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        tokio::spawn(async move {
            let mut late = Vec::new();
            while let Some((_, done)) = asks.recv().await {
                if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    late.push(done);
                } else {
                    let stored = MlsSaved::stored_for_test(2);
                    let _ = done.send(vec![WsCommand::AfterMlsSave { saved: stored, frame: Box::new(WsCommand::MlsSaveAgain { after: 1 }) }]);
                }
            }
        });
        let out = released(frame(MlsSaved::failed(1), 0), &node, &mut MlsReleases::default()).await;
        assert!(out.is_some(), "a late answer gave the frame up with tries left");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    /// Wire order is program order: the offline copy and the Olm twin of an MLS frame,
    /// and whatever follows, wait behind the frame's save and then go in order.
    #[tokio::test]
    async fn frames_behind_an_mls_save_keep_their_order() {
        let keypair = NativeKeypair::from_secret_bytes(&[9; 32]);
        let (relay, mut wire) = tokio::sync::mpsc::unbounded_channel();
        let (sealer, _carry) = super::super::frame_auth::spawn_sealer(keypair, relay, Default::default());
        let (settle, saved) = MlsSaved::pending_for_test(1);
        sealer.send(frame(saved.clone(), 0)).unwrap();
        let copy = WsCommand::SendChannelDirect { room_code: "srv".into(), target_peer: "x".into(), channel_id: "c".into(), mention: false, data: vec![1] };
        sealer.send(WsCommand::AfterMlsSave { saved, frame: Box::new(copy) }).unwrap();
        sealer.send(WsCommand::AfterSave {
            saved: crate::crypto::SessionSaved::stored_for_test(),
            frame: Box::new(WsCommand::SendDirect { room_code: "dm".into(), target_peer: "x".into(), data: vec![2], quiet: false }),
            device: "x".into(),
            plaintext: "twin".into(),
        })
        .unwrap();
        sealer.send(WsCommand::SendToRoom { room_code: "srv".into(), data: vec![3] }).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(wire.try_recv().is_err(), "a frame overtook an MLS frame waiting on its save");
        settle.send(Saved::Stored).unwrap();
        let mut order = Vec::new();
        for _ in 0..4 {
            order.push(match tokio::time::timeout(SOON, wire.recv()).await.unwrap().unwrap() {
                WsCommand::SendToRoom { .. } => "room",
                WsCommand::SendChannelDirect { .. } => "copy",
                WsCommand::SendDirect { .. } => "twin",
                other => panic!("{other:?}"),
            });
        }
        assert_eq!(order, ["room", "copy", "twin", "room"]);
    }
}

/// x2-hs286: frames that wait in the resend queue keep a way to their device.
#[cfg(test)]
mod route_book {
    use super::*;

    /// Alice and Bob with a session both have read on.
    fn established() -> (OlmManager, OlmManager) {
        let (mut alice, mut bob) = (OlmManager::new(), OlmManager::new());
        let key = bob.generate_one_time_key();
        alice.create_outbound_session("bob", &bob.identity_key_base64(), &key).unwrap();
        let (_, hello) = alice.encrypt("bob", b"hello").unwrap();
        bob.open_prekey("alice", &alice.identity_key_base64(), &hello, "bob").unwrap();
        let (kind, reply) = bob.encrypt("alice", b"reply").unwrap();
        alice.decrypt("bob", kind, &reply).unwrap();
        (alice, bob)
    }

    /// The rooms of the frames `rx` got, in order (each Olm frame waits on its save).
    fn direct_rooms(rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>) -> Vec<String> {
        let mut rooms = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            let cmd = match cmd {
                WsCommand::AfterSave { frame, .. } => *frame,
                other => other,
            };
            if let WsCommand::SendDirect { room_code, .. } = cmd {
                rooms.push(room_code);
            }
        }
        rooms
    }

    fn lane_store(name: &str) -> (crate::test_tmp::TestDir, CryptoStore) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join(name).to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6e".repeat(32)).unwrap();
        (tmp, store)
    }

    /// A carry pinned to a room that parked for a key exchange goes to that room once the
    /// session exists, though no room shows the device: the HOL-SEC-286 notice to a member
    /// the relay hides from the owner device lost it and waited forever.
    #[tokio::test]
    async fn a_parked_carry_goes_to_its_pinned_room_when_drained() {
        with_carry_book(async {
            let (_tmp, store) = lane_store("pin.db");
            // We are in the server room; the relay shows us no one there.
            let peers = WsRoomPeers::from([("srv".to_string(), Default::default())]);
            let (mut pending, mut in_flight) = (HashMap::new(), HashMap::new());
            let kp = NativeKeypair::from_secret_bytes(&[10u8; 32]);
            let me = kp.peer_id();
            let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
            let mut none = OlmManager::new();
            let mut lane = OlmLane::new(&mut none, &store, &peers, &mut pending, &mut in_flight, &kp, &me);
            lane.deliver("bob", Some("srv"), &durable, NoSession::Queue, None);
            let queued = super::super::message_ops::take_queued(&mut pending, "bob").expect("the carry parked");
            assert_eq!(queued, vec![durable.clone()]);
            let (mut alice, _bob) = established();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            assert!(super::super::crypto_handler::send_encrypted_message(&mut alice, &store, "bob", &durable, &event_tx, &tx, &peers).await);
            assert_eq!(direct_rooms(&mut rx), vec!["srv".to_string()], "the drained carry left for its pinned room");
            assert!(!has_pin("bob", &durable), "a pin is spent with its frame");
        })
        .await;
    }

    /// A frame due for a device no room reaches is not encrypted and not lost: it waits for
    /// the device's next queue drain and goes once a room shows the device. A live-only one
    /// is not kept.
    #[tokio::test]
    async fn a_frame_with_no_room_waits_for_the_next_drain() {
        with_carry_book(async {
            let (_tmp, store) = lane_store("held.db");
            let (mut alice, _bob) = established();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
            let live = carried_json(&HavenMessage::StatusUpdate { status: "x".into() }).unwrap();
            let mut peers = WsRoomPeers::default();
            let send = super::super::crypto_handler::send_encrypted_message;
            assert!(!send(&mut alice, &store, "bob", &durable, &event_tx, &tx, &peers).await);
            assert!(!send(&mut alice, &store, "bob", &live, &event_tx, &tx, &peers).await);
            assert!(direct_rooms(&mut rx).is_empty(), "nothing went with no room");
            let mut pending = HashMap::new();
            let queued = super::super::message_ops::take_queued(&mut pending, "bob").expect("the frame waits");
            assert_eq!(queued, vec![durable.clone()], "the durable frame waits, the live one does not");
            peers.insert("room".to_string(), std::iter::once("bob".to_string()).collect());
            for text in queued {
                assert!(send(&mut alice, &store, "bob", &text, &event_tx, &tx, &peers).await);
            }
            assert_eq!(direct_rooms(&mut rx), vec!["room".to_string()], "it went once a room showed the device");
            assert!(super::super::message_ops::take_queued(&mut pending, "bob").is_none());
        })
        .await;
    }

    /// The route book is bounded, and a full one evicts from the device holding the most,
    /// never another device's frames.
    #[test]
    fn the_route_book_is_bounded_and_fair() {
        let mut book = RouteBook::default();
        for i in 0..ROUTE_ENTRIES_CAP {
            book.pin("heavy", &format!("frame {i}"), "srv", false);
        }
        book.pin("light", "mine", "srv", false);
        assert_eq!(book.pin_count, ROUTE_ENTRIES_CAP);
        assert!(book.pinned("light", "mine").is_some(), "the light device kept its pin");
        assert!(book.pinned("heavy", "frame 0").is_none() && book.pinned("heavy", "frame 1").is_some(), "the heavy one lost its oldest");
        let big = "x".repeat(HELD_BYTES_CAP / 4);
        for _ in 0..4 {
            book.hold("heavy", &big);
        }
        book.hold("light", "mine");
        assert!(book.held_bytes <= HELD_BYTES_CAP);
        assert_eq!(book.take_held("light"), vec!["mine".to_string()], "the light device kept its frame");
        assert_eq!(book.take_held("heavy").len(), 3, "the heavy one lost its oldest");
        assert_eq!((book.held_count, book.held_bytes), (0, 0));
    }
}

/// x2-hs286 review round: the route book's routes, its fairness and what it keeps.
#[cfg(test)]
mod rr_review {
    use super::*;

    fn established() -> (OlmManager, OlmManager) {
        let (mut alice, mut bob) = (OlmManager::new(), OlmManager::new());
        let key = bob.generate_one_time_key();
        alice.create_outbound_session("bob", &bob.identity_key_base64(), &key).unwrap();
        let (_, hello) = alice.encrypt("bob", b"hello").unwrap();
        bob.open_prekey("alice", &alice.identity_key_base64(), &hello, "bob").unwrap();
        let (kind, reply) = bob.encrypt("alice", b"reply").unwrap();
        alice.decrypt("bob", kind, &reply).unwrap();
        (alice, bob)
    }

    fn store(name: &str) -> (crate::test_tmp::TestDir, CryptoStore) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join(name).to_string_lossy().into_owned();
        let store = CryptoStore::open(path, "6e".repeat(32)).unwrap();
        (tmp, store)
    }

    fn directs(rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            let cmd = match cmd {
                WsCommand::AfterSave { frame, .. } => *frame,
                other => other,
            };
            if let WsCommand::SendDirect { room_code, quiet, .. } = cmd {
                out.push((room_code, quiet));
            }
        }
        out
    }

    /// Merge with x2-wakes: a live-only reach carry (the HOL-SEC-286 ask) goes quiet when
    /// it leaves at once; parked for keys and drained into its pinned room it must stay quiet.
    #[tokio::test]
    async fn rr_a_drained_live_only_reach_carry_stays_quiet() {
        with_carry_book(async {
            let (_tmp, store) = store("rrq.db");
            let peers = WsRoomPeers::from([("srv".to_string(), Default::default())]);
            let (mut pending, mut in_flight) = (HashMap::new(), HashMap::new());
            let kp = NativeKeypair::from_secret_bytes(&[11u8; 32]);
            let me = kp.peer_id();
            let live = carried_json(&HavenMessage::StatusUpdate { status: "x".into() }).unwrap();
            let mut none = OlmManager::new();
            let mut lane = OlmLane::new(&mut none, &store, &peers, &mut pending, &mut in_flight, &kp, &me);
            lane.deliver("bob", Some("srv"), &live, NoSession::Reach, None);
            let queued = super::super::message_ops::take_queued(&mut pending, "bob").expect("the live reach carry parked");
            let (mut alice, _bob) = established();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            for text in queued {
                super::super::crypto_handler::send_encrypted_message(&mut alice, &store, "bob", &text, &event_tx, &tx, &peers).await;
            }
            assert_eq!(directs(&mut rx), vec![("srv".to_string(), true)], "the drained live-only reach carry left its pinned room loud");
        })
        .await;
    }

    /// A frame for an id we hold no Olm session with (a MASTER id: vault placements are
    /// master-keyed, `ShardMigrate.to_peer`) is held in plaintext; no drain ever takes it.
    #[tokio::test]
    async fn rr_a_frame_for_an_id_without_a_session_is_not_held() {
        with_carry_book(async {
            let (_tmp, store) = store("rrm.db");
            let mut olm = OlmManager::new();
            let peers = WsRoomPeers::default();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            let migrate = serde_json::to_string(&MessageEnvelope::ShardMigrate {
                sid: "srv".into(), cid: "c".into(), si: 0, sk: "k".into(), data: "A".repeat(1 << 20), target: None,
            })
            .unwrap();
            assert!(!super::super::crypto_handler::send_encrypted_message(&mut olm, &store, "master", &migrate, &event_tx, &tx, &peers).await);
            assert!(take_held("master").is_empty(), "a 1 MiB shard was held for an id no session reaches");
        })
        .await;
    }

    /// One identity's many offline devices (one frame each) push out a friend's two frames:
    /// the weight is the device, and devices are free.
    #[test]
    fn rr_many_light_devices_never_push_out_a_friends_frames() {
        let _l = super::super::resolver::test_lock();
        let sybils: Vec<String> = (0..ROUTE_ENTRIES_CAP).map(|i| format!("sybil{i}")).collect();
        for device in &sybils {
            super::super::resolver::update(device, "sybil-master");
        }
        let mut book = RouteBook::default();
        book.hold("friend", "a");
        book.hold("friend", "b");
        for device in &sybils {
            book.hold(device, "c");
        }
        let mut pins = RouteBook::default();
        pins.pin("friend", "a", "srv", false);
        pins.pin("friend", "b", "srv", false);
        for device in &sybils {
            pins.pin(device, "c", "srv", false);
        }
        let mut queue: HashMap<String, Vec<String>> = HashMap::from([("friend".to_string(), vec!["a".to_string(), "b".to_string()])]);
        for device in &sybils {
            queue.entry(device.clone()).or_default().extend(std::iter::repeat_n("c".to_string(), 2));
            bound_queue(&mut queue, device);
        }
        for device in &sybils {
            super::super::resolver::forget_for_test(device);
        }
        assert_eq!(book.take_held("friend").len(), 2, "the friend lost its frames to one identity's many devices");
        assert!(pins.pinned("friend", "a").is_some() && pins.pinned("friend", "b").is_some(), "the friend lost its pins");
        assert_eq!(queue["friend"].len(), 2, "the friend lost its queued frames");
        assert!(queue.values().map(Vec::len).sum::<usize>() <= QUEUE_TOTAL_CAP, "the resend queue is bounded");
    }

    /// A frame for a bare MASTER id (G1: never a device, never drained) is not held,
    /// even with a session.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn a_frame_for_a_bare_master_is_not_held() {
        let _l = super::super::resolver::test_lock();
        with_carry_book(async {
            let (_tmp, store) = store("rrb.db");
            let (mut alice, _bob) = established();
            let peers = WsRoomPeers::default();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
            super::super::resolver::note_roster("bob");
            let bare = super::super::resolver::is_bare_master("bob");
            assert!(!super::super::crypto_handler::send_encrypted_message(&mut alice, &store, "bob", &durable, &event_tx, &tx, &peers).await);
            super::super::resolver::forget_for_test("bob");
            assert!(bare, "precondition: bob is a bare master");
            assert!(take_held("bob").is_empty(), "a frame was held for a bare master");
        })
        .await;
    }

    /// An answer to the device's own ask (a sync page, a shard) is never held: the device
    /// asks again on its return. A durable frame beside it is.
    #[tokio::test]
    async fn an_answer_with_no_room_is_not_held() {
        with_carry_book(async {
            let (_tmp, store) = store("rra.db");
            let (mut alice, _bob) = established();
            let peers = WsRoomPeers::default();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            let page = serde_json::to_string(&MessageEnvelope::ShardResponse {
                sid: "srv".into(), cid: "c".into(), si: 0, data: "A".repeat(1 << 16), chunks: 0, found: true, target: None,
            })
            .unwrap();
            let sync = carried_json(&HavenMessage::SyncResponse {
                server_id: "srv".into(), ops_json: "[]".into(), nonce: None, page: None, digest: None, x: None,
            })
            .unwrap();
            let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
            for text in [&page, &sync, &durable] {
                assert!(!super::super::crypto_handler::send_encrypted_message(&mut alice, &store, "bob", text, &event_tx, &tx, &peers).await);
            }
            assert_eq!(take_held("bob"), vec![durable], "only the durable frame waits");
        })
        .await;
    }

    /// One device's resend queue keeps at most its cap, the oldest going first.
    #[test]
    fn a_devices_resend_queue_is_capped() {
        let mut queue: HashMap<String, Vec<String>> = HashMap::new();
        for i in 0..QUEUE_CAP + 3 {
            queue.entry("d".into()).or_default().push(format!("f{i}"));
            bound_queue(&mut queue, "d");
        }
        assert_eq!(queue["d"].len(), QUEUE_CAP);
        assert_eq!(queue["d"][0], "f3", "the oldest went first");
    }

    /// A pin to a room we are no longer in (we left it) wins over a room that shows the
    /// device: the relay refuses a sender outside the room, so the frame is lost.
    #[tokio::test]
    async fn rr_a_pin_to_a_room_we_left_loses_to_a_live_room() {
        with_carry_book(async {
            let (_tmp, store) = store("rrp.db");
            let (mut alice, _bob) = established();
            let durable = carried_json(&HavenMessage::CrdtOpBroadcast { server_id: "srv".into(), op_json: "{}".into() }).unwrap();
            pin_parked("bob", &durable, "left-room", false);
            let mut peers = WsRoomPeers::default();
            peers.insert("dm".to_string(), std::iter::once("bob".to_string()).collect());
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _events) = tokio::sync::mpsc::channel(8);
            super::super::crypto_handler::send_encrypted_message(&mut alice, &store, "bob", &durable, &event_tx, &tx, &peers).await;
            assert_eq!(directs(&mut rx), vec![("dm".to_string(), false)], "the frame went to a room we are not in");
        })
        .await;
    }
}
