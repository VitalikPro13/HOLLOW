//! Profile asks to devices we cannot name (A16): after a friend's accept, a sync
//! re-entry's settling and a server Welcome. Each asked device gates its answer by its
//! own `profile_audience` and our receive gates keep only what they allow, so an ask
//! widens no audience; what this module bounds is who hears an ask at all and how often.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::types::HavenMessage;

type WsCmdTx = tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>;

/// How long an asked device is left alone by the same asking device.
const ASK_EVERY: Duration = Duration::from_secs(120);
/// Asked at once by one call; the rest of a server's wait for the sweep.
const ASKS_NOW: usize = 8;
/// Asked per sweep of the waiting list (the MLS batch tick's 10 s co-member sweep).
const ASKS_PER_SWEEP: usize = 8;
/// Asks remembered per asking device, and devices waiting; a full table evicts from the
/// heaviest server's share, so one big or flooded room never starves another.
const ASKED_HELD: usize = 1024;
const WAITING_HELD: usize = 256;
/// A waiting device is asked at most this often in all, then given up on.
const TRIES: u8 = 2;

/// The scope of an accepted friend's ask; server ids never start with `~`.
const FRIEND: &str = "~friend";

/// Whom an ask is for. A server's ask reaches only its members' devices: one placed under
/// a member, or one nothing places that the server's group seats under a member. Anything
/// else in the room is a stranger (a legacy room has no door): asking it would start a key
/// exchange and tell it we cannot name it (HOL-SEC-236).
pub(crate) enum Among {
    /// The device of a friend whose accept we just took: no queue, it is asked again
    /// by its next accept.
    Friend,
    /// A server's room, with the masters its state counts as members and the devices
    /// its group seats under one (`keyx_reach::seated_in`).
    Server { id: String, members: HashSet<String>, seated: HashSet<String> },
}

impl Among {
    fn scope(&self) -> &str {
        match self {
            Among::Friend => FRIEND,
            Among::Server { id, .. } => id,
        }
    }
}

/// A server as the sweep judges its waiting devices: who is in its room now and who
/// its state counts as members.
pub(crate) struct ServerView {
    pub room: HashSet<String>,
    pub members: HashSet<String>,
    pub seated: HashSet<String>,
}

struct Waiting {
    scope: String,
    device: String,
    /// Placed under a member's master (a known relationship), so kept before the
    /// unplaced when a full list evicts and asked first.
    placed: bool,
    tries: u8,
}

/// One asking device's asks and waiting list (the harness runs many in one process).
#[derive(Default)]
struct Desk {
    asked: HashMap<String, (String, Instant)>,
    waiting: Vec<Waiting>,
}

impl Desk {
    fn fresh(&self, device: &str) -> bool {
        self.asked.get(device).is_some_and(|(_, at)| at.elapsed() < ASK_EVERY)
    }

    fn note_asked(&mut self, scope: &str, device: &str) {
        if !self.asked.contains_key(device)
            && self.asked.len() >= ASKED_HELD
            && let Some(heavy) = heaviest(self.asked.values().map(|(s, _)| s.as_str()))
            && let Some(oldest) = self.asked.iter().filter(|(_, (s, _))| *s == heavy).min_by_key(|(_, (_, at))| *at).map(|(d, _)| d.clone())
        {
            self.asked.remove(&oldest);
        }
        self.asked.insert(device.to_string(), (scope.to_string(), Instant::now()));
    }

    fn enqueue(&mut self, scope: &str, device: &str, placed: bool, tries: u8) {
        if self.waiting.iter().any(|w| w.scope == scope && w.device == device) {
            return;
        }
        if self.waiting.len() >= WAITING_HELD
            && let Some(heavy) = heaviest(self.waiting.iter().map(|w| w.scope.as_str()))
        {
            let share = || self.waiting.iter().enumerate().filter(|(_, w)| w.scope == heavy);
            if let Some((i, _)) = share().rfind(|(_, w)| !w.placed).or_else(|| share().next_back()) {
                self.waiting.remove(i);
            }
        }
        self.waiting.push(Waiting { scope: scope.to_string(), device: device.to_string(), placed, tries });
    }
}

