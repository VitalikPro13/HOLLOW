# HOL-SEC-344: One message with an overlong device id could stop the app of everyone who received it

```
ID:          HOL-SEC-344                 Status: Fixed in 0.16.0
Severity:    High                         (Impact M to H: with one post, the app of every
                                          member who is online stops sending and receiving
                                          for minutes or, with a longer id, until it is
                                          restarted, and it can be done again at once;
                                          Exploitability H: any member who may post can do
                                          it, with a modified app and without anything the
                                          others have to do)
Category:    Denial of service
Component:   rust/hollow_core/src/crypto/safety_number.rs (`pubkey_from_peer_id`), called
             from node/post_proof.rs, node/crypto_handler.rs (`verify_destroy_identity`)
             and identity/roster.rs, among others
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-AR-23
Attacker:    P-05, any member who may post in a channel; from 0.12.0 also anyone with whom
             the app has an encrypted session, a friend or a member of a shared server
Found:       2026-12-26 (by reading the code)
Affected:    0.12.0 to 0.15.3, every platform; through channel posts since 0.14.0
Fix commit:  e351830f (0.16.0)
Disclosure:  published with 0.16.0
```

A Hollow device id is a public key written in base58. To check a signature, the app turns
the id back into the key. It did that with whatever id a message named, however long it was.

The cost of base58 decoding grows with the square of the length. A real id has 52 characters
and costs nothing worth measuring. In an optimised build on a Mac mini, 200,000 characters
took about 10 seconds, and twice the length takes four times as long. An id of a million
characters keeps a computer busy for several minutes.

The app handles everything that arrives in one loop, one message after the other. While it
decodes, it receives and sends nothing: no messages, no calls and no sync. The window stays
open.

Since 0.14.0 every channel post names the device that wrote it, with that device's
signature. Edits, reactions and server changes carry the same field. A member could put an
overlong id there. Each app that received the post tried to decode it before it could tell
that the signature was worthless. One post reached every member who was online.

- A live post can be large, since the relay passes on messages of up to 64 MB. With a long
  enough id the app does not come back until it is restarted.
- The relay also keeps recent posts for members who are away, up to 256 KB each and 1 MB per
  channel. An overlong id of that size costs 10 to 20 seconds, on a phone probably more, and
  every member who comes back online gets the post again as long as the relay has it.
- The background fetch behind a push notification reads the same field.

Channel posts were not the first way in. Since 0.12.0 a friend's app can report that their
identity was destroyed, and that message can list device ids. They were decoded before the
signature was checked, so anyone who had an encrypted session with the app could use it
against that one person. A list of a person's devices is decoded the same way, but the app
refuses lists over 256 KB.

Nothing was read, changed or forged. The relay never decodes these ids. We found this in the
code and measured the decoder. We did not try it against a running app of a released
version. Nobody has reported it.

## Fix

The one function that decodes device ids now checks the shape first. Anything that is not 40
to 64 base58 characters is refused and costs nothing. Every caller goes through this
function.

## Residuals

- Whoever stays on 0.15.3 or older stays open to it. A newer app of the sender or of the
  other members does not protect them.

## Test

`crypto::safety_number::tests::an_overlong_peer_id_is_refused_without_decoding_it`, which
took about 90 seconds on the old code, and
`every_minted_id_fits_the_shape_the_decoder_asks_for`.
