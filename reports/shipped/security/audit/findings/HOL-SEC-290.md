# HOL-SEC-290: in a DM call, every screen-share leg after the first ran without SFrame

```
ID:          HOL-SEC-290                 Status: Fixed in 0.15.1
Severity:    Low                         (Impact L: a later share leg of a DM call lost
                                          the SFrame layer and kept only DTLS-SRTP, whose
                                          fingerprints ride Olm, so the relay and TURN
                                          still saw ciphertext; Exploitability L: reading
                                          such a leg still needs DTLS-SRTP broken; no
                                          attacker caused it, it happened on every
                                          re-watch, restarted share or media rebuild)
Category:    Missing encryption layer (defence in depth)
Component:   lib/src/core/providers/call_provider.dart (_shareCryptor,
             _shareCryptorsEnded, _shareLegName, _sealShareLeg, _openShareLeg,
             _closeShareLeg, _shareLegsFollowRebuild, _handleScreenAnswer,
             _notePeerVoiceSdp, _rebuildStaleShareLegs, _onShareCryptorState),
             lib/src/core/services/share_sframe.dart (markShareSeals, shareSdpSeals,
             markShareAnswer, shareSdpAnsweredLeg), frame_cryptor_service.dart
             (cryptorTargets), voice_channel_provider.dart (room share legs through
             cryptorTargets), rust/hollow_core/src/node/ice_privacy.rs (the scrub keeps
             the offer's session name)
Boundary:    TB-2 (peer and peer, WebRTC media)
Traces to:   R-ME-01, C-21
Attacker:    none needed (a defect); the layer it dropped guards against P-01, P-02 and
             P-10 should DTLS-SRTP fail
Found:       2026-12-11 (hostile review in session A; its proof is
             test/dm_share_sframe_rewatch_test.dart)
Affected:    every release through 0.15.0 (SFrame on DM call shares predates the first
             tagged release, 0.5.0)
Fix commit:  4e89f078, 1dc2bc97, 75eb49d1 (0.15.1)
Disclosure:  published with 0.15.1
```

## Description

A DM call carries each screen share on its own peer connection, a leg. Its SFrame
cryptors were named per peer (`screen:<peer>`) in the call's voice cryptor service, and
`enableForSender` and `enableForReceiver` do nothing when a cryptor of that name and kind
exists. Nothing ever dropped the share cryptors when a leg closed. So only the first leg
of each kind in a call was sealed: a re-watch, a share stopped and started, or a re-offer
at a new size made a new sender and receiver, the enable call kept the old cryptor on the
closed leg, and the new leg ran on DTLS-SRTP alone.

A media rebuild of the call disposed the voice cryptors and every share cryptor with them,
so after a rebuild even a live share leg ran unsealed. Both ends behaved the same way,
the sharer sealing nothing and the viewer opening nothing, so no picture froze and nobody
noticed.

DTLS-SRTP still ran end to end on every leg, with fingerprints carried in the Olm-sealed
call signals, so the relay and TURN saw only ciphertext. What was lost is the second,
independent layer the whitepaper promises for every media path (WHITEPAPER 6.3, C-21).

## Fix

- Share legs have their own cryptor service, keyed with the call key and tied to the call:
  none is made once the call's end began, another call never reuses it, and it is
  disposed when the call ends. A media rebuild no longer touches it.
- Every leg gets its own cryptor name (`screen:<peer>/<n>`), dropped when that leg
  closes, so each new leg is sealed at both ends.
- Only senders and receivers that carry a track get a cryptor, one per native id. Windows
  lists a trackless sender beside the screen's, and native crashes making a cryptor on
  one, since it reads the track's kind. A voice room's share legs use the same filter.
- A share offer's session name says what its leg seals (`s=hollow-share-sframe1
  seals=screen_video`), and the viewer opens exactly that. Its answer names the offer it
  answers (`leg=<o= session id>`), and the sharer drops an answer naming another leg, so a
  late answer never lands on a newer leg. The node's scrub keeps that session name.
- A 0.15.0 peer seals and opens only its first leg of each kind per voice session. Toward
  it, each leg is sealed or opened only while its holdings, learned from its own answers
  and offers, say it will be, so a leg is sealed at both ends or at neither and never
  freezes. Holdings from an offer or answer already on its way when our media rebuild
  began are not counted, since the cryptor they imply died with that rebuild. A media
  rebuild beside such a peer drops the live share cryptors, as its own died, and offers
  and watches the shares again once the call reconnects, sealed afresh. While a peer's
  first answer has not arrived, its leg stays sealed.
- A leg that must be sealed or opened and cannot be is never offered or answered. A
  watched decryptor that keeps failing for 4 s watches the share again, at most three
  times a share.

## Residual

Before any share description of the peer has arrived, every leg is sealed. If a second
leg is built before the first leg's answer arrives and the peer is a 0.15.0 build that
opened the first leg, that share freezes until it is watched again. It is never sent in
the clear.

## Test

`test/dm_share_sframe_rewatch_test.dart` ("a DM share leg offered again after an unwatch
is SFrame-sealed", RED before the fix), `test/dm_share_sframe_test.dart` (groups "between
two marking builds", "beside a 0.15.0 peer" and "fails closed and heals"),
`test/share_sframe_test.dart`, `test/vc_share_stop_keeps_watch_test.dart` (group "a share
leg listing a trackless sender or receiver first"), unit
`scrub_keeps_a_share_offers_session_name`, and the Windows fleet scenario
`dmsf_share_rewatch`, which reads each leg's cryptor name and what it sealed or opened.