/// The scope holding the most entries; ties go to the greatest id, so the pick is stable.
fn heaviest<'a>(scopes: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for s in scopes {
        *count.entry(s).or_default() += 1;
    }
    count.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(b.0))).map(|(s, _)| s.to_string())
}

static BOOK: LazyLock<Mutex<HashMap<String, Desk>>> = LazyLock::new(Default::default);

/// Run `f` on `local_device`'s desk. Only in-memory work runs under this lock: callers
/// read the store before taking it.
fn with_desk<R>(local_device: &str, f: impl FnOnce(&mut Desk) -> R) -> R {
    let mut book = BOOK.lock().unwrap_or_else(|p| p.into_inner());
    let desk = book.entry(local_device.to_string()).or_default();
    desk.asked.retain(|_, (_, at)| at.elapsed() < ASK_EVERY);
    let out = f(desk);
    if desk.asked.is_empty() && desk.waiting.is_empty() {
        book.remove(local_device);
    }
    out
}

/// Every stored (device -> master) link.
fn stored_links(store: &crate::storage::MessageStore) -> HashMap<String, String> {
    store.get_all_device_links().map(|links| links.into_iter().collect()).unwrap_or_default()
}

/// The master `device` speaks for as far as we know: the resolver's, else a stored link.
fn master_of(links: &HashMap<String, String>, device: &str) -> Option<String> {
    let resolved = super::resolver::resolve(device);
    if resolved != device {
        return Some(resolved);
    }
    links.get(device).cloned()
}

/// A named profile row for `master`: we can already show who it is.
fn named(store: &crate::storage::MessageStore, master: &str) -> bool {
    store.load_profile_light(master).is_ok_and(|p| p.is_some_and(|p| !p.display_name.trim().is_empty()))
}

/// Whether `device` should be asked for, `Some(placed)` if so: never our own, a revoked,
/// blocked or disowned device or a bare master id; never a device placed under a master
/// we can name already or, for a server, under a master that is not its member, nor an
/// unplaced device its group does not seat. `server` = (members, seated).
fn wanted(
    store: &crate::storage::MessageStore,
    links: &HashMap<String, String>,
    device: &str,
    server: Option<(&HashSet<String>, &HashSet<String>)>,
    local_master: &str,
) -> Option<bool> {
    if super::resolver::is_bare_master(device)
        || super::resolver::same_identity(device, local_master)
        || super::resolver::is_revoked(device)
        || super::blocklist::is_blocked(device)
    {
        return None;
    }
    let Some(master) = master_of(links, device) else {
        return server.is_none_or(|(_, seated)| seated.contains(device)).then_some(false);
    };
    if master == local_master
        || super::blocklist::is_blocked(&master)
        || super::resolver::disowns(&master, device)
        || server.is_some_and(|(m, _)| !m.contains(&master))
        || named(store, &master)
    {
        return None;
    }
    Some(true)
}

/// The devices to ask among `devices`, placed ones first, each group by id.
fn candidates(
    store: &crate::storage::MessageStore,
    devices: impl IntoIterator<Item = String>,
    among: &Among,
    local_master: &str,
) -> Vec<(String, bool)> {
    let links = stored_links(store);
    let server = match among {
        Among::Friend => None,
        Among::Server { members, seated, .. } => Some((members, seated)),
    };
    let mut out: Vec<(String, bool)> = devices
        .into_iter()
        .collect::<HashSet<String>>()
        .into_iter()
        .filter_map(|d| wanted(store, &links, &d, server, local_master).map(|placed| (d, placed)))
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn send(ws_cmd_tx: &WsCmdTx, devices: &[String]) {
    for device in devices {
        super::olm_lane::carry(ws_cmd_tx, device, None, &HavenMessage::ProfileRequest, super::olm_lane::NoSession::Queue);
    }
}

/// Ask those of `devices` we cannot name for their profiles: at most [`ASKS_NOW`] now,
/// none asked by `local_device` within [`ASK_EVERY`]; for a server the rest, and those
/// asked now, wait for [`sweep`]. Returns the devices asked now.
pub(crate) fn ask(
    ws_cmd_tx: &WsCmdTx,
    store: &crate::storage::MessageStore,
    devices: impl IntoIterator<Item = String>,
    among: &Among,
    local_master: &str,
    local_device: &str,
) -> Vec<String> {
    let cands = candidates(store, devices, among, local_master);
    if cands.is_empty() {
        return Vec::new();
    }
    let scope = among.scope();
    let waits = matches!(among, Among::Server { .. });
    let out = with_desk(local_device, |desk| {
        let mut out = Vec::new();
        for (device, placed) in cands {
            let now = out.len() < ASKS_NOW && !desk.fresh(&device);
            if now {
                desk.note_asked(scope, &device);
                out.push(device.clone());
            }
            if waits {
                desk.enqueue(scope, &device, placed, u8::from(now));
            }
        }
        out
    });
    send(ws_cmd_tx, &out);
    out
}

/// [`ask`] off the event loop, on a leased store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_in_background(
    ws_cmd_tx: &WsCmdTx,
    db_path: &str,
    db_passphrase: &str,
    devices: Vec<String>,
    among: Among,
    local_master: &str,
    local_device: &str,
) {
    let (tx, path, pass) = (ws_cmd_tx.clone(), db_path.to_string(), db_passphrase.to_string());
    let (me, device) = (local_master.to_string(), local_device.to_string());
    let run = move || {
        let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) else { return };
        let asked = ask(&tx, &store, devices, &among, &me, &device);
        if !asked.is_empty() {
            hollow_log!("[HOLLOW-PROFILE] Asked {} device(s) in {} we cannot name for their profiles", asked.len(), among.scope());
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => drop(rt.spawn_blocking(run)),
        Err(_) => run(),
    }
}

