# HOL-SEC-295: A push notification could show a post from a restricted channel the person may not see

```
ID:          HOL-SEC-295                 Status: Fixed in 0.15.2
Severity:    Medium                      (Impact M: the text of a restricted channel's post,
                                          or its name, on the phone of someone without
                                          access; Exploitability L: after 0.6.0 it takes a
                                          sender who has not heard of the lost access, or a
                                          post sent just before it)
Category:    Missing access check
Component:   rust/hollow_core/src/node/fetch.rs, rust/hollow_core/src/api/network.rs
Boundary:    the push fetch on the person's own phone
Traces to:   R-PU-14
Attacker:    a member of the server who lost, or never had, access to the channel
Found:       2026-12-17 (while fixing the iPhone channel banner, then a hostile review)
Affected:    Android 0.6.0 to 0.15.1; iPhone 0.6.0 only
Fix commit:  5e84f9bd (0.15.2)
Disclosure:  published with 0.15.2
```

## Description

A channel push wakes the phone, which fetches the waiting posts and shows a notification.
The fetch showed whatever its keys could open and never asked whether the person may see the
channel now.

In 0.6.0 restricted channels had no encryption group of their own, and a post in one woke
every member who was offline. The notification could therefore show text from channels the
person was never allowed to see.

From 0.7.0 each restricted channel has its own group, and the sender leaves out members
without access. What was left is the time between losing access and the group removing the
person's device. A post from a sender who had not heard of the change yet, or one sent just
before it and fetched after, was still shown. From 0.9.4 this includes access that came from
a label or a temporary grant.

The iPhone was affected in 0.6.0 only. From 0.7.0 its notification extension opens only the
server's own group, so it never read a restricted channel's post. On Android, a fetch that
could not open a post also named its channel in the fallback notification, whether or not
the person could see that channel.

## Fix

The fetch asks whether the person may see the channel now. A post in a channel the stored
state hides gives a notification that names nothing, and nothing of the post leaves the
fetch. The post is stored as before, so it appears if the person regains access. Android's
fallback names only the server for such a channel.

## Test

`w2push_a_post_in_a_channel_we_may_not_see_alerts_and_names_nothing` and the other `w2push` tests
in `node/fetch.rs` and `api/network.rs`.
