//! Age-restricted servers on phones: the gate's state for Settings and the hidden set
//! for every surface Dart draws (`node::age_gate` holds the rules).

use flutter_rust_bridge::frb;

use crate::node::age_gate::{self, Platform};
use crate::storage::MessageStore;

/// The gate as this device sees it.
pub struct AgeGateFfi {
    /// "desktop", "ios" or "android".
    pub platform: String,
    /// The identity's choice for its phones.
    pub phones_allow: bool,
    /// This Android phone's own toggle (always false elsewhere).
    pub local_allow: bool,
    /// Whether this device shows age-restricted servers.
    pub allowed_here: bool,
    /// This computer already offered the choice after an 18+ join.
    pub asked: bool,
    /// Whether this device shows channels marked NSFW: its own switch, never on while
    /// `allowed_here` is false.
    pub show_nsfw_channels: bool,
}

fn with_store<T>(f: impl FnOnce(&MessageStore) -> Result<T, String>) -> Result<T, String> {
    let store = super::storage::get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let ms = guard.as_ref().ok_or("Message store is not open")?;
    f(ms)
}

#[frb]
pub fn age_gate_status() -> Result<AgeGateFfi, String> {
    let platform = Platform::current();
    with_store(|st| {
        Ok(AgeGateFfi {
            platform: platform.name().to_string(),
            phones_allow: age_gate::held(st).is_some_and(|e| e.allow),
            local_allow: age_gate::local_allowed(st, platform),
            allowed_here: age_gate::allowed_here(st, platform),
            asked: st.load_setting(age_gate::ASKED_KEY).ok().flatten().is_some(),
            show_nsfw_channels: age_gate::shows_channels(st, platform),
        })
    })
}

/// The identity's choice for its phones. A computer only; every device of ours hears it.
#[frb]
pub fn set_age_gate_for_phones(allow: bool) -> Result<(), String> {
    with_store(|st| age_gate::author(st, Platform::current(), allow, crate::node::types::now_ms()).map(|_| ()))?;
    let _ = super::network::send_node_command(crate::node::NodeCommand::AgeGateChanged);
    Ok(())
}

/// An Android phone's own toggle; refused on every other build and on store installs.
#[frb]
pub fn set_age_gate_on_this_phone(allow: bool) -> Result<(), String> {
    with_store(|st| age_gate::set_local(st, Platform::current(), allow))?;
    let _ = super::network::send_node_command(crate::node::NodeCommand::AgeGateChanged);
    Ok(())
}

/// An Android build says at start whether a store installed it: a store build behaves
/// like an iPhone, a sideload keeps its own toggle.
#[frb]
pub fn set_age_gate_store_install(store_install: bool) -> Result<(), String> {
    if Platform::current() != Platform::Android {
        return Ok(());
    }
    if with_store(|st| age_gate::mark_store_install(st, store_install))? {
        let _ = super::network::send_node_command(crate::node::NodeCommand::AgeGateChanged);
    }
    Ok(())
}

/// The one-time offer after an 18+ join was shown on this computer.
#[frb]
pub fn mark_age_gate_asked() -> Result<(), String> {
    with_store(|st| st.save_setting(age_gate::ASKED_KEY, "1"))
}

/// This device's "Show NSFW channels" switch; refused where 18+ is not allowed. Nobody
/// else hears of it, our other devices included.
#[frb]
pub fn set_show_nsfw_channels(on: bool) -> Result<(), String> {
    with_store(|st| age_gate::set_show_channels(st, Platform::current(), on))
}

/// Every channel this device hides as NSFW, as `server:channel`, of one server or of all
/// we hold. It names channels we have no access to as well: for what must stay silent,
/// never for a count shown to the person (`ChannelFfi.nsfw_hidden`).
#[frb]
pub fn nsfw_hidden_channels(server_id: Option<String>) -> Result<Vec<String>, String> {
    let live = server_id.as_deref().and_then(super::crdt::live_server_state);
    with_store(|st| {
        let states: Vec<(String, crate::crdt::server_state::ServerState)> = match (server_id, live) {
            (Some(sid), Some(state)) => vec![(sid, state)],
            (Some(sid), None) => {
                let json = st.load_server_state(&sid)?.ok_or(format!("Server {sid} not found"))?;
                vec![(sid, serde_json::from_str(&json).map_err(|e| format!("Failed to parse server state: {e}"))?)]
            }
            (None, _) => st.load_all_servers()?.into_iter().filter_map(|(sid, json)| serde_json::from_str(&json).ok().map(|s| (sid, s))).collect(),
        };
        Ok(hidden_in(st, Platform::current(), &states))
    })
}

