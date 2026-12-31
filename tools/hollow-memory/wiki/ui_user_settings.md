# Settings — the place (desktop) and the Settings tab (phone)

Rebuilt 2026-09-24 (design language session 16). The old `UserSettingsDialog`
(`dialogs/user_settings_dialog.dart`, a 920x680 modal) is **deleted**. Settings is now a
centre PLACE on desktop and the same page widgets pushed as sub-routes on the phone.

## Opening and closing (desktop)

- `ShellTab.settings` in `core/providers/shell_tab.dart`, flag `settingsTabOpenProvider`
  (`core/providers/settings_place_provider.dart`), written ONLY by `setShellTab()`.
- Open with `openSettings(read, {SettingsCategory? category})`; toggle with
  `toggleSettings(read)`. Callers: the dock gear (`bottom_bar.dart`, which carries the
  `NavSelectionMark` while open; `_Places` excludes settings from the Places mark/fold),
  Classic's `UserBar` gear (`selected` while open), Ctrl+, (`hollow_shell.dart`, toggles),
  the tray (`tray_service.dart`, opens, never toggles), Home's `editProfile` /
  `openUpdate` (profile / about), the profile card's edit (`profile_card_body.dart`).
- Unlike the other places it does NOT clear the selection, so closing (gear, Ctrl+,,
  Escape, the X) returns to the conversation underneath. Every navigation site that calls
  `setShellTab(null)` (servers, Home, DMs, notification taps) closes it too.
- `settingsCategoryProvider` remembers the page across closes.
- `hollow_shell.dart` renders `SettingsPlace` in place of the whole centre row: Dock mode
  swaps the ClipRect row (sidebar + chat + member panel), Classic keeps the `ServerStrip`
  and swaps the rest. Split view state survives underneath. `HelpPanelSlider` stays beside
  it (and beside server settings): Help is a tool over every place (2026-10-07, it vanished
  with the row before).

## The place (`settings/settings_place.dart`)

- Rail 240 (`kSettingsRailWidth`) on `surface`: "Settings" title on the rail's box edge
  (12, where the search box and item fills start), the search field, then the groups from
  `settings_catalog.dart` (Account: Profile, Security, Devices / App: Appearance,
  Accessibility, Notifications, Audio & video, Shortcuts / Connection and data: Network,
  Files & storage), a divider, About. Labels that join two words use "&" in sentence
  case, on this rail and Server settings' alike (since 2026-09-26). `SettingsRailItem`: grey 16 icon, `label` text, 32
  tall so all eleven fit a 768 px laptop; the active one is an `elevated` fill + textPrimary.
- Page column: `kSettingsPageMaxWidth` 720, padding 32 left / 48 right, one
  `SingleChildScrollView` owned by the host. The X (`Close settings (Esc)`) sits top right.
- **Centred pair (layout C):** a `LayoutBuilder` computes `bleed` so the block from the rail's
  box edge to the page column's end is centred; the bleed is painted `surface` (the rail
  colour runs to the window's left edge) and the page's scroll area still reaches the right
  edge. Below the pair's width bleed is 0 (the pair hugs the left edge). Design language 5.2.
- Search: `kSettingsSearchIndex` (label, category, keywords) plus category names; results
  replace the page; tapping one opens its page. Escape clears a search first, then closes.
- `_UnsavedProfileBar`: floats at the column's foot on every page while
  `profileDraftProvider.dirty`, ghost Reset + filled Save (loading, toasts).

## The kit (`settings/settings_kit.dart`)

One row for every page, desktop and phone:
- `SettingsPage(title, intro, children)`: each child is ONE big section; a `HollowDivider`
  with xl above and below separates each two (Vitalik 2026-09-24: spacing alone read as
  clutter). Top-level sections drop their own top gap (`_SettingsTopLevel` marker); nested
  ones keep xl.
- `SettingsSection(title, subtitle, action, children)`, `SettingsRow(title, subtitle |
  subtitleWidget, leading, trailing, wideTrailing, stackWhenNarrow, stackLeadShare,
  trailingTop, enabled, titleTrailing, titleWidget, monoTitle, info)`,
  `SettingsSwitchRow`, `SettingsChoiceRow<T>` (chips; its subtitle describes the SELECTED
  option), `SettingsSliderRow` (slider 200 + mono readout), `SettingsExpandRow` (reveals a
  list), `SettingsAdvanced` (the one fold per page, open when something inside is
  non-default), `SettingsNote`.
