# HOL-SEC-322: The first viewer of a screen share could leave later viewers with a black picture

```
ID:          HOL-SEC-322                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact L: some viewers of one share see black,
                                          nothing is exposed; Exploitability L: the first
                                          viewer, connected directly to the person sharing,
                                          with a modified app)
Category:    Denial of service (unverified claim of a peer)
Component:   lib/src/core/providers/voice_channel_provider.dart,
             rust/hollow_core/src/node/forwarder_client.rs, embedded forwarder
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-06, C-22
Attacker:    a viewer of the share the person sharing connects to directly (since 0.14.4
             a friend, or anyone when direct connections with non-friends are on)
Found:       2026-12-23 (work on a black picture for the third viewer)
Affected:    v0.10.0-beta to v0.15.2-beta
Fix commit:  e76b5a80 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

Some viewers of a share in a voice room get it through the relay's forwarder. To save the
person sharing one upload, the app asked its first viewer to pass the share on to that
forwarder, and stopped sending there itself as soon as that viewer said it was ready.

Nothing checked that a picture really came. A modified app could say it was ready and send
nothing, and everyone behind the forwarder looked at black for the whole share. Neither the
person sharing nor the viewers could tell why.

The same happened with no attacker: when the first viewer could not reach the forwarder, the
third viewer waited about half a minute for a picture.

The first viewer could not change the picture or show another one, because a share is
encrypted from the person sharing to its viewers.

## Fix

The person sharing supplies every forwarder that has viewers, and keeps doing so. No app offers
to pass a share on to a forwarder, asks another one to, or does it when asked.

## Residuals

A share from someone on 0.15.2 or older still works the old way, for viewers on any version.

## Test

`vc_share_supply_test` ("supplies every forwarder itself, whatever its viewers offer", "keeps
supplying whatever an older viewer says of a feed", "a 0.15.2 sharer that asks it to feed
hears "down" once") and harness `thirdv_an_older_viewers_feed_report_reaches_no_app`.
