# HOL-SEC-317: In split view, editing one server's channel list sent it another server's category names

```
ID:          HOL-SEC-317                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact L: members of one server could read another
                                          server's category names and channel ids, and lost
                                          their own categories and channel order;
                                          Exploitability L: it takes a person who manages
                                          channels in the first server, is in the second and
                                          edits in split view, and nobody can cause that)
Category:    Information exposure to the wrong recipients
Component:   lib/src/core/providers/channel_provider.dart (the layout write),
             lib/src/ui/shell/hollow_shell.dart (the right pane's channel list)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-CH-31
Attacker:    none needed: any member of the server that was edited can read what arrived
Found:       2026-12-22 (UI review of the work on NSFW channels, #137)
Affected:    desktop, 0.3.1 to 0.15.2. Category names from 0.10.1; before that only channel
             ids, through the settings of the server on the right
Fix commit:  filled in when the fix is committed
Disclosure:  published with 0.15.3
```

## Description

Split view shows two servers side by side. The app kept one loaded channel list and one
loaded layout, and both belonged to the server on the left. A layout is the list of
categories, dividers and channels in the order the sidebar shows them.

The menus in the right pane edited that shared layout. When someone created, renamed or
deleted a category on the right, or used "Create channel here", the app took the left
server's layout, applied the edit and signed the result as the right server's new layout.
Every member of the right server received it.

What arrived there was the left server's category names, its dividers, and the ids and
order of all its channels, including channels the editor may not see. A channel id starts
with the first eight characters of its server's id. With a direct message on the left it
was the categories and dividers of the server opened before it, without the ids. Channel
names, messages, member lists and keys never crossed. The relay learned nothing, because
it only carries these changes sealed.

The right server also lost its own categories and channel order. No channel or message was
lost.

From 0.3.1 to 0.11.1 there was a smaller version. Saving the channel layout in the settings
of the server on the right kept that server's category names, but replaced its channels with
the ids of the left server's.

## Fix

The right pane now has its own channel list and layout, read from this device for the
server it shows and read again whenever that server changes.

The write itself checks too. The app remembers which server the loaded list and the loaded
layout belong to. If either belongs to another server, or was never read, nothing is
written and the person is told that the channels haven't loaded yet. A channel that arrives
for another server no longer enters the loaded list, even in the moment after a join when
that server is selected and its own list is still being read.

## Residuals

- The old layout can't be brought back in the app. Someone who manages channels has to make
  the categories again and drag the channels into place in Server settings, Channels.
- The names and ids that crossed stay in the databases of the right server's members until
  the owner's device has written two more checkpoints. The names also show in the sidebar,
  as empty categories, until someone deletes them there. The app doesn't show the ids.
- Someone on an older version can still write the wrong layout, and members on 0.15.3 will
  apply it, because it is a valid change by a person who may make it.

## Test

`split_view_server_test`: "with another server on the left, renaming a category on the
right keeps that server's own layout" (and the same with a direct message on the left),
"creating and deleting a category on the right keeps the rest", "'Create channel here' on
the right places it in that category", "with an unread layout a category edit writes
nothing and says so" (and the same with an unread channel list), "a channel you cannot see
does not shift which category is edited", "a channel of the server just selected stays out
of the list still loaded, and out of what an edit writes".
`channel_layout_mutation_test`: a write with either half missing or another server's is
refused, "a layout that could not be read is not an empty one".
