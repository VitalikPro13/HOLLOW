# HOL-SEC-237: any server co-member learned a member's IP address with no click

```
ID:          HOL-SEC-237                 Status: Fixed in 0.14.4
Severity:    Medium (Impact M: the public and LAN address of a member, a location
                                hint and a target for flooding;
             Exploitability H: joining a server through an open invite is free,
                                and the data channel answered without a click)
Category:    Privacy (network address exposure)
Component:   lib/src/core/providers/ice_config_provider.dart,
             lib/src/core/services/{webrtc,voice,voice_channel,screen_share}_service.dart,
             lib/src/core/providers/voice_channel_provider.dart (peer forwarders),
             rust/hollow_core/src/node/ice_privacy.rs, node/voice_handler.rs,
             api/network.rs (peer_leg_relay_only), node/swarm.rs (fwd arm),
             node/forwarder_client.rs, node/embedded_forwarder.rs
Boundary:    TB-2 (co-members of a server), meeting participants
Traces to:   R-ME-08; claim C-21; WHITEPAPER 6 (address visibility)
Found:       2026-11-26 (claims review of an outside report, claim 10)
Affected:    every release up to 0.14.3
Fix commit:  f5eb9f9e3, 5222fce7c
Disclosure:  published with 0.14.4
```

## Description

With "Always relay calls" off, which is the default, every WebRTC connection offered
direct candidates. The general data channel admits our own devices, friends and anyone
who shares a server with us, and the app answered such an offer on its own, so a person
who joined any of our servers through an open invite received our host and
server-reflexive candidates without any action from us. Voice channels, meetings and
screen-share watches exposed the address to everyone in the session the same way. Every
connection also asked Google's and Cloudflare's public STUN servers, which saw the
address of every device that opened one. The whitepaper described the exposure as
limited to participants in a session the user joined, and the Privacy Policy did not
mention it.

## Fix

The policy follows Signal's model. A connection with a friend or one of our own devices
stays direct unless "Always relay calls" is on. A connection with anyone else is
relay-only on our side, built with `iceTransportPolicy: relay`, unless the new setting
"Direct connections with non-friends" (Settings > Security, off by default) is on. The
decision is made per connection from the peer's master identity: a friend's other device
is a friend, a device we cannot place is a stranger, and someone we blocked is always
relayed. It holds on the answering side too, so a stranger's offer cannot pull our
candidates, and in a mixed voice channel or meeting each leg decides for itself.

The verdict is ONE function in the node (`node/ice_privacy.rs::relay_only_in`, over
both settings, the friend list, the block list and the device roster; a bare master id
and a revoked device are never trusted), and the client asks it through a synchronous
FFI (`peer_leg_relay_only`) whenever it builds a peer connection. That build is the gate:
a connection built with policy `all` sends connectivity checks from its host and
server-reflexive sockets, so the far side learns our address as a peer-reflexive
candidate whatever the signals carry. An earlier draft decided in Dart and again in Rust,
and the two could disagree (a block loaded after the node started, a sibling's block,
a bare master id); review finding, fixed by the single verdict.

A relay-only leg also strips anything libwebrtc gathered beyond relay candidates: no
non-relay `a=candidate` line, no trickled host or server-reflexive candidate, `c=` and
`a=rtcp:` addresses zeroed, and a relay candidate's `raddr`/`rport` zeroed. The node
scrubs every outgoing data-channel, call and voice-channel signal the same way before it
is sealed, with the same verdict, and fails closed.

Member-operated media forwarders carry no ICE servers, so each forwarder leg hands its
far end an address. Every such leg is judged by both of its ends: a viewer's watch names
the room members its verdict relays (`relay_with`) and offers to carry only for a sharer
it may connect to directly; the sharer routes nobody through a forwarder either end
refuses and feeds only a forwarder it may connect to directly; the viewer refuses an
assignment to a forwarder it relays; the forwarder's node refuses a register or an
attach from a peer it relays. Friends therefore forward for each other with no setting,
and strangers never serve or ride a member's engine. Under "Always relay calls" a viewer
stays on operator infrastructure (`relay_private`) and never forwards. This also closes
a gap under "Always relay calls": a sharer with it on could still promote a watcher's
machine and send it the share over a direct leg.

Legs to the relay operator's own forwarder name no private, CGNAT, unique-local,
link-local, loopback or mDNS address (client offers and answers, and a peer forwarder's
feed); public addresses stay so the leg forms. The operator's forwarder still sees the
address a device connects from and any public IPv6 address of it.

The public STUN servers are gone; the relay's own coturn is the only STUN server.

## Not covered

Hollow Share and its STUN-only direct lane for files over 34 MB were removed in the same
release (HOL-SEC-270), so no file lane goes around the rule any more. On a relay without TURN, connections
with non-friends now fail unless both people allow direct connections with non-friends.
On a relay without a media forwarder, each relayed viewer of a share gets its own copy
over TURN from the sharer. A connection already open keeps its route until a restart.

## Tests

- `test/nonfriend_relay_only_test.dart`: the decision table, the scrubbers, `forPeer`
  for friends, own devices, strangers, unplaced devices and blocked friends, a data
  channel dialled to and answered for a stranger, a stranger's and a friend's leg in one
  voice channel, a DM call leg, and the wiring guards (no third-party STUN, every lane on
  the per-peer config, the forwarder gates)
- `test/vc_forwarder_share_audio_test.dart`: "fan-out under the per-peer policy" (seven
  cases), "a stranger is never promoted to carry our share", "a viewer names the members
  it keeps relayed", "offers to carry only for a sharer it may connect directly",
  "a viewer refuses a stranger's machine as its forwarder"
- `node::ice_privacy::tests::*` (decision, bare master, revoked and blocked, candidate
  type, SDP and payload scrubbing, store lookup failing closed, public addresses, the
  forwarder SDP strip, the forwarder's serve refusal), `api::network::tests_t7ip_leg_verdict`
- `forwarder::leg::tests::a_forwarder_leg_forms_without_any_lan_candidate_of_the_client`
  (str0m, needs `--features forwarder`), harness
  `t7ip_an_ingest_offer_to_the_relays_forwarder_names_no_lan_address`,
  `t7ip_our_forwarder_judges_every_leg_before_serving`
- harness `t7ip_a_data_channel_to_a_non_friend_carries_no_direct_address`,
  `t7ip_always_relay_keeps_a_friends_call_signals_off_direct_addresses`,
  `t7ip_each_voice_leg_picks_its_own_policy`
