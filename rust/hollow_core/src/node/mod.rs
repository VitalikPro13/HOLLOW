pub(crate) mod age_gate;
pub(crate) mod assets;
pub(crate) mod background_asks;
pub(crate) mod at_rest;
pub(crate) mod at_rest_server;
pub(crate) mod authority_view;
pub(crate) mod blob;
pub(crate) mod blob_fill;
pub(crate) mod blob_pace;
pub(crate) mod blob_place;
#[cfg(all(test, unix))]
pub(crate) mod blobd_fixture;
pub(crate) mod large_resume;
pub(crate) mod large_send;
pub(crate) mod blob_stream;
pub(crate) mod disk_space;
pub(crate) mod blob_ref;
pub(crate) mod blob_send;
pub(crate) mod blocklist;
pub(crate) mod call_book;
pub(crate) mod conference;
pub(crate) mod crdt_resync;
pub(crate) mod op_sync;
pub(crate) mod post_proof;
pub(crate) mod signed_ext;
pub(crate) mod signed_field;
pub(crate) mod crdt_store;
pub(crate) mod crypto_handler;
pub(crate) mod destroy;
pub(crate) mod dm_room;
pub(crate) mod door_room;
/// Embedded peer-forwarder bridge: the swarm to `forwarder::engine` seam for
/// viewer-peer forwarders. Desktop-only, the same gate as the forwarder module.
#[cfg(all(feature = "forwarder", not(any(target_os = "android", target_os = "ios"))))]
pub(crate) mod embedded_forwarder;
pub(crate) mod emotes;
pub(crate) mod fetch;
pub(crate) mod fetch_keep;
pub(crate) mod frame_auth;
pub(crate) mod frame_budget;
pub(crate) mod frame_hold;
pub(crate) mod channel_asks;
pub(crate) mod history_fill;
pub(crate) mod history_peek;
pub(crate) mod legacy_014;
pub(crate) mod file_asks;
pub(crate) mod file_commit;
pub(crate) mod mid_commit;
pub(crate) mod file_handler;
pub(crate) mod file_serves;
pub(crate) mod on_screen;
pub(crate) mod file_transfer;
pub(crate) mod floor;
pub(crate) mod forwarder_client;
pub(crate) mod gossip;
pub(crate) mod gossip_relay;
pub(crate) mod happy_eyeballs;
pub(crate) mod hbp_auth;
pub(crate) mod hbp_client;
pub(crate) mod ice_privacy;
pub(crate) mod image_check;
pub(crate) mod image_convert;
pub(crate) mod image_gate;
pub(crate) mod upload_gate;
pub(crate) mod join_hold;
pub(crate) mod join_lane;
pub(crate) mod join_stash;
pub(crate) mod join_withdrawals;
pub(crate) mod join_verdict;
pub(crate) mod join_lock;
pub(crate) mod keyx_reach;
pub(crate) mod leave_book;
pub(crate) mod lock_keeper;
pub(crate) mod link_handler;
pub(crate) mod link_pake;
pub(crate) mod link_preview;
pub(crate) mod live_dm;
pub(crate) mod media_budget;
pub(crate) mod media_strip;
pub(crate) mod strip_stream;
pub(crate) mod member_cap;
pub(crate) mod mentions;
pub(crate) mod message_ops;
pub(crate) mod node_addr;
pub(crate) mod node_connect;
pub(crate) mod node_offer;
pub(crate) mod node_offer_wire;
pub(crate) mod storage_nodes;
pub(crate) mod nick_claim;
pub(crate) mod olm_lane;
pub(crate) mod overlay_server;
pub(crate) mod mls_authority;
pub(crate) mod mls_batch_pace;
pub(crate) mod mls_turns;
pub(crate) mod name_asks;
pub(crate) mod name_color;
pub(crate) mod overlay;
pub(crate) mod overlay_look;
pub(crate) mod presence_audit;
pub(crate) mod profile_background;
pub(crate) mod profile_card;
pub(crate) mod push_repair;
pub(crate) mod recovery_pool;
#[cfg(debug_assertions)]
pub(crate) mod fleet_relay_guard;
pub(crate) mod relay_clock;
pub(crate) mod relay_denial;
pub(crate) mod home_relay;
pub(crate) mod unsent_ops;
pub(crate) mod relay_pace;
pub(crate) mod relay_session;
pub(crate) mod report_acks;
pub(crate) mod resolver;
pub(crate) mod restore_flow;
pub(crate) mod retire_round;
pub(crate) mod retire_window;
pub(crate) mod ring_auth;
pub(crate) mod room_bounds;
pub(crate) mod roster_book;
pub(crate) mod roster_check;
pub(crate) mod roster_reach;
pub(crate) mod roster_round;
pub(crate) mod sdp_gate;
pub(crate) mod sealed_box;
pub(crate) mod server_rosters;
pub(crate) mod phrase_restore;
pub(crate) mod settle_owed;
pub(crate) mod settled_out;
pub(crate) mod standing;
pub(crate) mod security_alerts;
pub(crate) mod file_name;
pub(crate) mod shared_servers;
pub(crate) mod slow_mode;
pub(crate) mod social;
pub(crate) mod support_creds;
pub(crate) mod support_rsa;
pub(crate) mod sync_ext;
pub(crate) mod sync_handler;
pub(crate) mod sync_rosters;
pub(crate) mod twitch;
pub(crate) mod types;
pub(crate) mod union_list;
pub(crate) mod vault_ops;
pub(crate) mod voice_handler;
pub(crate) mod voice_move;
pub(crate) mod voice_seats;
pub(crate) mod witness;
pub(crate) mod ws_stream_transfer;
mod swarm;
pub(crate) mod ws_client;
pub(crate) mod webp_anim;

#[cfg(test)]
mod kill_vectors;
#[cfg(test)]
mod resume_e2e;
#[cfg(test)]
mod review2_a16_tests;
#[cfg(test)]
mod presence_e2e;
#[cfg(test)]
mod store_open_floor;
#[cfg(test)]
mod test_harness;
#[cfg(test)]
mod rev_t2_tests;
#[cfg(test)]
mod e15_t9t4_tests;
#[cfg(test)]
mod e15_t4_tests;
#[cfg(test)]
mod e15_a2_tests;
#[cfg(test)]
mod e15_release_steps_tests;
#[cfg(test)]
mod rev_t9t4_tests;
pub(crate) mod dm_change_asks;
pub(crate) mod dm_fill_progress;
pub(crate) mod dm_history;
pub(crate) mod dm_sync;
pub(crate) mod drop_repair;
pub(crate) mod early_changes;
#[cfg(test)]
mod e15_sec247_tests;
#[cfg(test)]
mod dmh_tests;
#[cfg(test)]
mod rev_dmh_tests;
#[cfg(test)]
mod e15_sec300_tests;
#[cfg(test)]
mod e15_t5_tests;
#[cfg(test)]
mod merged_rev_tests;
#[cfg(test)]
mod e15_mfix_tests;
#[cfg(test)]
mod rr_mfix_tests;
#[cfg(test)]
mod e15_t5b_tests;

pub(crate) use crdt_store::CrdtStore;
pub(crate) use types::{new_channel_id, CallPresence, DestroyDelegation, DestroyIdentity, LinkPreviewRef, NetworkEvent, NodeCommand, PersonalEmoteEntry, RichCard, SendFilePayload, SignedDeviceList, VaultCardPress, VaultUploadFilePayload, VideoThumbRef};
pub(crate) use crypto_handler::verify_message_signature;
pub(crate) use swarm::spawn_node;