/// The servers `local_device` has devices waiting in, for the caller to describe.
pub(crate) fn waiting_servers(local_device: &str) -> Vec<String> {
    let book = BOOK.lock().unwrap_or_else(|p| p.into_inner());
    let Some(desk) = book.get(local_device) else { return Vec::new() };
    let mut out: Vec<String> = desk.waiting.iter().map(|w| w.scope.clone()).collect::<HashSet<_>>().into_iter().collect();
    out.sort();
    out
}

/// One pass over the waiting list: a device that left its server's room, can be named
/// now or is no longer a member's leaves it; of the rest whose window passed at most
/// [`ASKS_PER_SWEEP`] are asked, taking turns across servers, and a device asked
/// [`TRIES`] times leaves. Returns the devices asked.
pub(crate) fn sweep(
    ws_cmd_tx: &WsCmdTx,
    store: &crate::storage::MessageStore,
    views: &HashMap<String, ServerView>,
    local_master: &str,
    local_device: &str,
) -> Vec<String> {
    let listed: Vec<(String, String)> = {
        let book = BOOK.lock().unwrap_or_else(|p| p.into_inner());
        book.get(local_device).map(|d| d.waiting.iter().map(|w| (w.scope.clone(), w.device.clone())).collect()).unwrap_or_default()
    };
    if listed.is_empty() {
        return Vec::new();
    }
    let links = stored_links(store);
    let keep: HashSet<(String, String)> = listed
        .iter()
        .filter(|(scope, device)| {
            views.get(scope).is_some_and(|v| v.room.contains(device) && wanted(store, &links, device, Some((&v.members, &v.seated)), local_master).is_some())
        })
        .cloned()
        .collect();
    let judged: HashSet<(String, String)> = listed.into_iter().collect();
    let out = with_desk(local_device, |desk| {
        desk.waiting.retain(|w| {
            let key = (w.scope.clone(), w.device.clone());
            !judged.contains(&key) || keep.contains(&key)
        });
        // Taking turns: each pass asks at most one device of each server, placed first.
        let mut picked: Vec<usize> = Vec::new();
        loop {
            let mut served: HashSet<&str> = HashSet::new();
            let before = picked.len();
            for placed in [true, false] {
                for (i, w) in desk.waiting.iter().enumerate() {
                    if picked.len() >= ASKS_PER_SWEEP {
                        break;
                    }
                    if w.placed == placed
                        && !picked.contains(&i)
                        && !served.contains(w.scope.as_str())
                        && judged.contains(&(w.scope.clone(), w.device.clone()))
                        && !desk.fresh(&w.device)
                        && !picked.iter().any(|&p| desk.waiting[p].device == w.device)
                    {
                        served.insert(w.scope.as_str());
                        picked.push(i);
                    }
                }
            }
            if picked.len() == before || picked.len() >= ASKS_PER_SWEEP {
                break;
            }
        }
        picked.sort_unstable();
        let mut asked = Vec::new();
        for i in picked.into_iter().rev() {
            let mut w = desk.waiting.remove(i);
            w.tries = w.tries.saturating_add(1);
            asked.push((w.scope.clone(), w.device.clone()));
            if w.tries < TRIES {
                // To the back, so the next sweep starts with the servers this one skipped.
                desk.waiting.push(w);
            }
        }
        for (scope, device) in &asked {
            desk.note_asked(scope, device);
        }
        asked.into_iter().rev().map(|(_, d)| d).collect::<Vec<String>>()
    });
    send(ws_cmd_tx, &out);
    out
}

