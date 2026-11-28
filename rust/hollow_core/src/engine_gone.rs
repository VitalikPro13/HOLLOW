//! The hang-up a dead Flutter engine cannot send (Android `EngineGone.kt`): MainActivity's
//! engine went with a DM call up, so the call's end leaves through the same node command Dart's
//! `call_send_signal(peer, "end", call_id)` queues (Olm `CallSignal`, saved before it is sent).

use crate::api::network::get_node;
use crate::node::NodeCommand;

/// Longer than any peer or call id; anything over it is not one.
const MAX_ID_LEN: usize = 256;

/// Queues the call's end for the running node. Never waits: the caller is Android's main thread,
/// and a full command queue loses this hang-up rather than freezing the screen going away.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn hang_up(peer: &str, call_id: &str) -> Result<(), String> {
    let fits = |id: &str| !id.is_empty() && id.len() <= MAX_ID_LEN;
    if !fits(peer) || !fits(call_id) {
        return Err("Not a call".to_string());
    }
    // A start or stop holding the node right now wins: the main thread never waits on it.
    let guard = get_node().try_lock().map_err(|_| "Node busy".to_string())?;
    let state = guard.as_ref().ok_or("Node is not running")?;
    state
        .cmd_tx
        .try_send(NodeCommand::CallSendSignal {
            peer_id: peer.to_string(),
            signal_type: "end".to_string(),
            payload: call_id.to_string(),
        })
        .map_err(|e| format!("Hang-up not queued: {e}"))?;
    hollow_log!("[HOLLOW-CALL] engine gone: hang-up queued");
    Ok(())
}

#[cfg(target_os = "android")]
mod android {
    use jni::objects::{JClass, JString};
    use jni::sys::jboolean;
    use jni::JNIEnv;

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_anonlisten_hollow_EngineGone_nativeHangUp(
        mut env: JNIEnv,
        _class: JClass,
        peer: JString,
        call_id: JString,
    ) -> jboolean {
        let (Ok(peer), Ok(call_id)) = (env.get_string(&peer), env.get_string(&call_id)) else {
            return 0;
        };
        let (peer, call_id): (String, String) = (peer.into(), call_id.into());
        u8::from(super::hang_up(&peer, &call_id).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_without_both_ids_is_refused_before_the_node_is_asked() {
        assert_eq!(hang_up("", "call").unwrap_err(), "Not a call");
        assert_eq!(hang_up("12D3KooWpeer", "").unwrap_err(), "Not a call");
        let long = "x".repeat(MAX_ID_LEN + 1);
        assert_eq!(hang_up(&long, "call").unwrap_err(), "Not a call");
        assert_eq!(hang_up("12D3KooWpeer", &long).unwrap_err(), "Not a call");
    }

    // The engine is gone and so may the node be: nothing to hang up through, never a panic.
    #[test]
    fn with_no_node_running_the_hang_up_reports_it() {
        let _serial = crate::api::network::test_node_lock();
        *get_node().lock().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(hang_up("12D3KooWpeer", "call-1").unwrap_err(), "Node is not running");
    }

    // Exactly the command Dart's `call_send_signal(peer, "end", call_id)` queues, so the end
    // takes the same Olm CallSignal path, saved before it is sent.
    #[test]
    fn the_hang_up_queues_the_call_end_dart_would_send() {
        let _serial = crate::api::network::test_node_lock();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel(4);
        let loop_task = crate::api::network::get_runtime().spawn(std::future::pending::<()>());
        crate::api::network::install_test_node(cmd_tx, loop_task);
        let queued = hang_up("12D3KooWpeer", "call-1");
        let _ = get_node().lock().unwrap_or_else(|e| e.into_inner()).take();
        queued.expect("queued");
        match cmd_rx.try_recv() {
            Ok(NodeCommand::CallSendSignal { peer_id, signal_type, payload }) => {
                assert_eq!(peer_id, "12D3KooWpeer");
                assert_eq!(signal_type, "end");
                assert_eq!(payload, "call-1");
            }
            _ => panic!("not the call's end"),
        }
        assert!(cmd_rx.try_recv().is_err(), "exactly one command");
    }

    // A start or stop holding the node right now: refused at once, the main thread never waits.
    #[test]
    fn a_busy_node_lock_refuses_instead_of_waiting() {
        let _serial = crate::api::network::test_node_lock();
        let held = get_node().lock().unwrap_or_else(|e| e.into_inner());
        let refused = std::thread::scope(|s| s.spawn(|| hang_up("12D3KooWpeer", "call-1")).join().unwrap());
        drop(held);
        assert_eq!(refused.unwrap_err(), "Node busy");
    }
}
