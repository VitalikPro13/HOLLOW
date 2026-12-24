//! The send side of storage-node blobs (phase 1, track S5): when a DM file post is sealed into a
//! blob and signed v4, which devices its ref reaches, and the placement seam S4/S7 fill.
//!
//! A post signs v4 only while the relay this device is logged in to says it keeps builds older
//! than 0.15 out: one signature reaches every device of the conversation, and a 0.14 device drops
//! a v4 post whole.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use super::blob::{self, BlobId, BlobIndex, BlobKey, NoncePrefix, SealedBlob};
use super::blob_ref::{BlobRef, SCOPE_PERSONAL};
use super::node_offer::NodeAddr;

/// The first minor version every peer must run before a post may sign v4 (W1 verifies it).
pub(crate) const V4_FLOOR: u64 = 15;

/// What each device's relay said at login; no entry = no relay session.
fn floors() -> &'static Mutex<HashMap<String, Option<u64>>> {
    static F: OnceLock<Mutex<HashMap<String, Option<u64>>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

/// What the relay `device` is logged in to stated on this session: the oldest build it lets in
/// (`floor`, a `relay_session::version_rank`), or `None` (an older relay, `OLD_CLIENTS=admit`).
/// The node loop writes it from `WsEvent::RelayFloor` on every login and resume. Only the main
/// node's loop writes it: the push fetch logs in as the SAME device, so a call from the shared
/// login (`ws_client::connect_and_auth`) or the fetch would flip the main node's switch (source
/// guard `s5_only_the_main_nodes_session_writes_the_relay_floor`).
pub(crate) fn note_relay_floor(device: &str, floor: Option<u64>) {
    floors().lock().unwrap_or_else(|e| e.into_inner()).insert(device.to_owned(), floor);
}

/// `device` has no relay session (`SessionLost`, and a node's start): what the last relay said
/// no longer holds, and nothing is known until the next login.
pub(crate) fn forget_relay_floor(device: &str) {
    floors().lock().unwrap_or_else(|e| e.into_inner()).remove(device);
}

/// The floor `device`'s relay last told it, for tests.
#[cfg(test)]
pub(crate) fn relay_floor_of(device: &str) -> Option<u64> {
    floors().lock().unwrap_or_else(|e| e.into_inner()).get(device).copied().flatten()
}

/// Whether a new post of `device` may sign v4: false until its relay says it keeps pre-0.15
/// builds out (fail closed). Any task reads it, the staging FFI included.
pub(crate) fn sends_allowed(device: &str) -> bool {
    floors().lock().unwrap_or_else(|e| e.into_inner()).get(device).is_some_and(|f| f.is_some_and(|f| f >= V4_FLOOR))
}

/// Whether `device`'s relay said on this session what it lets in, whatever it said.
pub(crate) fn relay_answered(device: &str) -> bool {
    floors().lock().unwrap_or_else(|e| e.into_inner()).contains_key(device)
}

/// Whether `own` is a silence and no refusal: `device` has no relay session, or our node did
/// not answer at all. A large send, which has a row, waits for either; what a relay or node
/// that DID answer refuses (no floor, another key, a node that turned us away) stands. A
/// device its owner removed waits too: nobody takes its posts, and a removal can be taken back.
pub(crate) fn unanswered(
    store: &crate::storage::MessageStore,
    local_master: &str,
    device: &str,
    own: &Result<Lane, OwnWhy>,
) -> bool {
    if super::roster_book::own_removal(store).is_some() {
        return true;
    }
    match own {
        Err(OwnWhy::NoFloor) => !relay_answered(device),
        Err(OwnWhy::NodeDown) => super::node_offer::own_node(store, local_master).is_some_and(|addr| {
            !super::hbp_client::turned_away(&super::hbp_client::NodeTarget { addr, own: true })
        }),
        _ => false,
    }
}

/// The floor a login told, as the node loop notes it.
pub(crate) fn told_floor(floor: Option<u64>) -> Option<u64> {
    #[cfg(feature = "test-relay-floor")]
    let floor = floor.or_else(floor_override);
    floor
}

#[cfg(all(feature = "test-relay-floor", not(debug_assertions)))]
compile_error!("test-relay-floor is a local test override and never builds into a release");

