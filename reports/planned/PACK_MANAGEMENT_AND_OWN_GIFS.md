# Pack management and your own GIFs (design, track a18-packs)

Status: BUILT (phase 2, Dec 12), all five questions answered as recommended. Built as
designed, plus a transcode pixel budget (40 M output pixels across frames, section 4.4) after
the peak was measured, a keep-from-a-message for stickers into Ungrouped, and phone "Add pack
from file" as a row (no room in the header). Gates: wiki `security_write_gates` §98, R-AR-15.
Mockups: `.team/mockups/` in the a18-packs worktree (overview images listed in section 9).
Sources: GitHub #192 (Rong-Yao's suggestion), Vitalik's ask of Dec 12, wiki `emotes.md`
(Stickers, Making a Pack, GIF Picker, Asset Rail), `rules_files_assets.md`,
`rules_ui_flutter.md`, `HOLLOW_DESIGN_LANGUAGE.md`.

## 0. The proposal in one paragraph

The picker picks, the Settings page organises. The expression picker keeps only what you do
while talking: choose a pack, send, upload into the pack you are looking at, share that pack
to this chat. Everything else (pack order, rename, delete, import from a file, save to a
file, moving and removing stickers, sticker order, GIF list rename and delete, your emotes)
moves to a new Settings page, **Stickers, GIFs & emotes**, reachable from a "Manage" button in
every picker footer. The sticker pack dropdown becomes Rong's carousel: a strip of pack
tiles, each showing the pack's first sticker. The GIF tab gains **Mine**: GIFs you upload or
save from a chat. An own GIF travels exactly like a KLIPY GIF already does once picked (an
animated WebP on the asset rail, `[a:g:hash:w:h]`), so a 0.15.0 receiver shows it as a GIF
with no wire change.

## 1. Today's map

### 1.1 Picker surfaces