- `SettingsDensity(touch: true)`: rows 56, wide controls stack under the title, the page
  title hides (the phone's route bar names the page).
- ONE short line under a setting (Vitalik, Dec 13; built Dec 19): what it does or costs, and
  EVERY privacy consequence ("can see your IP address"); the rest is `info:`, a
  `HollowInfoButton` ("i"). On a computer it follows the name (`HollowTitleWithInfo`: the name
  stays one plain `Text`, the "i" after its last word, 28 px) and a click opens a popover
  (`showHollowMenu` surface, 320 px, no title) UNDER the whole row (`HollowInfoAnchor`), so the
  visible line stays readable; on a phone it sits just before the control (48 px target, no
  row growth) and a tap opens a bottom sheet titled with the setting. Never a tooltip, never a
  long press. A subtitle over 120 characters fails `design_language_guard_test` ("a settings
  description is one short line"); a destructive row's cost stays visible. Copy audit:
  the y1-infomock AUDIT (23 rows behind an "i"). Search keywords carry the words that moved
  (`settings_catalog.dart`, `settings_search_info_words_test`).
- No cards and no row icons. `leading` only for the thing the row IS (avatar, server,
  device tile). `SettingsCard` survives for Server settings until its own pass.

## Pages (`settings/pages/*_page.dart`, via `settingsPageFor(category)`)

- **Profile** (`pages/profile_page.dart`): Avatar / Banner / Background / Frame rows (48 slot, banner
  2.5:1, background 16:10, #187), Display name (hint "Enter a display name"), Status, About me, and a 220 live
  preview card (`ProfilePreviewCard`, above the rows on touch); Presence (Appear invisible);
  Connections (Twitch; in the F-Droid build only what an ordinary one left, to disconnect); Your art (`OwnedArtPanel`: Wear / Worn, More > Remove from Your art
  with a confirm, Rust `remove_owned_art` local only); Support marks
  (`SupportMarksSection`: two toggles, marks, codes waiting; the verified Twitch account is
  NOT listed there, Connections' Disconnect is its one control). The last two are absent on
  store builds. All edits live in `profileDraftProvider` (text controllers, staged
  images with pick generations, frame, background value), which survives leaving the page.
- **Security**: App lock (desktop password or phone PIN/biometric), Recovery (phrase, backup
  file export with its options inside the export dialog; while a phrase recovery's restore is
  pending, a row that reopens the restore chooser, 0.14), Privacy, People (verified,
  blocked as expand rows), Advanced (check a message proof, a dialog), Danger zone.
- **Devices**: device rows (`titleTrailing` "This device" badge; others in a More menu),
  Remove asks retired or lost or stolen first (0.14, wiki `ui_dialogs` "Removing a device"),
  Link another device (the page's filled), Advanced (sync check, reset the device list).
  A device WAITING for approval (restored backup, or cut off by a recovery): its title is
  one line beside the "Waiting" badge (a name ellipsizes, an id fallback is the whole id in
  a mono `PeerIdText`, shortened once to the width and keeping its ending; a `titleTrailing`
  Wrap wrapped "12D3..." over its ending on a phone); Refuse and Approve are a `HollowDialogActionRow` under the explanation once the
  text would keep less than three fifths of the row (`stackWhenNarrow`, `stackLeadShare:
  0.6`: every phone, a narrow desktop window), touch-sized on a phone, `trailingTop` so the
  tile and buttons sit on the title's line. "Link another device" below it stacks the
  same way with a touch-sized button. `devices_waiting_row_layout_test` (320 x 1.0/1.3/2.0,
  375 and 430 x 1.0/1.3, desktop 900).
- **Appearance > Theme** (#156, `settings/themes/`): tiles instead of the Dark and Light chips
  (`ThemeTiles`: Dark, Light, the eight built-ins, then your own), five across on the page, three on a
  phone, two at large text. A press puts a theme in use at once. Your own carry "···" and a right click
  or long press (Edit, Share, Duplicate, Delete). The accent bar shows for Dark and Light only. New theme
  starts from the colours in use. The editor (`theme_editor.dart`) is a dialog with the controls on the
  left and the sample on the right, or a phone page with the sample on top and each colour in a sheet
  that does not dim the page (`showHollowSheet(dimBehind: false)`). Only the sample changes until Save;
  Cancel, back, a swipe, Escape and a press outside all ask before a changed theme is dropped. The
  dialog keeps ONE height whatever its notes say, or the colour field would move under the drag.
  `ThemeSample` is drawn by real widgets under a `Theme` override and takes no text scaling (it is a
  picture). Tests `test/widget/custom_themes_test.dart`, shots `custom_themes_screenshot_test.dart`,
  fleet `custom_themes_desktop.json`, `custom_themes_restart.json`, `custom_themes_mobile.json`.
- **Appearance > Chat shapes** (#186): two chip rows, on computers and phones. **Avatars** (Square, Soft,
  Rounder, Circle; `avatarShapeProvider`, key `avatar_shape`) shapes people and servers everywhere;
  **Pictures and cards** (Square, Soft, Rounder; `pictureShapeProvider`, key `picture_shape`) shapes what
  sits in chat. Saved on the press, on this device only; Soft is the default and an unknown saved value
  reads as Soft. How the shapes reach the widgets: `rules_ui_flutter` "Shell, window, scale, theme".
- **Appearance** (desktop): Theme, Layout, Chat shapes, then **Places** (#141, 0.14.1,
  `SidebarItemsSection`): the subtitle says Home always shows (no switch), then one `SettingsSwitchRow` per available
  place (no Shop row on store builds) writing `hiddenSidebarItemsProvider` (setting key
  `sidebar_hidden_items`, newline-joined `SidebarItem.key`s, local to the device, loaded in
  `loadLayoutPrefs`). The notifier never saves before it has read the stored value, runs reads and
  writes on one chain so fast toggles land in order, keeps names a newer build saved, and `setShown`
  throws on a failed save (`saveSidebarItem` toasts it). It governs the Classic rail and the dock alike; a phone has neither.
- **Accessibility**, **Notifications**, **Audio & video** (call quality
  spells out the bitrate; `CameraQualityRows` below), **Shortcuts** (desktop only), **Network** (relay row with Change,
  Relay health expand, offline delivery, GIFs and previews, Advanced keys/proxies),
  **Files & storage** (usage, downloads, image quality, data folder + profiles, Advanced
  caches), **About** (header, Updates incl. What's new and Earlier versions, contact with
  hollow.anonlisten.com, legal).
- **Camera resolution** and **Camera frame rate** (`CameraQualityRows` in `audio_section.dart`): chips
  under the Camera picker on a computer, first in "Calls" on a phone, which shows BOTH with every
  choice (Vitalik, Dec 24: what matters most is that people can change it). The line under the title
  says what the picked one means; the room caps and the nearest-size rule sit behind the "i". A
  computer whose last look found no camera hides both; a list that FAILED keeps them. A change
  applies at once, except that Linux opens a camera once per call: there both "i" texts say a bigger
  mode waits for the next call, and during a call the line under the title says it too.
  `debugAudioVideoOnPhone` draws the phone's page in a test.
  `test/widget/camera_quality_settings_test.dart`, pictures `camera_quality_screenshot_test`.
- **Blur background** and **Check your camera** (`camera_blur_rows.dart`, #31), under the two camera
  choices on a computer and a phone. The switch shows native's word while a camera runs (a spinner by the
  name until it answers) and is hidden where native does not know the call, unless blur is on. The check
  opens the camera as a call would (`cameraPreviewProvider`) and closes with the page, a call or room, the
  app lock and a phone's app switch. The same switch: a call's More menu (`cameraBlurMenuItem`) and the
  button on a phone's own picture (`MobileOwnPicture`), all in `call/camera_blur_control.dart`, with the
  toast texts. Pressing Camera when blur cannot work asks (`toggleCallCamera`): "Keep camera off" is the
  highlighted answer, "Use without blur" counts for that call or room only, and every other way out keeps the
  camera off. The visible line carries what the blur can miss; the "i" never repeats it. The check keeps its
  room free before the picture comes (405 px high at most, 320 on touch), so the page never moves. After a press the
  phone's own picture says "Blur on" or "Blur off" for two seconds, once native answered. `test/widget/camera_blur_ui_test.dart`, pictures `camera_blur_screenshot_test`.
- **NSFW** (`NsfwSection` in `network_section.dart`): "Show NSFW channels" (#137), this device's own switch, asked once (`confirmShowNsfwChannels`), on every device whose 18+ gate is open; beside it on a computer "Allow NSFW on my phones" (the identity's choice, `confirmAllowOnPhones` first), on a sideloaded Android phone "Allow NSFW on this phone" (`confirmAllowOnThisPhone`). An iPhone and a store Android have no section until a computer allowed it (`NsfwSection.shows`), and the search follows (`NsfwRow`). After this computer's own 18+ join `offerAgeGateForPhones` offers the phones' setting once. Wiki `ui_mobile` "NSFW servers and channels on phones". The word is NSFW everywhere, "18 or older" only where a person is asked their age (choice G).
- **Get help** (0.14, `settings/pages/get_help_page.dart`, lifeBuoy icon): stands apart with About at the END of the rail (`SettingsCategory.help`, no group). Emergency numbers and hotlines from a bundled list, never fetched; wiki `ui_help` "Get help".

## Phone (`mobile/tabs/mobile_settings_tab.dart`)

The tab lists the identity row, the same groups (Shortcuts omitted), About, then Help and
the Shop, then the status/news/relay cards. Each row pushes `_SettingsSubPage` hosting
`SettingsDensity(touch: true, settingsPageFor(c))`. Profile's route bar carries Reset +
Save for the draft. Phone-only flows live in the shared pages behind platform checks.