/// QL1 (local and fleet work on a relay that tells no floor): with the `test-relay-floor`
/// feature, `HOLLOW_TEST_RELAY_FLOOR` stands in for the relay's answer at login, never on the
/// official relay. Read in the node loop, which knows its relay.
#[cfg(feature = "test-relay-floor")]
fn floor_override() -> Option<u64> {
    let floor = std::env::var("HOLLOW_TEST_RELAY_FLOOR").ok().and_then(|v| v.trim().parse::<u64>().ok())?;
    let relay = super::ws_client::relay_domain()?;
    super::fleet_relay_guard::production_reason(&relay).is_none().then_some(floor)
}

/// The node a DM file post is sealed for, `None` when the post stays v2/v3: a DM (Saved
/// messages too), our own node configured by a counted device, a whole file in hand of 1
/// byte to the blob cap, and the relay floor.
pub(crate) fn wants_blob(
    store: &crate::storage::MessageStore,
    local_master: &str,
    device: &str,
    dm: bool,
    size: u64,
) -> Option<NodeAddr> {
    if !dm || size == 0 || size > blob::MAX_SIZE || !sends_allowed(device) {
        return None;
    }
    let node = super::node_offer::own_node(store, local_master)?;
    node.node_id().is_some().then_some(node)
}

// -- The route (S7, D7): the one place that decides where a DM file goes --

/// Which upload lane a file takes on our node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    /// Up to the direct cap: sealed in RAM (S5).
    Small,
    /// Over it: the large send path's one bounded pass.
    Large,
}

impl Lane {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Lane::Small => "small",
            Lane::Large => "large",
        }
    }
}

/// Why our own node does not get a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OwnWhy {
    /// A channel post (never on a personal node).
    NotDm,
    Empty,
    /// The relay has not said it keeps pre-0.15 builds out (fail closed, D13).
    NoFloor,
    NoNode,
    /// No status verified within ten minutes.
    NodeDown,
    NodeFull,
    /// Over the node's file size limit (padded plaintext).
    OverLimit(u64),
    /// Over what the node can ever reserve (quota, a daily byte budget) or the blob cap.
    TooBig,
    NoSpace,
    /// A photo, raw or sound file over the direct cap past the in-memory clean
    /// (`strip_stream::WHOLE_MAX`): the pass would refuse it.
    TooBigToClean,
}

/// Why a file over the direct cap is not sent (nothing else carries it since Hollow Share
/// went): the line the person reads names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RefuseWhy {
    OverLimit(u64),
    NodeDown,
    NodeFull,
    TooBig,
    NoSpace,
    /// No node of ours, or nothing that may sign a node post yet (D13).
    NoNode,
    /// The friend declined our node.
    Declined,
    /// We never offered our node to the friend (or they are blocked: they see nothing).
    NotOffered,
    /// Our node answers only on our own network (Q7): never offered to a friend.
    HomeOnly,
    /// A photo, raw or sound file past the in-memory clean.
    TooBigToClean,
}

impl RefuseWhy {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            RefuseWhy::OverLimit(_) => "over_limit",
            RefuseWhy::NodeDown => "node_down",
            RefuseWhy::NodeFull => "node_full",
            RefuseWhy::TooBig => "too_big",
            RefuseWhy::NoSpace => "no_space",
            RefuseWhy::NoNode => "no_node",
            RefuseWhy::Declined => "declined",
            RefuseWhy::NotOffered => "not_offered",
            RefuseWhy::HomeOnly => "home_only",
            RefuseWhy::TooBigToClean => "too_big_to_clean",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FriendPath {
    /// Bytes to the friend's devices (up to the direct cap).
    Direct,
    /// The friend's devices get the ref; over the direct cap, only the ref (node-only).
    Node,
    /// Over the direct cap and not through our node: not sent at all.
    Refused(RefuseWhy),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Route {
    pub own: Result<Lane, OwnWhy>,
    pub friend: FriendPath,
}

/// The friend's answer to our live offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Accepted,
    /// No answer yet: 0.15 lands a placeholder card, 0.16 asks them (Vitalik, Q1).
    Unanswered,
    Declined,
}

/// What a fresh status says of room (the numbers blobd reserves against).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusFacts {
    pub accepting: bool,
    pub quota_bytes: u64,
    pub max_file_bytes: Option<u64>,
    /// Every daily byte budget (device, lineage, scope) the node states.
    pub byte_caps: Vec<u64>,
}

