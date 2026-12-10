# HOL-SEC-273: a relay's TURN URI list could write past the desktop ICE server array

```
ID:          HOL-SEC-273                 Status: Fixed in 0.14.4
Severity:    Low                         (Impact M: heap memory past libwebrtc's fixed
                                          ICE server array is overwritten in the client
                                          process on Windows and Linux, a crash at least;
                                          Exploitability L: needs a hostile or compromised
                                          relay, and the URIs must name the relay's own host)
Category:    Memory safety
Component:   packages/flutter_webrtc/common/cpp/src/flutter_webrtc_base.cc
             (FlutterWebRTCBase::CreateIceServers),
             rust/hollow_core/src/node/ws_client.rs (turn_uris_on_relay)
Boundary:    TB-1 (client <-> relay)
Traces to:   R-ME-10, R-ME-08
Attacker:    P-01 hostile or compromised relay (official operator, any self-hosted operator)
Found:       2026-11-28 (track t7-dmlane2, while finding why DM calls between friends were relayed)
Affected:    every Windows and Linux client through 0.14.3
Fix commit:  5222fce7c
Disclosure:  published with 0.14.4
```

## Description

The relay hands each client its TURN credentials with a list of TURN URIs. The node keeps
only the URIs that name the relay's own host (`turn_uris_on_relay`), and it never counted
them. The client puts one ICE server entry per URI after its STUN entry, and on the desktop
the forked flutter_webrtc copies that list into libwebrtc's `RTCConfiguration`, whose
`ice_servers` array holds `kMaxIceServerSize` (8) entries. `CreateIceServers` wrote one
entry per server it was given, so from the eighth TURN URI on it wrote URIs and credentials
past the array, over the rest of the configuration and past the object. The phones'
flutter_webrtc builds a growable list and was not affected.

## Fix

Two layers. `CreateIceServers` copies at most `kMaxIceServerSize` entries and drops the
rest. The node caps the relay's TURN URIs at `MAX_TURN_URIS` (7, the array less the STUN
entry) and logs only how many it dropped, so every platform and every leg, trusted or
relay-only, is built from the same list. The client takes its TURN URIs only from the node,
so Dart adds no third cap.

## Test

`packages/flutter_webrtc/linux/test/run_native_tests.sh ice-servers` builds the shipped
`CreateIceServers` body with AddressSanitizer and parses 1 to 64 servers into a
heap-allocated configuration; on the old body ASan stops it with a heap-buffer-overflow. It
also checks that `MAX_TURN_URIS` plus the STUN entry equals `kMaxIceServerSize`.
`node::ws_client::tests::a_relay_offering_more_turn_uris_than_a_call_config_holds_is_cut_to_the_cap`
covers the node's cap, and `test/nonfriend_relay_only_test.dart` "wiring" > "desktop native:
ICE servers never run past the native array" guards the native cap's place in the source.
