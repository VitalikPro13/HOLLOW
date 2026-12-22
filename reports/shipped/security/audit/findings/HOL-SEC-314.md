# HOL-SEC-314: Making an access label cosmetic opened its channels, and the app said it opened none

```
ID:          HOL-SEC-314                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact M: any member can read a staff channel,
                                          older messages included, or post in one;
                                          Exploitability L: staff have to turn the label
                                          cosmetic first, and nothing lets a member cause
                                          or force that)
Category:    Access control (misleading interface)
Component:   lib/src/ui/server_settings/pages/labels_page.dart (the label editor)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-CH-25, R-CH-29
Attacker:    any member of the server
Found:       2026-12-22 (work on opt-in channels, #137)
Affected:    0.9.4 to 0.15.2: the editor saved the change without a question. From 0.12.0
             it also said the label opens no channels
Fix commit:  filled in when the fix is committed
Disclosure:  published with 0.15.3
```

## Description

A label is one of two kinds. Staff hand out an access label. A cosmetic one any member can
pick alone. A channel can ask for a label before it lets someone see it or post in it, and
that check has never asked which kind the label is.

Staff could only put access labels on a channel. But a label already on one could be
edited and turned cosmetic, by anyone with the Manage roles permission. From then on every
member could pick it on their Profile page and walk into the channel. They got its key and
its older messages like anyone staff had let in.

The editor saved this without a question. Since 0.12.0 it also said the opposite of what
would happen, right under the choice: "Anyone here can wear it on their profile. It doesn't
open any channels." Staff who wanted the label to be a badge from now on had no way to know
that they had opened its channels.

No check was bypassed. The change was one staff may make, and the node did what the signed
change says. The flaw is what the app told them.

## Fix

Saving that change now asks first. The question names each channel the label opens, says
older messages are included, and nothing is saved without a yes. If the app cannot read the
server's channels it saves nothing.

The editor compares with the label as it is at the moment of saving. When other staff
deleted the label or changed its kind while the editor was open, it saves nothing and says
so. A rename no longer writes the kind the editor opened with over a newer one.

The Labels page now lists the channels a cosmetic label opens. The Channels page marks a
channel anyone can join by picking a label with "opt-in".

## Residuals

- The fix is in the app's own screens. The node still accepts the change, so staff on an
  older version, or on a modified app, make it with no question asked.
- A channel opened this way before the update stays open. Owners should look for "opt-in"
  on their Channels page and take the label off any channel that was meant to stay closed.
- Two staff can act at the same moment: one puts an access label on a channel while the
  other, told it opens nothing, makes it cosmetic. Both changes apply and nobody is asked.
  The channel then reads "opt-in".

## Test

Harness `optin_an_access_label_made_cosmetic_opens_its_channels_to_any_member` pins what
the change does: a member is refused the label, staff turn it cosmetic, the member picks it
and reads a post from before. Widget `optin_channels_test`: "Access to Cosmetic names its
channels and waits for a yes" (desktop and phone), "the question names every channel,
however many", "a posting gate is named too", "a flip saves nothing while its channels
cannot be read", "a label that became Access under the editor saves nothing yet", "making it
cosmetic after all asks first", "a label deleted under the editor is not written back".