impl StatusFacts {
    pub(crate) fn from_body(v: &serde_json::Value) -> StatusFacts {
        let caps = v.get("budgets");
        let byte_caps = ["device_bytes", "lineage_bytes", "scope_bytes"]
            .iter()
            .filter_map(|k| caps.and_then(|c| c.get(*k)).and_then(|n| n.as_u64()))
            .collect();
        StatusFacts {
            accepting: v.get("accepting").and_then(|a| a.as_bool()).unwrap_or(false),
            quota_bytes: v.get("quota_bytes").and_then(|q| q.as_u64()).unwrap_or(0),
            max_file_bytes: v.get("max_file_bytes").and_then(|m| m.as_u64()),
            byte_caps,
        }
    }
}

/// Our own node as the route sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeFacts {
    /// Its endpoint passes `endpoint_canonical(friend = true)`: the only kind ever offered (Q7).
    pub public: bool,
    /// A status verified within [`STATUS_FRESH_MS`], unless the node went silent or turned
    /// us away since.
    pub status: Option<StatusFacts>,
}

/// The friend side of a DM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FriendFacts {
    /// Granted, and our held statement to them is a live offer, signed by a device we count
    /// now, naming our CURRENT node.
    pub live_offer: bool,
    pub answer: Answer,
    pub blocked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RouteFacts {
    pub dm: bool,
    /// Saved messages: our own devices only.
    pub saved: bool,
    pub size: u64,
    pub floor: bool,
    pub node: Option<NodeFacts>,
    pub free_disk: Option<u64>,
    /// `None` for Saved messages.
    pub friend: Option<FriendFacts>,
    /// The file is a photo, raw or sound file the pass could not clean in memory
    /// (`strip_stream::too_big_to_clean`); false where nobody read it.
    pub too_big_to_clean: bool,
}

/// A status older than this is refreshed before a send judges by it.
pub(crate) const STATUS_FRESH_MS: i64 = 10 * 60 * 1000;
/// The disk a large send's copy needs beyond its own size.
pub(crate) const LARGE_COPY_SLACK: u64 = 256 * 1024 * 1024;

/// The largest file a DM sends straight to devices (the send limit).
pub(crate) fn direct_max() -> u64 {
    super::file_transfer::DEFAULT_MAX_FILE_SIZE
}

/// What the node reserves for a blob of `size` plaintext bytes (blobd: ciphertext, index,
/// and the uploader entry), judged against its quota and each day's byte budget.
pub(crate) fn reservation(size: u64) -> Option<u64> {
    let g = blob::Geometry::for_size(size).ok()?;
    g.cipher_len().checked_add(g.index_len() as u64)?.checked_add(64)
}

/// The rule (D7), pure: whether our node takes the file and how the friend gets it.
pub(crate) fn send_route(f: &RouteFacts) -> Route {
    let over = f.size > direct_max();
    let own = own_lane(f, over);
    let friend = match (&f.friend, f.saved) {
        (_, true) | (None, _) => match (&own, over) {
            (_, false) => FriendPath::Direct,
            (Ok(_), true) => FriendPath::Node,
            (Err(e), true) => FriendPath::Refused(refuse_why(e)),
        },
        (Some(fr), false) => {
            let public = f.node.as_ref().is_some_and(|n| n.public);
            if own.is_ok() && friend_takes_node(fr, public) {
                FriendPath::Node
            } else if !over {
                FriendPath::Direct
            } else {
                FriendPath::Refused(match &own {
                    Err(e) => refuse_why(e),
                    Ok(_) if !public => RefuseWhy::HomeOnly,
                    Ok(_) if fr.answer == Answer::Declined && !fr.blocked && fr.live_offer => RefuseWhy::Declined,
                    Ok(_) => RefuseWhy::NotOffered,
                })
            }
        }
    };
    Route { own, friend }
}