| Surface | Where | What it holds today |
|---|---|---|
| Desktop popover host | `lib/src/ui/chat/expression_picker.dart:27` `showExpressionPicker`, `:96` `_PickerHost` (360 x 440) | Tabs Emoji / GIFs / Stickers (`ExpressionPanel`, `:165`), `onSharePack` wiring |
| Desktop callers | `chat_pane.dart:1173`, `channel_chat_pane.dart:1397` (`_openExpressions`, `onSharePack: _shareFileToChat`) | |
| Phone sheet | `lib/src/ui/mobile/mobile_chat_route.dart:1264` `_openExpressions` (tall sheet, 0.85) | Same `ExpressionPanel` |
| Stickers tab | `lib/src/ui/chat/sticker_picker.dart:268` `StickerPickerBody`; chips Server / Mine / KLIPY / Recent at `:551` | |
| Stickers > Mine | `sticker_picker.dart:663` `_mineTab` | Pack dropdown (`PickerListDropdown`) + "Pack options" button `:697-707`; grid; footer "Upload to pack" + "Add pack" `:729-775` |
| Pack menu (dropdown) | `sticker_picker.dart:788` `_openPackPicker` | All packs, Ungrouped, each pack, "New pack" (inline name field `:860`) |
| Pack options menu | `sticker_picker.dart:904` `_packMenu` | Rename pack, Share to this chat, Save pack to file…, Delete pack |
| Sticker cell menu | `sticker_picker.dart:1147` `_actionsFor` | Save to my stickers (KLIPY), Add to pack…, Remove from recent, Remove from pack, Delete sticker / everywhere |
| Pack import (file) | `sticker_picker.dart:1038` `_importPack` (file picker `.hollow-pack` + `.zip`) | |
| Pack export / share | `sticker_picker.dart` ~`:990-1030` (temp `.hollow-pack`, `onSharePack`; "Save pack to file…") | |
| Upload | `sticker_picker.dart:46` `pickAndProcessSticker` (png/jpg/webp/gif, `pickImageBytes`, no size pre-check) | |
| GIFs tab | `lib/src/ui/chat/gif_picker.dart:167` `GifPickerBody`; chips Popular / Favourites / Recent `:473-497`; "Powered by KLIPY" always | |
| GIF Favourites | `gif_picker.dart:521` `_favoritesView`, `:546` `_listRow` (list dropdown + "List options" `:561`), list menu `:569` | Rename list, Delete list, New list |
| Shared dropdown | `gif_picker.dart:890` `PickerListDropdown` (chip + optional options button, #192) | |
| GIF library store | `lib/src/core/providers/gif_library_provider.dart:12-19` (`gif_library` JSON: recents 60, favourites 500, lists 20) | Proxy-relative media paths only |
| Emoji tab > Mine | `lib/src/ui/chat/emoji_picker.dart:490` `_mineTab`, upload `:534/:570`; right-click "Remove from my emotes" | |
| Hold preview | `lib/src/ui/chat/expression_preview.dart:86` `ExpressionPreviewTarget` (#159) | Every cell's actions |

### 1.2 Management outside the picker

| Surface | Where | Holds |
|---|---|---|
| Server emotes and stickers | `lib/src/ui/server_settings/pages/emotes_page.dart:32` `EmotesPage` (desktop + phone) | Add/remove gated on `Permission.manageEmotes`; stickers added with `pack: ''` (`:91`), 50 cap each |
| Received pack card | `lib/src/ui/chat/sticker_pack_card.dart:100` `StickerPackCard`, `_add` `:165` | Preview (budgeted, HOL-SEC-205) + "Add" |
| Shop art (`.hollowpack`, a DIFFERENT format) | `lib/src/ui/shop/hollowpack_import.dart`, `owned_art_panel.dart:44` ("Your art", Settings > Profile) | Frames, avatars, banners. Not touched by this design. |
| Settings pages | `lib/src/ui/settings/settings_catalog.dart:16-66` (labels, icons, groups), `settings_place_frame.dart:242` rail, phone `mobile_settings_tab.dart:40` `openMobileSettingsPage` | No page for personal stickers, GIFs or emotes |

### 1.3 Rust and storage

| Piece | Where |
|---|---|
| Personal sticker vault + caps (50 packs, 120 per pack, 600 total) | `rust/hollow_core/src/api/stickers.rs:27-29`, CRUD `:111-229` (`personal_stickers (pack, hash, name, animated, w, h, source, added_at)`) |
| Declared (empty) packs | Dart `sticker_provider.dart:294` `stickerPacksProvider` (`sticker_packs` setting); recents `:88` |
| `.hollow-pack` export / preview / import | `api/stickers.rs:459` / `:555` / `:644`; `open_pack` refuses `format_version > 1` (`:601`) |
| Transcodes | `node/image_convert.rs:2822` `process_gif_for_send` (480 px, 2 MB, ladder to 320/Q45), `:2839` `process_sticker_for_send` (512 px, 512 KB), shared `:2857` `process_asset_for_send` (300 frames, GIF / animated WebP / APNG / still) |
| Rail receipt caps | `node/assets.rs:60` `recv_cap` (Sticker 512 KB, Gif 2 MB) |
| Token grammar | Rust `node/emotes.rs:310` `parse_asset_token`, Dart `lib/src/core/message_tokens.dart:21` `assetTokenRegex` (kind `s` or `g` only) |
| One block asset per message | `chat_pane_shared.dart:161` `exceedsAssetLimit` |
| Eviction pin | `api/storage.rs:1647` `referenced_asset_hashes` (personal emotes, personal stickers, server sets, banners, icons) |
| Display gate | `api/emotes.rs:87` `get_emote_bytes` -> `image_gate::rail_blob_shown` |

## 2. The problems

1. **The Mine tab is a toolbar with a grid in it.** Stickers > Mine carries a search field,
   four source chips, a pack dropdown, an options button with four actions, the grid, and a
   two-button footer (Upload, Add pack). Rong counted it right: there is no room for the
   things people still ask for (order, moving many stickers, removing many).
2. **Actions in hidden places.** Before f9566d39e the pack actions were right-click or hold
   only and testers took Save and Share for removed. The button fixed findability, not the
   crowding.
3. **No order.** Packs sort alphabetically with Ungrouped first; stickers inside a pack sort by
   whatever `list_personal_stickers` returns. A pack's look in the picker is not yours to set.
4. **No bulk work.** Removing 30 stickers from a pack is 30 right-clicks.
5. **Two places to manage what you made, zero for what you collected.** Server sets have a
   page (server settings); your own emotes, stickers and GIF lists have none.
6. **GIFs have no "Mine".** Only KLIPY search, KLIPY favourites and recents. A GIF someone sent
   you cannot be kept, and a GIF you made cannot be sent at all.
7. **The same pattern twice.** The GIF Favourites row repeats the dropdown + options button,
   with the same crowding at 320 px.

## 3. The proposal

### 3.1 The rule

- **In the picker:** pick and send; choose which collection is shown; upload into the shown
  collection; share the shown pack to THIS chat (only the picker knows the chat). One
  "Manage" icon button opens the place where everything else lives.
- **In Settings > Stickers, GIFs & emotes:** order, rename, delete, import from a file, save to
  a file, select many, move, remove, set a pack's picture, GIF list rename and delete, your
  emotes.
- Per-item actions under a hold or right-click stay in the picker (Add to pack, Remove,
  Save to my stickers, Save to my GIFs): they act on what you are looking at, and a phone has
  no other way in. Only collection-level work moves.

### 3.2 The picker (desktop popover and phone sheet; mockups `overview_picker_desktop.png`, `overview_picker_phone.png`)

Stickers tab:
- Search and the source chips (Server / Mine / KLIPY / Recent) stay as they are.
- **Mine:** the dropdown and options button become a **pack strip**: "All packs" (grid icon),
  "Ungrouped" (inbox icon, only while it holds stickers), then one tile per pack showing its
  first sticker, in YOUR order. Selected = the chip's accent-muted fill. 36 px tiles on
  desktop, 44 px on a phone; it scrolls sideways past the panel (the existing
  `EdgeScrollRow`). Hover shows the pack name; a phone shows the name in the footer button.
- **Footer**, all ghost (a toolbar never mixes variants): `Upload to “Cats”` (or `Upload a
  sticker` on All packs), then two icon buttons: **Share “Cats” to this chat** (only on a
  named pack, only when the host passes `onSharePack`) and **Manage stickers** (opens the
  Settings page on its Sticker packs tab).
- Gone from the picker: Add pack (import), the pack options menu (Rename, Save pack to file,
  Delete pack), "New pack" in the dropdown. New packs come from Manage, and from the cell
  menu's existing "Add to pack… > New pack…", which stays because it is the natural moment
  to make one.
- Server tab: unchanged, plus a **Manage server stickers** icon in its footer only for a member
  holding MANAGE_EMOTES; it opens `openServerSettings` on the Emotes & stickers page.
- Empty states keep today's copy ("Your stickers work in every chat" / "This pack is empty").

GIFs tab:
- Chips become **Popular / Mine / Favourites / Recent**.
- **Mine** (`picker_after_gifs_mine_desktop.png`): your GIFs, newest first or in your order, in
  the same two-column masonry. Search filters your GIFs by their private names (placeholder
  "Search your GIFs"), the way Stickers > Mine filters stickers; every other GIF view keeps
  "Search KLIPY" (KLIPY's attribution asks for that exact text). "Powered by KLIPY" shows only
  in KLIPY views, as the sticker tab already does.
- Footer: `Upload a GIF`, then **Manage GIFs**.
- Empty: "No GIFs of your own yet" / "Upload one from your files, or save a GIF someone sent
  you."
- **Favourites:** the list dropdown stays (choosing a list is picking); its options button goes,
  rename and delete move to Manage > GIFs > Favourite lists. "New list" stays in the dropdown.
- Recent lists own GIFs too (a recents row gains an optional hash; rows with a hash draw from
  the local blob, never a URL).

Emoji tab:
- Mine's footer becomes `Upload emote` + **Manage emotes**. Right-click "Remove from my emotes"
  stays.

### 3.3 The manage page (mockups `overview_manage_desktop.png`, `overview_manage_phone.png`)

A new Settings category `SettingsCategory.expressions`, label **Stickers, GIFs & emotes**
(icon `LucideIcons.sticker`), in the App group after Appearance, with settings-search entries
(sticker, pack, GIF, emote, hollow-pack, import, export). Desktop: a page in the Settings place
(`settings_kit`). Phone: `openMobileSettingsPage`, so the same page at touch density. The
picker's Manage button calls `openSettings()` with this category on desktop (the picker
closes; closing Settings returns to the chat) and pushes the page over the chat route on a
phone (back returns to the chat).

Why Settings and not a dialog from the picker: the work is occasional and wide (600 stickers,
drag to reorder, selection), a phone dialog is too cramped for it, a page is findable from
Settings search and Rong suggested Settings. Why not the server settings page: these are
personal and work in every chat.

The page opens with one line ("Everything here works in every chat and stays on this
device. Save a pack to a file to keep a copy.") and three chip tabs with quiet totals:
**Sticker packs · GIFs · Emotes**.

Sticker packs tab:
- Section "Sticker packs" (count `5 of 50`, action ghost **Add pack from file**, the existing
  `.hollow-pack`/`.zip` picker and import report).
- One `HollowListRow` per pack in picker order: the pack picture, name, "14 stickers", an
  options button (Rename, Save to file, Delete) and a drag handle. **Ungrouped** first, fixed,
  no options. A last row **New pack** (`promptForName`, duplicate names refused as today).
- Drag reorders packs; the order is the picker strip's order.
- Opening a pack (`manage_pack_detail_desktop.png`): back to Sticker packs, the pack's name,
  a row of ghost actions **Upload · Select · Rename · Save to file** (phone: Upload · Select ·
  more), the stickers in order (drag to reorder; the first is the pack picture, marked with a
  small star), and a separate **Delete this pack** section at the foot with an outline danger
  button (destructive actions out of reach; delete confirms with `showHollowConfirm`, saying
  stickers also in another pack stay there).
- **Select** (`manage_pack_select_desktop.png`): tap stickers, then **Move to pack**, **Remove
  from “Cats”**, Cancel. Delete everywhere stays a per-sticker action (with its confirm),
  never a bulk one: losing artwork in bulk is the mistake to avoid.
- Phone: hold a sticker for a sheet (Make it the pack picture, Add to another pack, Remove
  from “Cats”, Delete everywhere); **Arrange** in the bar switches the grid to drag mode with
  handles, Done ends it (`manage_pack_arrange_phone.png`). Drag needs its own mode on a phone
  because a hold already opens the sheet.

GIFs tab (`manage_gifs_desktop.png`):
- Section "Your GIFs" (count `9 of 100`, action **Upload GIFs**, several files at once): tiles
  with their private names, drag to reorder, right-click or hold: Rename, Remove. Note: "Only you
  see these names." (true: the token carries no name).
- Section "Favourite lists": one row per list (count of GIFs, options: Rename, Delete).

Emotes tab: your emotes with `:name:`, Upload emote, Rename (a new name for future messages;
old messages keep the old token, which renders by hash), Remove. Emotes are typed by name, so
no order.

### 3.4 How each operation works

| Operation | Where | Mechanism |
|---|---|---|
| Pack order | Manage, drag | New Dart setting `sticker_pack_order` (list of names); the strip and the manage list sort by it, unknown packs (imports, old data) after it alphabetically. Rename rewrites the entry, delete drops it (both already touch `sticker_packs`; the same two places). |
| Sticker order in a pack | Manage, drag | Additive `position INTEGER NOT NULL DEFAULT 0` column on `personal_stickers` (Rust migration; old rows sort by `added_at` as today). FFI `reorder_personal_sticker_pack(pack, hashes)`. The pack picture = first by position. Export writes `items[]` in this order; import keeps the manifest order (both are v1 behaviour already: the signature covers the items IN ORDER). |
| Rename, delete, new | Manage | Existing FFI `rename_personal_sticker_pack` (merges on collision), `remove_personal_sticker_pack`, `stickerPacksProvider`. |
| Move / remove many | Manage, Select | Loop over existing `add_personal_sticker` / `remove_personal_sticker` (one FFI per row is fine at 120 per pack), or one batch FFI if the loop proves slow. |
| Share to this chat | Picker footer | Existing export to a temp `.hollow-pack` + `onSharePack`. |
| Save to file | Manage | Existing `export_personal_sticker_pack` + `saveFile` (phone temp-file detour). |
| Import | Manage "Add pack from file"; chat card "Add" | Existing `preview_sticker_pack` / `import_sticker_pack` (budgeted, re-hashes, never re-encodes). Unchanged. |
| GIF list rename/delete | Manage > GIFs | Existing `GifLibraryNotifier` calls, moved. |

### 3.5 Emotes, stickers and GIFs side by side

| | Emotes | Stickers | GIFs |
|---|---|---|---|
| Identity | name (`[e:name:hash]`) | hash (`[a:s:hash:w:h]`) | hash (`[a:g:hash:w:h]`) |
| Personal collection | Mine (synced across your devices, #76) | Mine, in packs (this device) | **Mine (new, this device)** |
| From the web | FFZ (curated, search) | KLIPY | KLIPY |
| Kept from the web | added to Mine as a blob | "Save to my stickers" (a blob in Mine) | Favourites (KLIPY rows, re-fetched from the proxy) |
| Server set | 50, MANAGE_EMOTES | 50 (with a pack label), MANAGE_EMOTES | none (not proposed) |
| Sizes | 64 px, 32 KB still / 256 KB animated | 512 px, 512 KB | 480 px, 2 MB |
| In a message | inline | one block per message | one block per message |
| Manage | Settings page, Emotes | Settings page, Sticker packs | Settings page, GIFs |

### 3.6 Personal vs server packs, and MANAGE_EMOTES

Nothing changes in who may do what. Personal packs and GIFs are local rows; no peer can write
them, and the Settings page only edits your own. Server stickers stay on the server settings
page behind `Permission.manageEmotes` (author gate and both ingest matrices, unchanged); the
picker's Server tab only links there for a holder of that permission (the link is a
convenience, the gate stays where it is). Not proposed now: grouping server stickers by their
existing `pack` label in the picker, and "Add to this server" from a personal sticker (both
fit later without a wire change; the second is just `add_server_sticker`).

## 4. Your own GIFs

### 4.1 Flow (mockup `overview_own_gif_flow.png`)

1. GIFs > Mine > **Upload a GIF** (or Manage > GIFs > Upload GIFs, several files).
2. The file picker filters `gif`, `webp`, `png` (APNG). Before reading: the file's size is
   checked (no `withData` read of a 200 MB file into Dart).
3. A "Converting" cell appears first in Mine (spinner) while Rust transcodes.
4. Done: the cell becomes the GIF, toast "Added to your GIFs". Refused: the cell goes, an error
   toast says why ("That GIF has more than 300 frames. Try a shorter one.", "That file is too
   big to use as a GIF.", "That picture doesn't move. Add it as a sticker instead.").
5. A tap sends it like any GIF (send on click, panel stays open, one block asset per message).

Saving one someone sent: a message holding a GIF block gets **Save to my GIFs** in its menu
(right-click / hold, `message_action_bar.dart`), and a sticker block gets **Save to my
stickers** (pack submenu). The bytes are already in our asset store (pulled at the kind's cap,
hash-checked, gated by `image_gate` before they were drawn), so saving is a row write, no
decode and no re-encode: the same hash, so it stays the same GIF for everyone.

### 4.2 Transport: what is stored, what is sent, and what 0.15.0 shows

| Option | Stored as | Sent as | A 0.15.0 receiver shows |
|---|---|---|---|
| **A. Asset rail, kind GIF (RECOMMENDED)** | animated WebP from `process_gif_for_send` (480 px, 2 MB), `save_asset_blob(.., "gif")`, row in a new `personal_gifs` table | `[a:g:hash:w:h]`, exactly the token a picked KLIPY GIF sends today | **The GIF, animating, in the 300 x 250 GIF box**, indistinguishable from a KLIPY GIF: "GIF loading" box first, bytes pulled at `AssetKind::Gif` (2 MB cap) from the sender's devices (DM) or any room member holding it (server), retried by the 0.15 pending-ask table while the holder is away; "GIF" in notifications; counts in the one-block-per-message budget. Zero wire change. |
| B. A file attachment (`.webp`) | at-rest file | file header + stream | An image file card: auto-download gate, 34 MB send limit, location strip on send, not a GIF block, no picker semantics. Works, but it is a file, not a GIF. |
| C. A new token or `AssetKind` (`[a:u:…]`, `OwnGif`) | as A | a new token | **Raw text** `[a:u:<64 hex>:480:270]`: 0.15.0's `assetTokenRegex` and `parse_asset_token` only know `s` and `g`, so the message renders as text and nothing is ever pulled. A wire change for nothing: an own GIF needs nothing a KLIPY GIF lacks. |
| D. Ride the sticker kind with GIF bounds | as A | `[a:s:…]` | A 160 px sticker box, and any blob over 512 KB is REFUSED at the receiver's sticker cap and re-asked forever (placeholder). |

So: **A**. The receiver cannot tell an own GIF from a KLIPY GIF, which is also the private
answer (nothing in the message says where it came from).

### 4.3 Data model

- Rust (`storage/messages.rs`, additive migration): `personal_gifs (hash TEXT PRIMARY KEY,
  name TEXT NOT NULL DEFAULT '', w INTEGER, h INTEGER, source TEXT, added_at INTEGER,
  position INTEGER NOT NULL DEFAULT 0)`. `source` = `upload` | `saved` (no origin beyond that).
- FFI `api/gifs.rs` (or a new `api/own_gifs.rs`): `process_and_store_own_gif(path)` (reads and
  checks the file in Rust, see 4.4), `add_personal_gif(hash, name, w, h, source)` (for Save to
  my GIFs: refuses a hash with no stored blob of kind `gif`), `list_personal_gifs`,
  `rename_personal_gif`, `remove_personal_gif`, `reorder_personal_gifs`.
- Eviction: `referenced_asset_hashes` adds `personal_gifs`, or the 512 MB LRU would delete
  your own uploads.
- Dart: `personalGifsProvider`; the GIF grid cell draws through `emoteBytesProvider` (gated by
  `rail_blob_shown`), never a URL.
- Local only, like personal stickers. Sibling sync of stickers AND GIFs is one later track: it
  needs a `PersonalStickerSync`-style message (a wire change with a `same_identity` gate,
  modelled on `PersonalEmoteSync`). Not in this round unless Vitalik wants it (question 4).
- No GIF packs: `.hollow-pack` stays stickers only. If GIF collections ever export, that is
  `format_version: 2`, which 0.15.0 refuses whole ("That pack was made by a newer version of
  Hollow", `api/stickers.rs:601`) instead of half-importing GIFs as stickers.

### 4.4 Sizes and caps

| | Own GIF | (Sticker, for comparison) |
|---|---|---|
| Source file | at most 25 MB (`full.php`'s cap for a KLIPY source), checked before reading | none today; phase 2 adds 25 MB to sticker uploads too |
| Source canvas | at most 4096 x 4096 (`MAX_DECODE_DIM`, read from the header first) | same |
| Frames | at most 300 (`process_asset_for_send`), at least 2 (a still is refused) | at most 300, stills fine |
| Output | animated WebP, at most 480 px, at most 2 MB (= `AssetKind::Gif` cap; ladder 480/Q80 down to 320/Q45) | 512 px, 512 KB |
| Collection | 100 GIFs (worst case 200 MB pinned; with the sticker vault's 300 MB worst case the two stay inside the 512 MB default asset cap) | 600 stickers, 50 packs, 120 per pack |
| Name | private label, at most 32 characters (the GIF list name limit), default = file name stem | `MAX_STICKER_LABEL` |

Memory: frames are resized while decoding, but 300 frames of 480 x 480 RGBA is about 276 MB
at the peak of a transcode (stickers at 512 px: about 315 MB). That is today's KLIPY and
sticker path too. Phase 2 measures the peak on the iPhone; if it is near the limit, the
transcode gets a pixel budget (frames x width x height) and refuses "too long" earlier.

Not in this round: MP4/WebM sources (most "GIFs" on the web are videos; the minimal ffmpeg has
only `scale` and phones decode with platform codecs; a later track).

## 5. Security tripwires and their gates

TRIPWIRE list for phase 2 (the lead sends it to the reviewer):

1. **Peer bytes reaching a decoder (own GIF upload, sticker upload).** A file you pick may be one
   someone sent you (saved with Save as), so the upload is treated as stranger bytes: size
   checked before reading (25 MB), header validated by
   `image_convert::validate_remote_image_header` (format allowlist, 4096 per side) BEFORE any
   decoder runs, then `image_gate::judge_for_ffi` (the pure-Rust full decode) must pass before
   the transcode, whose libwebp `webp_animation::Decoder` would otherwise be the first parser of
   an animated WebP. The re-encode is the sanitiser; the stored blob is only our own output.
   New rule row in `security_write_gates.md` (own-GIF and sticker upload) + `audit/requirements.md`.
   Tests: an oversize header refused before decode, a file over 25 MB refused before read, a
   still refused, a 301-frame GIF refused, a valid GIF stored at kind `gif`.
2. **Save to my GIFs / my stickers from a message.** Writes a row naming a hash; no bytes move.
   Gate: the blob must already be stored AND stored as the matching kind (`gif` for GIFs,
   `sticker` for stickers: a 2 MB GIF blob must never become a "sticker" that receivers refuse
   at 512 KB), dims re-read from the stored WebP header, not from the token. The row is local
   and user-triggered, never reachable by a peer frame. Test: save refused for a missing blob
   and for a kind mismatch.
3. **Receipt caps and unsolicited bytes.** Unchanged and relied on: an own GIF is pulled by others
   through the existing requested-only rail (`pending_asset_asks`, recorded kind, 2 MB cap,
   hash check, WebP header ceiling; `security_write_gates` §2 row for `save_asset_blob`). No new
   ingest path, no new `HavenMessage`, no new `AssetKind`. A peer can still ask us for any hash we
   hold (as today for every asset); hashes are only known to people who saw the GIF.
4. **Display.** Mine cells and the manage grid read bytes only through `emoteBytesProvider` ->
   `rail_blob_shown` (image_gate). No new site in `test/image_file_decode_guard_test.dart`
   (the prototype under `test/screenshots/` is not lib code and is deleted in phase 2).
5. **`.hollow-pack` import.** Unchanged (HOL-SEC-205 budget, re-hash, never re-encode,
   `format_version` check). Moving the button changes no gate. Sticker ORDER on import comes
   from the manifest's item order, bounded by the same 120-entry budget.
6. **Persisted structs.** `personal_gifs` and the `position` column are additive migrations
   (an existing database must open; test on a copy). The GIF library JSON gains an optional
   `hash` on recents rows: tolerant per-row decode already drops what an older build cannot
   read, on this device only.
7. **KLIPY terms** (not a code gate, a policy one; memory `project_ffz_klipy_terms_conflict`):
   Mine never fetches from KLIPY and never converts a favourite into an owned blob. "Save to my
   GIFs" on a chat GIF keeps bytes that are already on the device, whatever their origin
   (we cannot tell, by design). See question 2.

No tripwire: pack order (a local setting), moving buttons, the manage page itself.

## 6. Phase 2 plan (after Vitalik's answers)

One builder (UI + small Rust), `builder-secure` review for the upload gate:
1. Rust: `personal_gifs` table + FFI; `position` column + reorder FFI; upload path with the
   size / header / image_gate checks for GIFs and stickers; `add_personal_gif` kind check;
   `referenced_asset_hashes`. Unit tests per gate (RED first), mutation pass on the gates.
2. Dart: picker changes (strip, footers, GIF Mine, Recent rows with a hash, footers' Manage
   buttons), the Settings page (desktop + phone), Save to my GIFs / stickers in the message menu,
   `sticker_pack_order`.
3. Widget tests: picker tabs and footers, strip order, manage page states (1, 6 and 12 packs;
   empty; select), Save to my GIFs. Screenshots desktop (800, 1280, 2500) + phone (375, 320),
   dark and light.
4. Fleet: upload a GIF on one throwaway peer, send it to a 0.15.0 build peer and a new build
   peer, both show it animating (DM and server channel).
5. Docs: wiki `emotes.md` (Mine GIFs, manage page, order), `rules_files_assets.md` (own-GIF
   caps), `security_write_gates.md` rows, `audit/requirements.md`; WHITEPAPER only if it lists
   asset kinds (it does not change: same kind, same token).

## 7. Open questions for Vitalik

1. **Where management lives.** Recommendation: a Settings page "Stickers, GIFs & emotes",
   opened from a Manage button in every picker footer (the mockups). Alternative: a large
   dialog over the chat from the picker. The page is findable, wide enough for order and
   selection, and is what Rong suggested.
2. **Save to my GIFs on any GIF someone sends you**, given the KLIPY terms question (a received
   GIF may have come from KLIPY and we cannot tell). Recommendation: yes. The bytes are already
   on the device; this only keeps them from being evicted, like Save as on an image. Mine itself
   never fetches from KLIPY.
3. **Own GIF limits:** 100 GIFs, 25 MB source, 300 frames, output 480 px / 2 MB, stills refused.
   Recommendation: as listed (keeps stickers plus GIFs inside the default 512 MB asset cap).
4. **Sync between your devices.** Stickers and GIFs stay on one device this round (emotes
   already sync), and "Save pack to file" is the backup. Recommendation: a separate later track
   for sticker + GIF sibling sync (it is a new message type, so it wants its own review).
5. **GIF favourite lists' rename and delete move to Manage too** (the picker keeps choosing a
   list and New list). Recommendation: yes, so both tabs follow one rule.

## 8. Copy used in the mockups

Sepia review run Dec 12 on the sentences (route: other prose; isolated hits, fixed: two
semicolon splices, "keep" twice, "its picture there", "for its actions"). Labels are plain
sentence case. Phase 2 runs Sepia again on whatever changes.
"Stickers, GIFs & emotes"; "Everything here works in every chat and stays on this device.
Save a pack to a file to keep a copy."; "Sticker packs", "GIFs", "Emotes"; "Add pack from
file"; "New pack"; "Drag a pack to change its place in the picker. The picker shows each pack
by its first sticker."; "Upload", "Select", "Rename", "Save to file", "Move to pack",
"Remove from “Cats”", "Delete this pack", "Stickers that are also in another pack stay
there."; "Make it the pack picture", "Add to another pack", "Delete everywhere"; "Arrange",
"Done"; "Drag to change the order. Tap Done when it looks right."; "Hold a sticker to move or
remove it. The picker shows the pack by its first sticker."; "Your GIFs", "Upload GIFs",
"Only you see these names."; "Favourite lists", "Lists sort the KLIPY GIFs you starred.";
"Upload a GIF", "Manage GIFs", "Manage stickers", "Share “Cats” to this chat"; "No GIFs of
your own yet", "Upload one from your files, or save a GIF someone sent you."; "Converting";
"Added to your GIFs"; "That GIF has more than 300 frames. Try a shorter one."; "That
picture doesn't move. Add it as a sticker instead."; "Save to my GIFs".

## 9. Mockups

Real Hollow components (`HollowTabBar`, `HollowChip`, `HollowChipTabs`, `HollowListRow`,
`SettingsPage`/`SettingsSection`/`SettingsRail`, `MobileSettingsSubPage`, `HollowButton`,
`HollowIconButton`, `HollowEmptyState`, `showHollowMenu`, `HollowToast`) in a throwaway
prototype (`test/screenshots/pack_mockup_kit.dart`) rendered by
`test/screenshots/pack_management_screenshot_test.dart`; the "today" shots are the real
`StickerPickerBody` and `GifPickerBody`. Sticker and GIF art is generated.

Overviews (one per surface), under `.team/mockups/`:
- `overview_picker_desktop.png`: today vs proposed, stickers and GIFs, empty states, light.
- `overview_picker_phone.png`: the sheet, 390 and 320 px, dark and light.
- `overview_manage_desktop.png`: packs, one pack, selecting, GIFs, empty, 800 px.
- `overview_manage_phone.png`: packs, hold sheet, arrange, GIFs.
- `overview_own_gif_flow.png`: empty, converting, added, refused, save from chat, phone.
