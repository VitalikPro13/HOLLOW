# HOL-SEC-341: Pieces of vault files could still leave for a server the relay refuses

```
ID:          HOL-SEC-341                 Status: Fixed in 0.16.0
Severity:    Low                          (Impact L: the pieces are encrypted and go to
                                          members of the server, but the relay carries data
                                          of a server its operator has refused;
                                          Exploitability M: an ordinary upload does it, when
                                          two members also share another room)
Category:    Access control
Component:   rust/hollow_core/src/node/vault_ops.rs (`handle_vault_upload_prepared`,
             `shard_serve_refused`), rust/hollow_core/src/node/relay_denial.rs
Boundary:    TB-1 (client <-> relay)
Traces to:   R-RS-13, R-AR-20
Attacker:    a member of a refused server; no modified app is needed for an upload
Found:       2026-12-26 (review of the change to the files of deleted posts, by reading the
             code)
Affected:    0.14.0 to 0.15.3, every platform
Fix commit:  691643b3 (0.16.0)
Disclosure:  published with 0.16.0
```

Since 0.14.0 the operator of a relay can refuse a server, for example after a legal notice.
The members' apps then send nothing that belongs to that server through this relay, over any
room.

The app checks this at one place, right before a message is encrypted for the relay, by
asking which server the message is about. In servers of six or more people, large files are
cut into encrypted pieces that are spread over the members. A piece travels as a plain
stream of bytes and names no server. If two members also shared a direct chat or another
server, the app could pick that room for the stream, and the check had nothing to go by.

An upload to a refused server therefore still sent out its pieces. So did a member's app
when somebody asked it for a piece it was holding. That second case needs a modified app on
the other side, since an ordinary one does not ask on behalf of a refused server.

The relay could not read the pieces. The message that says which file they belong to does
name the server, and it was held back as intended.

This was found in the code and reproduced in tests. It was not tried with a released
version.

## Fix

Pieces are now judged where the server is still known. An upload to a refused server fails
with a message before any piece leaves. A piece that a member holds is not handed out for
such a server, and a stream that broke off is judged again before the relay carries the
rest.

The same gate now also turns away a member whom the holder has blocked, as the one for whole
files already did.

## Residuals

- A member on 0.15.3 or older still sends pieces this way until they update.
- A stream that is already running when the refusal arrives runs to its end.

## Test

Harness `sr0_an_upload_to_a_refused_server_sends_no_piece` and
`sr0_a_send_whose_channel_died_is_judged_again`; unit
`sr0_no_held_piece_for_a_blocked_member_or_a_refused_server` and
`sr0_a_shard_is_judged_again_before_it_is_repeated`.