fn own_lane(f: &RouteFacts, over: bool) -> Result<Lane, OwnWhy> {
    if !f.dm {
        return Err(OwnWhy::NotDm);
    }
    if f.size == 0 {
        return Err(OwnWhy::Empty);
    }
    if f.size > blob::MAX_SIZE {
        return Err(OwnWhy::TooBig);
    }
    if !f.floor {
        return Err(OwnWhy::NoFloor);
    }
    let node = f.node.as_ref().ok_or(OwnWhy::NoNode)?;
    // Before the node's state: no answer of the node's can make such a file go.
    if over && f.too_big_to_clean {
        return Err(OwnWhy::TooBigToClean);
    }
    let status = node.status.as_ref().ok_or(OwnWhy::NodeDown)?;
    if let Some(limit) = status.max_file_bytes
        && blob::padded_len(f.size) > limit
    {
        return Err(OwnWhy::OverLimit(limit));
    }
    let reserve = reservation(f.size).ok_or(OwnWhy::TooBig)?;
    if reserve > status.quota_bytes || status.byte_caps.iter().any(|cap| reserve > *cap) {
        return Err(OwnWhy::TooBig);
    }
    if !status.accepting {
        return Err(OwnWhy::NodeFull);
    }
    if over && f.free_disk.is_some_and(|free| free < f.size.saturating_add(LARGE_COPY_SLACK)) {
        return Err(OwnWhy::NoSpace);
    }
    Ok(if over { Lane::Large } else { Lane::Small })
}

/// The friend half of the rule, shared with [`ref_targets`]: our node is public, we hold a
/// live offer for it to them, they did not decline, and they are not blocked.
fn friend_takes_node(fr: &FriendFacts, public: bool) -> bool {
    public && fr.live_offer && !fr.blocked && fr.answer != Answer::Declined
}

fn refuse_why(e: &OwnWhy) -> RefuseWhy {
    match e {
        OwnWhy::NodeDown => RefuseWhy::NodeDown,
        OwnWhy::NodeFull => RefuseWhy::NodeFull,
        OwnWhy::OverLimit(l) => RefuseWhy::OverLimit(*l),
        OwnWhy::TooBig => RefuseWhy::TooBig,
        OwnWhy::NoSpace => RefuseWhy::NoSpace,
        OwnWhy::TooBigToClean => RefuseWhy::TooBigToClean,
        OwnWhy::NotDm | OwnWhy::Empty | OwnWhy::NoFloor | OwnWhy::NoNode => RefuseWhy::NoNode,
    }
}

/// The friend side from the store: granted, our live offer for our current node, and the
/// answer our identity holds from them (counted signers only).
pub(crate) fn friend_facts(store: &crate::storage::MessageStore, local_master: &str, friend: &str) -> FriendFacts {
    use super::node_offer as no;
    let blocked = super::blocklist::is_blocked(friend);
    let current = no::own_node(store, local_master).and_then(|n| n.node_id());
    let row = store.node_out_get(friend);
    let offer = row.as_ref().and_then(|r| r.offer());
    let live_offer = no::grantees(store, local_master).contains(friend)
        && offer.as_ref().is_some_and(|o| {
            current.is_some()
                && o.node.as_ref().and_then(|n| n.node_id()) == current
                && no::counted_for(store, local_master, &o.by)
        });
    let answer = match row.as_ref().and_then(no::current_choice) {
        Some(c) if no::counted_for(store, friend, &c.by) => {
            if c.accept { Answer::Accepted } else { Answer::Declined }
        }
        _ => Answer::Unanswered,
    };
    FriendFacts { live_offer, answer: answer_for_build(answer), blocked }
}

/// Until W2 (the 0.15 placeholder card) is in this branch's base, an unanswered friend may
/// run 0.15 and drop a node-only header; S7 merges only on a base holding W2, and its
/// tests reach the pre-W2 rule through this seam alone.
#[cfg(not(test))]
fn answer_for_build(a: Answer) -> Answer {
    a
}

#[cfg(test)]
fn answer_for_build(a: Answer) -> Answer {
    if a == Answer::Unanswered && PRE_W2.with(|p| p.get()) { Answer::Declined } else { a }
}

