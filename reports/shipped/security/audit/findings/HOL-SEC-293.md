# HOL-SEC-293: The @ list, the user menu's Mention and the stream overlay sent the private nickname we gave someone

```
ID:          HOL-SEC-293                 Status: Fixed in 0.15.2
Severity:    Low                         (Impact L: a name the app calls private was
                                          shown to other people, and it can be unkind or
                                          say something about the person it names;
                                          Exploitability L: nobody can trigger it from
                                          outside, the user has to pick the person in
                                          the @ list, use Mention or stream the overlay)
Category:    Private data sent in content
Component:   lib/src/ui/chat/channel_chat_pane.dart and
             lib/src/ui/mobile/mobile_chat_route.dart (the @ list),
             lib/src/ui/shell/user_context_menu.dart (Mention),
             lib/src/core/services/overlay_publisher.dart (the stream overlay)
Boundary:    content our device sends to other people
Traces to:   R-CH-28, C-24
Attacker:    none needed; readers are the members who can see the channel, or anyone
             watching the stream
Found:       2026-12-17 (hostile review of the push mention fix)
Affected:    0.3.1 to 0.15.1: the desktop @ list from 0.3.1, the phone @ list from 0.7.0,
             Mention in the user menu from 0.10.1, the stream overlay from 0.12.1
Fix commit:  0990c4d3 (0.15.2)
Disclosure:  published with 0.15.2
```

## Description

Hollow lets you give a person a nickname of your own, and the dialog says "Only you see
it." One set of helper functions chose the name to show for a person: the server nickname,
then your private nickname, then their profile name. The same functions also chose the name
that was sent.

Picking someone in the @ list wrote that name into the message box. If they had a private
nickname and no server nickname, the post carried the private one to every member who can
read the channel, and it stayed in the channel's history. "Mention" in the user menu did
the same. The stream overlay named your friends to the
stream's audience by your private nicknames too.

In the @ list and the user menu the name stood in the message box before it was sent, but
nothing said that it was the private one. The relay saw none of it: posts are end-to-end
encrypted. The mention did not work either, since nobody else knows that name.

## Fix

Text and frames that leave the device take their names from `publicNameForPeer`: the server
nickname, else the profile name, else the short id. The @ list still shows your private
nickname, and picking the person writes the public name.

## Residual

Posts sent before the update keep the private nickname until you edit or delete them. A
nickname you type by hand is sent as typed.

## Test

`test/widget/private_nickname_mention_test.dart` (both message boxes),
`test/user_context_menu_test.dart` ("Mention never writes a nickname only we see") and
`test/overlay_publisher_test.dart` ("a nickname only we see never reaches the stream").
