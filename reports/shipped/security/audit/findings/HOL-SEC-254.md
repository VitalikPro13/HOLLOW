# HOL-SEC-254: the loopback media server served any file under the data root

```
ID:          HOL-SEC-254                 Status: Fixed on epic/0.15-history (embargoed),
                                          retest at release (track e15-sec254, 2026-11-22)
Severity:    Low                         (Impact M: whoever holds one media URL reads every
                                          plaintext file at the data root, among them
                                          profiles.json and the debug and crash logs;
                                          Exploitability L: needs a local program that sees
                                          a URL handed to a media player, which already runs
                                          as the user)
Category:    Over-broad confinement
Component:   rust/hollow_core/src/node/at_rest_server.rs (resolve, media_url)
Boundary:    local programs on the user's machine
Found:       2026-11-22 (session B lead, pre-existing)
Affected:    every release since 0.12.0 (issue 78, the at-rest media server)
Fix commit:  5229c3ec (e15/sec254)
```

## Description

Video and voice players take a `http://127.0.0.1:<port>/<token>/<path>` URL. The server
accepted any path that resolved under the data root, and the at-rest reader passes a
plaintext file straight through, so the per-process token, which every such URL carries,
opened every file at the root that is not stored encrypted, not only the attachment it was
handed for.

## Fix

`resolve` serves a path only when its first component is one of the content folders
(`files`, `audio_cache`, `vault_cache`, `shares`, exact names) and its canonical path,
links and junctions followed, still lies inside that same folder. The token check, the
plain-name rule for every component and the canonical confinement stay. `media_url`
refuses the same paths, so a caller gets an error to fall back on instead of a URL that
cannot open. The honest URL producers (the voice and video players via
`AtRest.mediaUrlFor`) hand paths from those folders.

Dot-named files inside a content folder are served. An earlier draft of the fix refused
them, but the temps there hold the folder's own content in flight, which the token
already reaches, so the rule protected nothing. It also stopped dot-named shares from
playing and needed a rename of a send's copy that broke how a large send finds its share.

Tests: `at_rest_server_serves_only_content_folders` and
`media_url_names_only_content_folders` (each layer alone through unix links and, on
Windows, directory junctions), `rev254_more_escape_probes_and_honest_paths`,
`rev254_a_large_dot_named_send_still_pairs_with_its_share`.