#[cfg(test)]
thread_local! {
    static PRE_W2: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test seam: judge as a base without W2 would (an unanswered friend gets no node-only file).
#[cfg(test)]
pub(crate) fn set_pre_w2_for_test(on: bool) {
    PRE_W2.with(|p| p.set(on));
}

/// [`friend_takes_node`] from the store, for the fan-out: whether `friend`'s devices get our
/// ref. Status and room are the own half's business; a ref exists only if that half said yes.
pub(crate) fn friend_via_node(store: &crate::storage::MessageStore, local_master: &str, friend: &str) -> bool {
    let public = super::node_offer::own_node(store, local_master).is_some_and(|n| endpoint_public(&n));
    friend_takes_node(&friend_facts(store, local_master, friend), public)
}

/// How the friend of our post `fid` answers our node today, None outside a friend DM: a
/// decliner can no longer get a node-only post (its card says so), an unanswered one waits
/// for their accept (string 16).
pub(crate) fn friend_answer_of(store: &crate::storage::MessageStore, local_master: &str, fid: &str) -> Option<Answer> {
    let file = store.get_file_metadata(fid).ok().flatten()?;
    let friend = super::resolver::resolve(&file.context_id);
    (file.context_type == "dm" && friend != local_master).then(|| friend_facts(store, local_master, &friend).answer)
}

pub(crate) fn endpoint_public(n: &NodeAddr) -> bool {
    super::node_addr::endpoint_canonical(&n.endpoint, true).as_deref() == Ok(n.endpoint.as_str())
}

/// Every fact the route needs, from the store and the RAM status book (no network).
#[allow(clippy::too_many_arguments)]
pub(crate) fn route_facts(
    store: &crate::storage::MessageStore,
    local_master: &str,
    device: &str,
    peer_master: &str,
    dm: bool,
    size: u64,
    free_disk: Option<u64>,
) -> RouteFacts {
    #[cfg(test)]
    assert!(!super::large_send::passes_held_here(), "route facts read the store under the passes lock");
    let saved = peer_master == local_master;
    let node = super::node_offer::own_node(store, local_master).filter(|n| n.node_id().is_some()).map(|n| {
        let target = super::hbp_client::NodeTarget { addr: n.clone(), own: true };
        NodeFacts {
            public: endpoint_public(&n),
            status: super::hbp_client::fresh_status_body(&target, STATUS_FRESH_MS)
                .filter(|_| !super::hbp_client::silent(&target) && !super::hbp_client::turned_away(&target))
                .as_ref()
                .map(StatusFacts::from_body),
        }
    });
    RouteFacts {
        dm,
        saved,
        size,
        floor: sends_allowed(device),
        node,
        free_disk,
        friend: (dm && !saved).then(|| friend_facts(store, local_master, peer_master)),
        too_big_to_clean: false,
    }
}

/// The route of a file the person staged at `path` (staging, M1): [`route_facts`] plus what
/// the pass would make of the file itself, read only when it is over the direct cap.
#[allow(clippy::too_many_arguments)]
pub(crate) fn staged_route(
    store: &crate::storage::MessageStore,
    local_master: &str,
    device: &str,
    peer_master: &str,
    path: &std::path::Path,
    size: u64,
    free_disk: Option<u64>,
) -> Route {
    let mut f = route_facts(store, local_master, device, peer_master, true, size, free_disk);
    f.too_big_to_clean = size > direct_max() && super::strip_stream::too_big_to_clean(path);
    send_route(&f)
}

/// A sealed post's blob and the salt its pin hides the id under.
pub(crate) struct SealedSend {
    pub sealed: SealedBlob,
    pub salt: [u8; 16],
}

/// The plaintext hash a file id is built from, and the blob when `want`: both from ONE pass over
/// `data` (S1 F1: the id names exactly the bytes sealed). The one production source of a v4 pin.
/// A seal failure sends the post without a blob.
pub(crate) fn seal_for_send(data: &[u8], want: bool) -> (String, Option<SealedSend>) {
    if want {
        let mut salt = [0u8; 16];
        if getrandom::fill(&mut salt).is_ok()
            && let Ok(sealed) = blob::encrypt(data, data.len() as u64, |_, _| Ok(()))
        {
            return (hex::encode(sealed.plain_sha256), Some(SealedSend { sealed, salt }));
        }
        hollow_log!("[HOLLOW-FILE] Sealing a blob failed; the post goes without one");
    }
    (super::file_commit::sha256_hex(data), None)
}

/// The ref of a sealed post, shaped as receivers require (`None` if it is not).
pub(crate) fn blob_ref_for(s: &SealedSend, node: &NodeAddr) -> Option<BlobRef> {
    let r = BlobRef {
        id: s.sealed.id.hex(),
        key: s.sealed.key.hex(),
        nonce: s.sealed.prefix.hex(),
        salt: hex::encode(s.salt),
        size: s.sealed.size,
        scope: SCOPE_PERSONAL.to_owned(),
        nodes: node.node_id().into_iter().collect(),
    };
    r.refused().is_none().then_some(r)
}

/// The devices of a DM fan-out that get the ref: our own counted siblings, and the counted
/// devices of the recipient when the route delivers to them through our node
/// ([`friend_via_node`], the same predicate [`send_route`] uses). Everyone else gets the v4
/// post alone (the pin hides the blob). Never a bare master id.
pub(crate) fn ref_targets<'a>(
    store: &crate::storage::MessageStore,
    local_master: &str,
    recipient_master: &str,
    targets: impl IntoIterator<Item = &'a String>,
) -> std::collections::HashSet<String> {
    let granted = recipient_master != local_master && friend_via_node(store, local_master, recipient_master);
    let mut out = std::collections::HashSet::new();
    for t in targets {
        let identity = super::resolver::resolve(t);
        let may = identity == local_master || (identity == recipient_master && granted);
        if may && !super::node_offer::endpoint_audience(store, &identity, [t.clone()]).is_empty() {
            out.insert(t.clone());
        }
    }
    out
}