fn hidden_in(st: &MessageStore, platform: Platform, states: &[(String, crate::crdt::server_state::ServerState)]) -> Vec<String> {
    states
        .iter()
        .flat_map(|(sid, s)| age_gate::hidden_channels(st, platform, s).into_iter().map(move |c| format!("{sid}:{c}")))
        .collect()
}

/// Whether this device hides `channel_id` as NSFW; a store that is not open hides nothing.
pub(super) fn channel_hidden_here(server_id: &str, channel_id: &str) -> bool {
    with_store(|st| Ok(age_gate::channel_hidden_in(st, Platform::current(), server_id, channel_id))).unwrap_or(false)
}

/// Every joined server this device hides (empty on a computer or an open gate).
#[frb]
pub fn age_hidden_servers() -> Result<Vec<String>, String> {
    with_store(|st| {
        let states: Vec<(String, crate::crdt::server_state::ServerState)> = st
            .load_all_servers()?
            .into_iter()
            .filter_map(|(sid, json)| serde_json::from_str(&json).ok().map(|s| (sid, s)))
            .collect();
        Ok(age_gate::hidden_servers(st, Platform::current(), states.iter().map(|(a, b)| (a, b))))
    })
}

/// Whether a notification for `server_id` must not show. Safe in a push isolate (opens
/// the store itself); `None` when the identity is locked and nothing can be judged.
#[frb]
pub fn server_age_hidden(server_id: String) -> Option<bool> {
    crate::log::init();
    let platform = Platform::current();
    if platform == Platform::Desktop {
        return Some(false);
    }
    let Ok(Some(id)) = crate::identity::load_existing_identity() else {
        return None;
    };
    let proto = id.keypair.to_protobuf_encoding().ok()?;
    let passphrase = hex::encode(&proto[..32.min(proto.len())]);
    let db_path = crate::identity::data_dir()
        .ok()
        .and_then(|d| d.join("messages.db").to_str().map(str::to_string))?;
    let store = MessageStore::open(&db_path, &passphrase).ok()?;
    Some(age_gate::server_hidden_in(&store, platform, &server_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The silent set names every hidden channel, one we may not see included, and stays in
    /// step with the rule it reads.
    #[test]
    fn nsfwch_the_silent_set_names_every_hidden_channel() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let st = MessageStore::open(tmp.path().join("set.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let (mut state, _) = crate::crdt::testkeys::owned_state("srv", "Crew", 1);
        let cid = state.channels.keys().next().unwrap().clone();
        let states = |s: &crate::crdt::server_state::ServerState| vec![("srv".to_string(), s.clone())];
        assert!(hidden_in(&st, Platform::Desktop, &states(&state)).is_empty());
        let op = state.create_op(crate::crdt::operations::CrdtPayload::ChannelNsfwChanged { channel_id: cid.clone(), nsfw: true });
        state.apply_op(&op).unwrap();
        assert_eq!(hidden_in(&st, Platform::Desktop, &states(&state)), vec![format!("srv:{cid}")]);
        age_gate::set_show_channels(&st, Platform::Desktop, true).unwrap();
        assert!(hidden_in(&st, Platform::Desktop, &states(&state)).is_empty());
        assert_eq!(hidden_in(&st, Platform::Ios, &states(&state)), vec![format!("srv:{cid}")], "a closed phone follows no switch");
    }

    /// The surfaces themselves, over the store this process opened: the status, the set
    /// and the door of a voice room.
    #[test]
    fn nsfwch_the_app_reads_the_switch_and_joins_no_hidden_room() {
        let _s = crate::api::storage::store_test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let st = MessageStore::open(tmp.path().join("app.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let (mut state, _) = crate::crdt::testkeys::owned_state("srv", "Crew", 1);
        let cid = state.channels.keys().next().unwrap().clone();
        let op = state.create_op(crate::crdt::operations::CrdtPayload::ChannelNsfwChanged { channel_id: cid.clone(), nsfw: true });
        state.apply_op(&op).unwrap();
        st.save_server_state("srv", &serde_json::to_string(&state).unwrap()).unwrap();
        crate::api::storage::set_test_store(st);
        let join = || crate::api::network::voice_channel_join("srv".into(), cid.clone()).unwrap_err();
        assert!(!age_gate_status().unwrap().show_nsfw_channels, "the switch starts on");
        assert_eq!(nsfw_hidden_channels(None).unwrap(), vec![format!("srv:{cid}")]);
        assert_eq!(join(), "This channel is hidden on this device");
        set_show_nsfw_channels(true).unwrap();
        assert!(age_gate_status().unwrap().show_nsfw_channels);
        assert_eq!(nsfw_hidden_channels(Some("srv".into())).unwrap(), Vec::<String>::new());
        assert_eq!(join(), "Node is not running", "shown: the join goes on to the node");
    }
}