/// [`sweep`] off the event loop, on a leased store; does nothing while nobody waits.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sweep_in_background(
    ws_cmd_tx: &WsCmdTx,
    mls: Option<&crate::crypto::MlsManager>,
    db_path: &str,
    db_passphrase: &str,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    local_master: &str,
    local_device: &str,
) {
    let servers = waiting_servers(local_device);
    if servers.is_empty() {
        return;
    }
    let views: HashMap<String, ServerView> = servers
        .into_iter()
        .filter_map(|sid| {
            let members = server_states.get(&sid)?.members.keys().cloned().collect();
            let room = ws_room_peers.get(&sid).cloned().unwrap_or_default();
            let seated = mls.map(|m| super::keyx_reach::seated_in(m, server_states, &sid).into_iter().collect()).unwrap_or_default();
            Some((sid, ServerView { room, members, seated }))
        })
        .collect();
    let (tx, path, pass) = (ws_cmd_tx.clone(), db_path.to_string(), db_passphrase.to_string());
    let (me, device) = (local_master.to_string(), local_device.to_string());
    tokio::task::spawn_blocking(move || {
        let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) else { return };
        let asked = sweep(&tx, &store, &views, &me, &device);
        if !asked.is_empty() {
            hollow_log!("[HOLLOW-PROFILE] Asked {} waiting device(s) we cannot name for their profiles", asked.len());
        }
    });
}