// -- Placement seam --

/// One blob to put on our node, handed over once the post's DM row is written (so it binds).
/// The placer re-seals `source` (our at-rest plaintext) through `BlobOpener::reseal`, so it can
/// only upload the pinned ciphertext, and it re-checks `blob_ref::bound_blob` before its first
/// byte and before it records `placed` (a post hidden meanwhile is never uploaded).
#[allow(dead_code)] // read by the placer S4/S7 register
pub(crate) struct PlaceJob {
    pub fid: String,
    pub node: NodeAddr,
    pub id: BlobId,
    pub index: BlobIndex,
    pub key: BlobKey,
    pub prefix: NoncePrefix,
    pub size: u64,
    pub source: std::path::PathBuf,
    pub local_master: String,
    pub device: String,
    pub db_path: String,
    pub db_passphrase: String,
}

impl std::fmt::Debug for PlaceJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaceJob").field("fid", &self.fid).field("size", &self.size).finish_non_exhaustive()
    }
}

pub(crate) type PlaceFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// What uploads a blob (S4's client, S7's retries). Registered per device, so nodes sharing one
/// process (the harness) never cross identities.
pub(crate) trait BlobPlacer: Send + Sync {
    fn place(&self, job: PlaceJob) -> PlaceFuture;
}

fn placers() -> &'static Mutex<HashMap<String, Arc<dyn BlobPlacer>>> {
    static P: OnceLock<Mutex<HashMap<String, Arc<dyn BlobPlacer>>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

#[allow(dead_code)] // set by S4/S7 at node start
pub(crate) fn set_placer(device: &str, p: Option<Arc<dyn BlobPlacer>>) {
    let mut m = placers().lock().unwrap_or_else(|e| e.into_inner());
    match p {
        Some(p) => m.insert(device.to_owned(), p),
        None => m.remove(device),
    };
}

/// Hand a job to this device's placer, if one is set; the durable row was written with the ref,
/// before the DM row. The post never waits for it.
pub(crate) fn enqueue(job: PlaceJob) {
    let placer = placers().lock().unwrap_or_else(|e| e.into_inner()).get(&job.device).cloned();
    if let Some(p) = placer {
        tokio::spawn(p.place(job));
    }
}

#[cfg(test)]
#[path = "blob_send_tests.rs"]
mod tests;
