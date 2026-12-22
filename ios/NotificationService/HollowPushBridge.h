//  HollowPushBridge.h
//  Bridging header exposing the Rust C-ABI (from libhollow_core.a) to the
//  Notification Service Extension's Swift code.
//
//  Set this file as the NSE target's "Objective-C Bridging Header"
//  (SWIFT_OBJC_BRIDGING_HEADER) in Build Settings, and make the NSE target link
//  libhollow_core.a (the same static lib the Runner force-loads — add a "Build
//  Rust library" script phase or reference the already-built .a, plus
//  -force_load in OTHER_LDFLAGS for the NSE target).
//
//  The symbols are implemented in rust/hollow_core/src/push_enrich.rs.

#ifndef HOLLOW_PUSH_BRIDGE_H
#define HOLLOW_PUSH_BRIDGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Connect to OUR relay (fetch-peer mode), pull the buffered ciphertext for
// `sender_peer_id`, decrypt on-device, persist, and return the message text(s).
//
// The APNs push carries NO content — this fetch is how the NSE gets the message
// without leaking content to Apple/Google. Returns a heap-allocated C string
// containing a JSON array [{"text","message_id","timestamp","has_image"}] (may be
// "[]"), or NULL on hard failure. Free the result with hollow_push_string_free.
//
// data_dir:       absolute path to a Hollow data dir the NSE can read/write
//                 (App Group container or a copy); must contain messages.db +
//                 the identity file.
// relay_domain:   e.g. "relay.anonlisten.com" (or "" for the default).
// sender_peer_id: the peer whose DM triggered the push (from the push data).
// license_key:    license key, or "" if none.
// timeout_secs:   overall fetch timeout (NSE has ~30s; pass ~15).
// server_room:    "" for a DM wake. For a CHANNEL wake (type=channel_wake),
//                 the server id from the push data — joins the server room and
//                 decrypts buffered channel messages via MLS instead of Olm.
//                 Channel entries additionally carry server_id/channel_id,
//                 mentions_me (read from the decrypted post) and server_name/
//                 channel_name/sender_name resolved on-device; posts it could not
//                 read beside them end the array as one {"server_id","unread":true}.
char *hollow_push_fetch_and_decrypt(const char *data_dir,
                                    const char *relay_domain,
                                    const char *sender_peer_id,
                                    const char *license_key,
                                    uint32_t timeout_secs,
                                    const char *server_room);

// hollow_push_open_wake status values.
#define HOLLOW_WAKE_OPENED 0
// The wake is known to hold nothing for this install (not sealed to it, altered
// or replayed): the extension may show nothing.
#define HOLLOW_WAKE_REFUSED 1
// This install could not judge the wake (its key file or replay record unreadable,
// as before the phone's first unlock, or ours but outside the time window): the
// generic alert stays.
#define HOLLOW_WAKE_UNREADABLE 2

// The wake a push carries, as a JSON object of strings ("type", "sender",
// "server", "channel", "mention"), or NULL when it must name nobody: once the
// install registered its wake key set, only a fresh block sealed to it counts,
// and the extension acts on each block once. *status (status may be NULL) says
// which of the HOLLOW_WAKE_* values applies.
// fields_json is a JSON object of the push's userInfo string fields; data_dir as
// above. Free the result with hollow_push_string_free.
char *hollow_push_open_wake(const char *data_dir, const char *fields_json, int32_t *status);

// hollow_push_server_hidden values.
#define HOLLOW_SERVER_HIDDEN 1
#define HOLLOW_SERVER_SHOWN 0
#define HOLLOW_SERVER_UNKNOWN (-1)

// Whether this phone hides server_id as age-restricted: HOLLOW_SERVER_HIDDEN,
// HOLLOW_SERVER_SHOWN, or HOLLOW_SERVER_UNKNOWN when what it needs could not be
// read. Only a definite hidden may show nothing; anything but shown names nothing.
int32_t hollow_push_server_hidden(const char *data_dir, const char *server_id);
// 1 when a channel wake for server_id whose posts were not read must name nothing
// (flagged 18+, not yet known not to be, or nothing to judge with), else 0.
int32_t hollow_push_server_age_restricted(const char *data_dir, const char *server_id);

// Free a string returned by hollow_push_fetch_and_decrypt or hollow_push_open_wake.
void hollow_push_string_free(char *ptr);

#ifdef __cplusplus
}
#endif

#endif /* HOLLOW_PUSH_BRIDGE_H */
