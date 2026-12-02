# HOL-SEC-276: a voice channel camera turned off and on again sends without SFrame

```
ID:          HOL-SEC-276                 Status: Fixed on security/hol-sec-276-camera-sframe
Severity:    Low                         (Impact L: DTLS-SRTP still runs end to end on every
                                          leg, so the relay and TURN see ciphertext; the
                                          SFrame layer was gone from the second camera-on of
                                          a voice channel session onward, so a device the
                                          epoch rotated out but whose leg was still up kept
                                          seeing the camera until it was unseated;
                                          Exploitability L: needs a seated member whose leg
                                          outlives its removal)
Category:    Missing encryption layer (defence in depth)
Component:   lib/src/core/services/voice_channel_service.dart (_enableSframeSenderVideo,
             _enableSframeReceiverVideo, _handleRemoteVideoTrack, _swapVideoSendersToTrack,
             _forPeer, the remote description arms, _handleRenegAnswer),
             frame_cryptor_service.dart (rebindSender, rebindReceiver, encrypts,
             decrypts), voice_service.dart (_bindSframeVideoSender),
             voice_channel_provider.dart (onCameraUnsealed), camera_sframe.dart (new)
Boundary:    TB-3 (peer <-> peer media)
Traces to:   R-ME-01, R-ME-13
Attacker:    P-06 a member removed from the server group whose mesh leg is still up
Found:       2026-11-29 (the #176 memory leak track, round 3)
Affected:    every client since voice channel cameras carried SFrame
Fix commit:  TODO (lead)
Disclosure:  embargoed until release
```

## Description

SFrame cryptors are bound to one RTP sender or receiver, keyed per peer and
media kind, and `enableForSender`/`enableForReceiver` do nothing when a cryptor
for that key exists. A voice channel camera that is turned off and on again
is a new sender (the old one has sent, so `addTrack` never reuses it), but
camera off dropped nothing and the camera enable path used the idempotent
enable: the cryptor stayed on the removed sender and the new camera went out
with DTLS-SRTP only. The receiving side had the same shape: its decryptor stayed
on the first video receiver of the leg, so it showed the unencrypted camera
and nobody noticed. A camera sent again after the peer stopped its section
(the lost-section heal) went out the same way.

A camera device switch did drop and re-create the sender cryptor, so the new
camera WAS encrypted, but every receiver kept its decryptor on the old section:
in a voice channel, switching cameras turned the camera dark for every peer.

The first fix judged "already bound" by comparing sender ids, and the hostile
review showed why that is not enough: libwebrtc names a new sender after its
track unless a listed sender already holds that id. Linux keeps its camera
track open across camera off and on, and the stopped section leaves the list
once both descriptions reject it, so the re-added camera's new sender carried
the removed sender's id, the compare called it bound, and the only cryptor
stayed on the removed sender: from the second re-enable on, a Linux member's
camera went out with DTLS-SRTP only.

1:1 calls were not affected: since 0.14 both ends move their camera cryptors
on every camera add, device switch and new inbound track. Cameras never ride
a forwarder (gossip forwarding carries voice only and ships off; the media
forwarder carries screen shares), and screen shares build their own connection
per share and drop their cryptors at every teardown.

## Fix

Both halves move, toward every peer, and never fall back to plaintext. Every
voice channel video sender we add (camera on, re-enable, device switch, the
lost-section heal, a camera renegotiation that waited, a key change) moves the
camera cryptor onto it with `rebindSender`; every video receiver that carries
the peer's camera (the track event's own receiver, else the newest section
the last negotiation settled as receiving, also at a key change and heal step
1) moves the decryptor onto it with `rebindReceiver`, before any renderer is
attached. Both now report whether the cryptor had to leave another sender or
receiver.

A 0.14.x member binds its camera decryptor once per leg and never moves it, and
its heal ladder never notices (a decryptor on a dead receiver reports no
failure). So every description we send names `s=hollow-cam-sframe1` as its
session name (`camera_sframe.dart`; libwebrtc ignores the value, and our own
local description keeps the native one). When a camera cryptor of ours moves on
a leg whose peer did not name it, the leg is rebuilt once it is settled, on the
camera's own timer (at once, then 10 s doubling to 60 s; a peer's offer never
cancels it, only a fresh leg ends it, and it asks again while the peer has not
rebuilt): a closed leg drops every cryptor, and a fresh one carries the camera
on its only video section, which the 0.14.x member binds. Until then the camera is dark,
never in clear, both ways, and that peer's camera decryption failures do not
feed the MLS heal ladder (they would escalate to group surgery for nothing). A
peer that strips the mark only buys itself a rebuild.

A cryptor is judged on the sender or receiver OBJECT it was made on, never the
id (`encrypts`, `decrypts`), and every path that just called `addTrack` asks for
a fresh cryptor (`rebindSender(fresh: true)`, voice channel and 1:1 alike, and
the gossip forward path). When a key exists but the native cryptor cannot be
made, the camera is taken off that leg before any renegotiation carries it, and
the camera turns off: the toggle returns no stream, and a mid-session failure
(device switch, heal, a waiting renegotiation, a fresh leg) tells the provider
to turn it off (`onCameraUnsealed`). A `reneg_answer` is applied only on a
connection that sent a re-offer, so an answer meant for a leg since rebuilt
never stands in for the fresh connection's initial answer.

## Test

`test/vc_camera_sframe_test.dart`, all RED on the old code except the 1:1 group
and the mark helpers: "a re-enabled voice channel camera is encrypted" (adopted
proof), "both ends toggling keep both cameras sealed", "a camera device switch
keeps SFrame on the new sender" (RED on the receiver), "a camera the peer's stop
left goes back on under SFrame", "every description we send names the camera
mark", "toward a peer that keeps its decryptor (0.14.x) the camera stays sealed
and the leg is rebuilt", "from a peer that keeps its encryptor (0.14.x) a camera
on a new receiver is opened there and the leg is rebuilt", "a dark camera waiting
for its rebuild does not run the group key heal", "a device switch toward a
0.14.x peer rebuilds the leg", "heal and key change keep the decryptor on the
receiving section", and the source guard "no voice channel camera path binds a
cryptor that cannot move". The 1:1 group ("a camera turned off and on again
stays sealed", "a camera device switch stays sealed") pins the path that was
right. `test/helpers/fake_jsep.dart` now models receivers and the track event
(`FakeJsepPc.modelReceivers`).

Review round (RED on the first fix, GREEN now): "a camera added again on the
same track (Linux keeps it open) is sealed on its new sender" (adopted review
proof), "a camera added while the leg negotiates is sealed once it settles", "a
camera whose cryptor cannot be made stays off", "a switched camera whose cryptor
cannot be made goes off", "a renegotiation answer for a rebuilt leg never reaches
the fresh one", "a held camera rebuild survives the peer offering meanwhile"
(adopted review proof). Added to pin paths no test held: "a key that lands after
the camera seals both halves", "a camera rebuild the peer never took is asked for
again", "both cameras on, a/b without the mark: one toggle, one rebuild" (adopted
review probe), "a camera the service cannot seal turns the toggle off" (source
guard), and in `test/sframe_camera_gossip_test.dart` "a sender added again under
the same id gets a cryptor of its own", "a cryptor that cannot be made leaves
nothing claiming its sender", "a decryptor is judged on the receiver it was made
on". The shared fake now names a sender after its track unless a listed sender
holds that id (libwebrtc's rule), and `FakeFrameCryptorFactory.seals`/`opens`
check the object each cryptor sits on, which every sealed-camera check uses.