/// The members of `server_id` as its state counts them, for [`Among::Server`].
pub(crate) fn members_of(server_states: &HashMap<String, crate::crdt::server_state::ServerState>, server_id: &str) -> HashSet<String> {
    server_states.get(server_id).map(|s| s.members.keys().cloned().collect()).unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn forget_for_test() {
    BOOK.lock().unwrap_or_else(|p| p.into_inner()).clear();
}

/// Every device `local_device` asked inside the window or keeps waiting.
#[cfg(test)]
pub(crate) fn touched_for_test(local_device: &str) -> HashSet<String> {
    let book = BOOK.lock().unwrap_or_else(|p| p.into_inner());
    book.get(local_device).map(|d| d.asked.keys().cloned().chain(d.waiting.iter().map(|w| w.device.clone())).collect()).unwrap_or_default()
}

/// The devices `local_device` keeps waiting.
#[cfg(test)]
pub(crate) fn waiting_for_test(local_device: &str) -> Vec<String> {
    let book = BOOK.lock().unwrap_or_else(|p| p.into_inner());
    book.get(local_device).map(|d| d.waiting.iter().map(|w| w.device.clone()).collect()).unwrap_or_default()
}

/// As if `local_device` had just asked `device` by another path.
#[cfg(test)]
pub(crate) fn mark_asked_for_test(local_device: &str, device: &str) {
    with_desk(local_device, |d| d.note_asked("~test", device));
}

/// Move every ask `local_device` made `by` into the past.
#[cfg(test)]
pub(crate) fn age_for_test(local_device: &str, by: Duration) {
    let mut book = BOOK.lock().unwrap_or_else(|p| p.into_inner());
    for (_, at) in book.get_mut(local_device).into_iter().flat_map(|d| d.asked.values_mut()) {
        if let Some(t) = at.checked_sub(by) {
            *at = t;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::resolver;

    type Rx = tokio::sync::mpsc::UnboundedReceiver<crate::node::ws_client::WsCommand>;

    fn store(name: &str) -> (crate::test_tmp::TestDir, crate::storage::MessageStore) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join(name).to_str().unwrap().to_string();
        let pass = "a1".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        (tmp, store)
    }

    fn fresh() -> (std::sync::MutexGuard<'static, ()>, WsCmdTx, Rx) {
        let g = resolver::test_lock();
        resolver::clear_all();
        forget_for_test();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (g, tx, rx)
    }

    fn server(id: &str, members: &[&str], seated: &[String]) -> Among {
        Among::Server { id: id.to_string(), members: members.iter().map(|m| m.to_string()).collect(), seated: seated.iter().cloned().collect() }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|d| d.to_string()).collect()
    }

    fn many(prefix: &str, n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{prefix}-{i:04}")).collect()
    }

    /// A16: who an ask reaches: a device we cannot place, or one placed under a member's
    /// master we hold no name for; never our own, a revoked, blocked or disowned device,
    /// a bare master id, a device placed under a master we can name already (by the
    /// resolver or by a stored link alone), nor a server's stranger: placed under a
    /// master that is not its member, or placed nowhere and unseated by its group
    /// (HOL-SEC-236). Once per window per asking device.
    #[test]
    fn only_a_device_we_cannot_name_is_asked_and_only_once() {
        let (_g, tx, _rx) = fresh();
        let (_tmp, store) = store("names.db");
        let (me, my_dev, sibling) = ("a16-me", "a16-my-dev", "a16-sibling");
        resolver::seed_self(me, &[my_dev.to_string(), sibling.to_string()]);
        // Placed and named: a stored link and the resolver, and a named profile row.
        store.save_device_list("a16-named", "{}", 1, &["a16-named-dev".to_string()], 1).unwrap();
        resolver::update("a16-named-dev", "a16-named");
        store.save_profile_card("a16-named", "Named", 1, "", None).unwrap();
        // The resolver alone places it under the named master.
        resolver::update("a16-unlinked-dev", "a16-named");
        // A stored link alone places it under a named master the resolver holds no roster of.
        store.save_device_list("a16-linked", "{}", 1, &["a16-linked-dev".to_string()], 1).unwrap();
        store.save_profile_card("a16-linked", "Linked", 1, "", None).unwrap();
        // Placed under a member, but no name held for it.
        store.save_device_list("a16-nameless", "{}", 1, &["a16-nameless-dev".to_string()], 1).unwrap();
        resolver::update("a16-nameless-dev", "a16-nameless");
        // Placed, with a profile row whose name is blank.
        resolver::update("a16-blank-dev", "a16-blank");
        store.save_profile_card("a16-blank", " ", 1, "", None).unwrap();
        // Placed under a nameless master that is no member of the server.
        resolver::update("a16-stranger-dev", "a16-stranger");
        // A master id the held roster does not count as a device (G1).
        resolver::note_roster("a16-bare");
        resolver::update("a16-bare-dev", "a16-bare");
        // A device the held roster of a member does not count.
        resolver::update("a16-roster-dev", "a16-nameless2");
        store.save_device_list("a16-nameless2", "{}", 1, &["a16-disowned-dev".to_string()], 1).unwrap();
        // Ours, or a blocked master's, by a stored link alone.
        store.save_device_list(me, "{}", 1, &["a16-own-linked-dev".to_string()], 1).unwrap();
        store.save_device_list("a16-blocked", "{}", 1, &["a16-blocked-linked-dev".to_string()], 1).unwrap();
        resolver::mark_revoked(&["a16-revoked".to_string()]);
        crate::node::blocklist::block("a16-blocked");
        let members = [me, "a16-named", "a16-linked", "a16-nameless", "a16-blank", "a16-bare", "a16-nameless2", "a16-revoked", "a16-blocked"];
        let all = [
            "a16-named-dev", "a16-unlinked-dev", "a16-linked-dev", "a16-nameless-dev", "a16-a-unplaced", "a16-blank-dev", "a16-stranger-dev", "a16-unseated",
            "a16-bare", "a16-disowned-dev", sibling, my_dev, me, "a16-own-linked-dev", "a16-revoked", "a16-blocked", "a16-blocked-linked-dev",
        ];
        let seated = ids(&["a16-a-unplaced"]);
        let asked = ask(&tx, &store, ids(&all), &server("s1", &members, &seated), me, my_dev);
        crate::node::blocklist::unblock("a16-blocked");
        assert_eq!(asked, ["a16-blank-dev", "a16-nameless-dev", "a16-a-unplaced"], "only the devices we cannot name, placed ones first");
        assert!(ask(&tx, &store, ids(&["a16-nameless-dev", "a16-a-unplaced"]), &server("s1", &members, &seated), me, my_dev).is_empty(), "asked again inside the window");
        assert_eq!(ask(&tx, &store, ids(&["a16-a-unplaced"]), &Among::Friend, me, "a16-other-node"), ["a16-a-unplaced"], "the window is per asking device");
        // A friend's ask knows no member list: a device placed under its master is asked.
        assert_eq!(ask(&tx, &store, ids(&["a16-stranger-dev"]), &Among::Friend, me, my_dev), ["a16-stranger-dev"], "a friend's device");
        // Our own device by a stored link alone, before the resolver holds our roster.
        resolver::clear_all();
        forget_for_test();
        assert!(ask(&tx, &store, ids(&["a16-own-linked-dev"]), &server("s1", &members, &seated), me, my_dev).is_empty(), "our own device by its link");
    }

    /// A16: one call asks at most its share now; the rest of a server's devices, and
    /// those asked now, wait for the sweep, which asks a few per pass taking turns
    /// across servers and gives a device up after its tries.
    #[test]
    fn the_rest_wait_and_each_sweep_asks_a_few_taking_turns() {
        let (_g, tx, _rx) = fresh();
        let (_tmp, store) = store("sweep.db");
        let (me, dev) = ("a16-me", "a16-dev");
        let big = many("a16-big", 20);
        let small = many("a16-small", 3);
        let tiny = many("a16-tiny", 3);
        let asked = ask(&tx, &store, big.clone(), &server("big", &[], &big), me, dev);
        assert_eq!(asked, big[..ASKS_NOW], "one call asks its share now, in order");
        let views = |room: &[String]| {
            HashMap::from([
                ("big".to_string(), ServerView { room: room.iter().cloned().collect(), members: HashSet::from(["a16-named-now".to_string()]), seated: big.iter().cloned().collect() }),
                ("small".to_string(), ServerView { room: small.iter().cloned().collect(), members: HashSet::new(), seated: small.iter().cloned().collect() }),
                ("tiny".to_string(), ServerView { room: tiny.iter().cloned().collect(), members: HashSet::new(), seated: tiny.iter().cloned().collect() }),
            ])
        };
        // Small servers' devices joined the list after the big one's: the sweep takes turns.
        with_desk(dev, |d| {
            for (scope, list) in [("small", &small), ("tiny", &tiny)] {
                for s in list {
                    d.enqueue(scope, s, false, 0);
                }
            }
        });
        let swept = sweep(&tx, &store, &views(&big), me, dev);
        assert_eq!(swept.len(), ASKS_PER_SWEEP, "a sweep asks its share: {swept:?}");
        assert!(small.iter().all(|s| swept.contains(s)), "a small server is not starved behind a big one: {swept:?}");
        let second = sweep(&tx, &store, &views(&big), me, dev);
        let third = sweep(&tx, &store, &views(&big), me, dev);
        let mut all: Vec<&String> = asked.iter().chain(&swept).chain(&second).chain(&third).collect();
        all.sort();
        all.dedup();
        let total = big.len() + small.len() + tiny.len();
        assert_eq!(all.len(), total, "every waiting device is asked once within the window");
        assert!(sweep(&tx, &store, &views(&big), me, dev).is_empty(), "nobody is asked twice inside the window");
        // Past the window each is asked once more, then given up on; a device gone from the
        // room or named meanwhile is not.
        age_for_test(dev, ASK_EVERY);
        resolver::update(&big[0], "a16-named-now");
        store.save_profile_card("a16-named-now", "Now", 1, "", None).unwrap();
        let mut again = Vec::new();
        for _ in 0..10 {
            again.extend(sweep(&tx, &store, &views(&big[..19]), me, dev));
        }
        assert!(!again.contains(&big[0]), "named meanwhile");
        assert!(!again.contains(&big[19]), "gone from the room");
        assert_eq!(again.len(), total - 2, "each asked once more: {again:?}");
        age_for_test(dev, ASK_EVERY);
        assert!(sweep(&tx, &store, &views(&big), me, dev).is_empty(), "given up after its tries");
        assert!(waiting_servers(dev).is_empty(), "nothing waits");
    }

    /// A16: the sweep asks no stranger: a waiting device later placed under a master that
    /// is not the server's member leaves the list unasked.
    #[test]
    fn a_waiting_device_placed_under_a_non_member_is_not_asked() {
        let (_g, tx, _rx) = fresh();
        let (_tmp, store) = store("stranger.db");
        let (me, dev) = ("a16-me", "a16-dev");
        let room = many("a16-room", ASKS_NOW + 2);
        ask(&tx, &store, room.clone(), &server("s", &["a16-member"], &room), me, dev);
        let late = &room[ASKS_NOW];
        resolver::update(late, "a16-not-member");
        let views = HashMap::from([("s".to_string(), ServerView { room: room.iter().cloned().collect(), members: HashSet::from(["a16-member".to_string()]), seated: room.iter().cloned().collect() })]);
        let swept = sweep(&tx, &store, &views, me, dev);
        assert_eq!(swept, [room[ASKS_NOW + 1].clone()], "the stranger stays unasked");
    }

    /// HOL-SEC-236: the sweep judges seating again: a waiting device nothing places that
    /// its group no longer seats leaves the list unasked; one still seated is asked.
    #[test]
    fn a_waiting_unplaced_device_its_group_no_longer_seats_is_not_asked() {
        let (_g, tx, _rx) = fresh();
        let (_tmp, store) = store("unseated.db");
        let (me, dev) = ("a16-me", "a16-dev");
        let room = many("a16-seat", ASKS_NOW + 2);
        ask(&tx, &store, room.clone(), &server("s", &["a16-member"], &room), me, dev);
        let (kept, gone) = (&room[ASKS_NOW], &room[ASKS_NOW + 1]);
        assert!(waiting_for_test(dev).contains(gone), "precondition: the device waits");
        let still: Vec<String> = room.iter().filter(|d| *d != gone).cloned().collect();
        let views = HashMap::from([("s".to_string(), ServerView { room: room.iter().cloned().collect(), members: HashSet::from(["a16-member".to_string()]), seated: still.into_iter().collect() })]);
        let swept = sweep(&tx, &store, &views, me, dev);
        assert_eq!(swept, std::slice::from_ref(kept), "the unseated device stays unasked");
        assert!(!waiting_for_test(dev).contains(gone), "the unseated device left the list");
    }

    /// A16: a full ask table or waiting list evicts from the heaviest server's share: a
    /// flood in one room never starves another server's asks.
    #[test]
    fn a_full_table_evicts_from_the_heaviest_share() {
        let (_g, tx, _rx) = fresh();
        let (_tmp, store) = store("full.db");
        let (me, dev) = ("a16-me", "a16-dev");
        let flood = many("a16-flood", ASKED_HELD + 64);
        for chunk in flood.chunks(ASKS_NOW) {
            ask(&tx, &store, chunk.to_vec(), &server("flooded", &[], chunk), me, dev);
        }
        let (asked, waiting) = with_desk(dev, |d| (d.asked.len(), d.waiting.len()));
        assert_eq!((asked, waiting), (ASKED_HELD, WAITING_HELD), "both stay bounded");
        assert_eq!(ask(&tx, &store, ids(&["a16-other"]), &server("other", &[], &ids(&["a16-other"])), me, dev), ["a16-other"], "another server still asks");
        assert_eq!(ask(&tx, &store, ids(&["a16-friend"]), &Among::Friend, me, dev), ["a16-friend"], "a friend's ask too");
        let kept = with_desk(dev, |d| (d.asked.contains_key("a16-other"), d.waiting.iter().any(|w| w.device == "a16-other")));
        assert_eq!(kept, (true, true), "the newcomer's entries evict the flood's, not its own");
        // A device placed under a member is kept before an unplaced one.
        resolver::update("a16-member-dev", "a16-member");
        ask(&tx, &store, ids(&["a16-member-dev"]), &server("flooded", &["a16-member"], &[]), me, dev);
        for chunk in many("a16-flood2", 64).chunks(ASKS_NOW) {
            ask(&tx, &store, chunk.to_vec(), &server("flooded", &[], chunk), me, dev);
        }
        assert!(with_desk(dev, |d| d.waiting.iter().any(|w| w.device == "a16-member-dev")), "a member's device outlives the unplaced flood");
    }
}
