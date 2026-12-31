# Area rules: Flutter UI, widgets, state

Moved out of CLAUDE.md on 2026-09-29, when the file was split by area. CLAUDE.md sends
every session here (and to the `hollow-ui` skill) BEFORE it writes or edits anything in
`lib/src/ui`, `lib/src/theme` or a UI-facing provider. Many of these are CI-guarded; the
guard catches the breakage, this page says why. Mobile-only UI rules are in
`rules_mobile_push.md`.

## Hover, dialogs, menus, toasts

- All UI = Hollow widgets (`src/ui/components/`; icons Lucide, `brand_icons.dart`,
  `atlas_icons`), no Material: HollowPressable/Button/IconButton/TextField/Dialog
  (`showHollowDialog()`)/Tooltip/Toast/Toggle/Checkbox. Chat = ONE MessageRow/ChatHeaderBar/
  ChatComposerRow; names via `namePaintFor(MASTER, hollow, field:)` (or `ref.namePaint` /
  `ref.personNamePaint`, `name_color_provider.dart`) drawn by `NameText` (a gradient = the
  text's own foreground shader, no `ShaderMask`), never a raw `nameColorFor` at a new site:
  that skips the person's chosen colour (#140) and the viewer's "Show custom name colours"
  switch. A chosen colour is the same for every viewer whatever their accent (#168: a turn
  away from the viewer's accent made three people's oranges three colours); only the
  hashed colours skip the accent band. Moved from CLAUDE.md
  (0.14 docs pass). A CHOSEN colour shows on every name label (neutral surfaces take
  `ref.chosenNamePaintOf`, `titlePaint` on `HollowListRow`/`ConversationRow`, `paint` on
  `PeerNameText`, `NameLine` for "Ada is sharing"); a paint read down to `.color` drops a
  gradient (`test/name_paint_guard_test.dart`, one-colour allowlist: rings, stream overlay).
  Trap (#149): a name inside a `SelectionArea` (every chat row) is composited, and a shader
  painted in the layer's space clamped to its LAST stop; `NameText` gives such a name its own
  `OffsetLayer` at its origin. The shader is set at LAYOUT from the paragraph's own line boxes
  (an ellipsized name ends on its last stop, a wrapped one spans its widest line), by
  re-setting the child paragraph's span after every rebuild (`test/widget/name_text_paint_test.dart`).
  A name on a selected row or chip goes through `namePaintOnSelected` (the accent-muted fill
  needs a lighter colour; there only, so a red stays red elsewhere). `shownNameColorProvider`
  collapses device ids and is empty for a blocked master: never re-check a block per site.
  `NameLine` (one name or `.several`) shortens the names first, never spills, and reads as one
  sentence to a screen reader; the typing line and "is speaking" use it.
- `HollowColorPicker` (#156) is the one free colour picker (saturation and brightness square, hue bar,
  hex field; keyboard and screen-reader sliders). It takes the drag from the first touch, so it works in
  a sheet or a scrolling page, but never a two-finger trackpad scroll: a recogniser that acts in `onDown`
  leaves `PointerDeviceKind.trackpad` out of `supportedDevices`, or a scroll that starts on it already
  changed something. Keyboard focus lands on the area, so the area carries its own label and value,
  not only the sliders inside. `onChanged` runs on every step: keep the value in memory, save on the
  person's Save. A hue alone stays `AccentHueSliderRow` (`onChangeEnd` saves).
- `HollowCheckbox` (0.14, Vitalik 11-14: our own component, Material `Checkbox` stays
  guarded) is ONLY for an agreement that gates one action (the shop's right-to-cancel box
  before Buy); the whole sentence is the target, `footer` holds the explaining links. A
  setting is still `HollowToggle`, a choice among a few is a row of `HollowChip`.
  `HollowTextLink(quiet: true)` is for a run of links that are not the point of the surface.
  Rules `HOLLOW_DESIGN_LANGUAGE.md` component table.
- A placeholder dialog is dismissed by its OWN route (`removeRoute`), never by popping the
  top route: another prompt may sit above it (the first-run link's "Connecting" placeholder
  ate the relay key prompt, #123).
- A first-run step a system back must not leave wraps its content in `PopScope(canPop:
  false)`, unconditionally, and closes itself with `Navigator.pop`, never `maybePop` (#123,
  `first_run_link_test`).
- Hover/dialog patterns: NEVER animate a color from `Colors.transparent` (it lerps via
  black; pass `backgroundColor: null`); hover never paints outside its control. Dialogs =
  `HollowDialog`/`HollowDialogSurface` on a flat scrim (NO blur), ghost Cancel + ONE
  filled, `.danger` ONLY for destructive, yes/no = `showHollowConfirm`, actions run
  INSIDE (`onConfirm`/`onSubmit`, never pop-then-await), errors via `friendlyError`;
  selection = chips. `feedback_hover_state_patterns`.
- A `HollowDialog` action row is `HollowDialogActionRow`: one line when everything fits, else
  every button full width in list order (leading first, primary last). Never a `Wrap` (it
  strands one button on a line of its own). `hollow_dialog_action_row_test`.
- `showHollowDialog` pads by `viewInsets`; NEVER add them inside a builder (double pad).
  `feedback_dialog_keyboard_insets`.
- A wrapper that comes and goes with a flag (`if (busy) child = PopScope(...)`) REMOUNTS the
  subtree: scroll resets, `autofocus` refires, an error on a lower field ends up out of view.
  Keep wrappers unconditional and vary their parameters (`HollowDialog`, fixed 2026-10-01,
  `hollow_dialog_busy_test`). A dialog that returns from `runDialogAction` WITHOUT popping
  (a validation miss) clears `actionRunning` itself, or its confirm spins forever.
  `feedback_dart_patterns`.
- Context menus = ONE surface, `showHollowMenu`, opened via `ContextMenuTarget`
  (`hollow_menu.dart`, both CI-guarded): a dialog route, NOT an OverlayEntry; anchor via
  `overlayPositionOf`; the builder's ref = `menuRef`; dismiss by route IDENTITY. A panel of
  controls between items is `HollowMenuCustom(child, alignToRows: true)`, so it starts and
  ends on the items' content edges; never pad it by hand (the share audio panel, both volume
  rows). The default stays off for widgets with their own inner layout (the reaction strip,
  the game search panel). `isChecked` also says "checked" to a screen reader (`_MenuRow`); a
  row without it says no state. `project_issue61_context_menus`.
- `HollowToast` from non-widget code passes `overlayState:`
  (`hollowNavigatorKey.currentState?.overlay`); `Overlay.of(navKey.currentContext)`
  throws; run teardown BEFORE the toast. `feedback_toast_from_nonwidget_overlaystate`.
- A toast never covers a `ToastKeepClear` box (the desktop call bar and the phone `MobileMinimisedCall` wrap themselves in one): it rises
  above any marked box it would overlap, once laid out, and stays put when nothing is in the way;
  a box under an opaque route (tickers off) does not count. Wrap any new floating control a toast
  could hide. Test `test/widget/toast_keep_clear_test.dart`.
- A route that shows one channel's content on top of its page (a viewer, a pins list, an archive
  page, an export) sits under `LeavesWithChannel(.over)`: the page leaves by its channel list when
  the channel hides, and a route above it never hears of that (#137). It removes its own route by
  identity and says nothing. `test/widget/nsfw_open_pages_test.dart`.
- A raw `OverlayEntry` host (emoji/sticker/GIF pickers) sits ABOVE every pushed route, so
  its dialogs render BEHIND it (#76): the host steps aside (`EmojiPickerBody.onModalFlow`
  -> `Offstage`). `feedback_overlay_entry_dialog_behind_host`.
- No raw `OverlayEntry` inside `SelectionArea`; use `showDialog` with
  `barrierColor: Colors.transparent`.
- Never construct `TextSelectionControls` in `build()` (identity churn = an app-wide
  selection-overlay crash); a raw-OverlayEntry teardown needs a `removed` guard.
  `feedback_textfield_overlay_selectioncontrols`.
- A picker cell (sticker, GIF, emote, emoji) previews on HOLD through `ExpressionPreviewTarget`
  (#159): a released hold never sends (the long press wins the arena and cancels the tap), the
  cell's actions sit under a KEPT preview on a phone and in the right-click menu on desktop, and
  the preview media go through the cell's own image paths. A new picker cell joins it, never a
  local long-press menu. Wiki `ui_message_bubbles` "Hold to preview".
- A raw host that takes keys (a kept preview) takes FOCUS and handles them in its own
  `Focus`, never through a `HardwareKeyboard` handler (Flutter runs every handler beside
  focus, so the edit box under it got the Escape too), and registers with
  `OverlayHosts.register(..., holdsKeys: true)`. A screen-level `HardwareKeyboard` handler
  (media viewer, call stage) returns false while `OverlayHosts.keysHeld`; a new one does the
  same. `expression_preview_test` "Escape on a kept preview does not also reach the focused
  widget", `media_viewer_test` "escape stays with a host that holds the keyboard".
- The message hover bar (`message_action_bar.dart`) sits inside its row's own top-right corner,
  as tall as the row allows (never over the row above or below; pinned to the list top when the
  row starts above it), and carries the shipped buttons in wide chats (recent reactions, Add
  reaction, Reply, Edit on our own messages, More; Vitalik Nov 29: never move Reply or Edit into
  More there); the side chat beside a call keeps Add reaction and More only. It lives in the Overlay, so it forwards a wheel AND a
  trackpad pan start to the list under it (#167): a new floating control over a scrolling list
  does the same, or the scroll stops dead over it. `test/widget/message_hover_test.dart`.
- Holding the middle mouse button scrolls a desktop list (`MiddleDragScroll`, #188): chat lists in
  `reversedChatList`, every other vertical list through `HollowScrollBehavior`. Hold only, never a
  click toggle (Linux pastes on a middle click); raw pointer events, never a recognizer, so
  selection keeps its arena. The innermost wrapper takes the press only when it can scroll
  vertically (`canScroll`): a short nested list, a multiline field or a sideways list leaves the
  hold to the page around it (`middle_drag_nested_test`). A new scrolling surface that opts out of the behaviour's scrollbars
  (`copyWith(scrollbars: false)`) wraps itself. Wiki `ui_chat_pane_shared`.
- A Unicode emoji drawn as a glyph in a box (reactions, picker cells, quick reactions,
  autocomplete) is `EmojiGlyph`, never a `Text` with a font size (#183): a line taller than its box
  is clipped by the paragraph, and each OS's emoji face places its picture differently
  (`kEmojiInkLift`). Wiki `ui_message_bubbles` ReactionBar.
- A person's name in a server voice room (rows, tiles, shares, menus) is `ref.serverName(serverId,
  master)`, the member list's resolution, watched (#184). Wiki `ui_channel_sidebar`.
- The chat scrollbar (`ChatScrollRail`) is sized from MEASURED row heights, never from the
  count of visible rows, and a thumb drag scrolls by pixels (#158: a narrow voice-room chat's
  thumb resized and the list flicked under a still pointer). Wiki `ui_chat_pane_shared`.
- People read "storage box" (then "box"), the code says storage node: names, keys and wire words keep `node`, no text a person sees does (`test/storage_box_words_test.dart`; Dec 25).
- No long-press tooltips on touch: a control must be understandable from its icon/label; tooltips are hover-only (Vitalik 11-18; `HollowTooltip` is hover-only, the theme's Material `TooltipThemeData` is `triggerMode: manual`; `ui_polish_0141_test` "no long-press tooltips on touch"). A tooltip whose text moves while it is read (a live readout) takes `HollowTooltip(live: true)`: the default closes on a new message and stays closed until the pointer leaves and returns. A readout of several values passes `content:` (rows only, design language 4.3a, never prose); controls in a floating bar sit under `HollowTooltipAnchor` so their tooltips clear the bar's edge.
- Work a control starts while it is held (a slider pausing mid-drag re-rendering the mic-test take)
  never swaps a row for a busy line or changes a height above or beside the control: the row under
  the pointer jumps and the page flickers on every pause (#203). Keep the row, show a slow job with
  a `delayed` spinner, and rebuild only what reads the job (a `ListenableBuilder`, never a page
  `setState`). `test/widget/mic_test_drag_steady_test.dart`.
- Per-item opacity: `AnimatedOpacity` (GPU-composited), never the `Opacity` widget.
- A card that returns `SizedBox.shrink()` once `!controller.isAnimating` must rebuild when its
  exit ends (a `dismissed` status listener): nothing else rebuilds it, so the faded card keeps
  its taps and its screen-reader label (both incoming-call cards did, 0.12.2).
  `mobile_call_surfaces_test` "the card leaves once the call stops ringing".

## Shell, window, scale, theme

- Avatar and chat picture corners are the person's choice (#186): read `hollow.avatarRadius(size)`,
  `pictureRadius(soft)`, `pictureInnerRadius(soft)`, `avatarDotInset(size)` and `avatarDisc(size, colour)`,
  never a raw stop (guard "corners follow the shape settings" in `design_language_guard_test`). The two
  choices are fields of `HollowTheme`, filled ONLY by `appThemeProvider`, which `app.dart` draws, so a
  dialog or sheet on the root navigator follows with no provider of its own. `themeInUseProvider` and
  `mediaThemeProvider` stay without them on purpose: a theme code, the theme samples and the stream overlay
  must not carry one viewer's shapes, and a new `HollowTheme` there would republish the overlay. A widget
  that builds its own `Theme` from `HollowThemeData` draws Soft. A new surface joins `test/helpers/corner_scene.dart`;
  `corner_shape_surfaces_test` pins Soft to what was drawn before the setting. Two shapes are capped on
  purpose: a picture of unknown size keeps Soft on Rounder (it may be a 20 px icon), and a folder tile's
  cells shrink on Rounder and Circle or the tile cuts their corners.
- Navigation shell: `layoutModeProvider` (a sync Notifier from `_bootstrap`, NEVER an
  AsyncNotifier-in-build, #58): Dock (default, `bottom_bar.dart`) / Classic (4-panel,
  never inherits Dock surfaces). Centre tabs = ONE via `setShellTab()` (CI-guarded);
  Settings = `openSettings()`, pages ONLY via `settings_kit.dart`; server settings ONLY
  via `openServerSettings(read, id)`, never the bare flag. A setting shows ONE short line
  (privacy consequences always in it); longer details go in the row's `info:` (the "i",
  `HollowInfoButton`), never a tooltip or a long press (guard: subtitles <= 120 chars;
  wiki `ui_user_settings` "The kit").
  `feedback_shell_centre_tabs_exclusive`, `feedback_settings_sections_dividers_explanations`.
- The optional places beside the servers (Archive, Conferences, Shop) come
  from ONE list, `sidebarItemsShown(hiddenSidebarItemsProvider, shopAvailable:, open:)`, in both the
  Classic rail and the dock; a new place joins `SidebarItem`. Hiding one never strands it: the
  Home menu lists every hidden place (`sidebarItemsHidden`), Home itself is never hideable, and the
  setting (Appearance > Places) is local to the device; a hidden place that is the open tab
  shows (with its mark) until you leave it (#141, `sidebar_items_test`). A removed place's saved
  key (`share`, Nov 2026) is dropped on load, never kept and written back as a newer build's
  name (`_kRetiredKeys`).
- First run: `HollowShell` builds NO shell until a real identity is on disk (`_shellOpen`: opened
  when `hasIdentity` says yes, or once Welcome's identity has loaded; NEVER for the first-run
  "Link a device" throwaway, whose every exit relaunches), so a fresh install meets Welcome on a
  bare canvas, never over a greeting for nobody or "Message store is not open" (the 0.14 iPad
  showed both). The bare canvas shows a delayed large spinner while launch work runs, none while
  Welcome or the link steps hold the screen. Welcome and the first-run link steps draw in
  `WelcomeFrame`: the whole screen on EVERY phone and tablet at any width or orientation
  (`WelcomeFrame.fullScreen` keys on the platform, never on width alone; at tablet width the steps
  stand as one centred 440 column; at phone width the actions sit at the foot and scroll with the
  body when they do not fit), the 440 card only on a desktop window wider than 600. Copy that
  names the device ("this phone") asks `WelcomeFrame.onPhone`, which reads the DISPLAY (interface
  zoom shrinks `MediaQuery`, a split-screen window can be phone-sized).
  `test/widget/tablet_first_run_test.dart`.
- Window chrome: `window_manager` + `setAsFrameless()`; `DesktopWindowFrame` ABOVE the
  Navigator: a 32px `WindowTitleBar`, or the Dock's header IS it (`WindowControls` float
  UNSCALED; macOS: `hollow/traffic_lights`). Fullscreen ONLY via `fullscreenProvider`
  (Windows = runner `hollow/window`; `setFullScreen` no-ops frameless; CI-guarded).
  A surface that fills the window in fullscreen changes at the window's resize (the provider
  flips there) with no transition, never a fade or a step before or after it (#170). On macOS
  and Linux the enter waits for that resize: a surface pushed or closed in the wait checks the
  lock and undoes an enter it no longer owns (`fullscreen_wait_test`).
  Dialogs NEVER enter the 44 px Dock header (`DialogChromeSlot` pads + shrinks
  `MediaQuery.size`). `feedback_annotation_window_management`.
- The window's outer 8px are pointer-DEAD (frameless resize border): controls hugging an
  edge never fire; inset by `kWindowEdgeDeadStrip`. Scrollbars = ONE app-wide gutter
  (`HollowScrollBehavior`), never a manual `Scrollbar` (double thumb).
  `feedback_window_edge_dead_strip`.
- A box that paints an image under a scrim stops the image short of the scrim's opaque edge
  (#182): an edge between physical pixels (restored windows, display scales) shows the image as a
  line; the phone's folding server header does the same (`banner_header_seam_test`,
  `mobile_server_page_test` "no banner row shows below the phone header").
- Interface scale = ONE root scaled viewport (`UiScale`, `app.dart`): window coords are
  NOT overlay coords, so anchor via `overlayAnchorOf`/`overlayPositionOf`, never a bare
  `localToGlobal`; `MediaQuery.size` is the SLOT; zoom SHRINKS the viewport. Chat text =
  `ChatTextScale`. A tablet's DEFAULT scale comes from its screen (computed once, from the first
  display) until the slider is moved (`autoUiScaleFor`, 0.14.1): compare against `uiScaleProvider.notifier.defaultScale`,
  never the literal 1.0, for "is this the default". `project_display_scaling`.
- Theme: 5 surfaces: `surface` = chrome BELOW the canvas, NEVER a card; `background`
  canvas, `elevated` cards/inputs, `overlay` floating + opaque, `hover`. `accentText` =
  accent TEXT (`accent` fills), `textTertiary` faded; 4.5:1 everywhere (CI).
- Any theme may be on screen (#156): a custom one is four picked colours through `deriveTheme`, light or
  dark, with panels of another hue. So a colour is a token or is judged against one, never "white on
  dark"; outside a widget read `themeInUseProvider` or `mediaThemeProvider`, never the mode or the hue;
  a cache keyed on theme colours is bounded and keyed on every surface it was judged on (a colour drag
  is a new theme per frame). Something drawn over a picture or video takes `hollow.overMedia`. Wiki
  `providers_event_settings` "Themes".
- A wallpaper wears ONE dim, painted by `WallpaperBackdrop` (`HollowHome` ABOVE the whole shell,
  plus the phone chat route); under it the canvas `background` is CLEAR (`overWallpaper`), so
  nested canvases never stack a darker dim (#144). A theme read ABOVE the backdrop is opaque: read
  it in the widget's own context. A wrapper above the shell keeps one shape in every state (a
  changed ancestor remounts the shell and restarts the node). Never dim a pane yourself; a colour that must be SOLID (an ink
  on a fill, a ring, a casing) is `opaqueBackground`. A pushed page or sheet with no picture
  behind it keeps the opaque theme. `wallpaper_dim_test`, `wallpaper_shell_test`, wiki
  `ui_shell_layout`.
- Accessibility iron rules: PURPOSE labels on icon-only controls; focus rides
  `HollowFocusRing` (both CI-guarded); reduce motion ONLY via `ReduceMotionController` +
  `hollowMobileRoute()`; StatusDot = SHAPE (`filled:`); never `dart format` mid-edit.
  `project_accessibility_*`.

## Lists, chat, selection

- A peer id on screen ALWAYS keeps its ending (every id starts "12D3KooW", the ending is
  what people compare): `shortPeerLabel` ("12D3…" + last 10) for name fallbacks and
  compact rows, `PeerIdText` (fits the width, start capped at 4, the rest to the ending)
  for a full id, `PeerNameText` for a name slot whose fallback is an id; never widen a
  slot to show more, put the room into the ending (Vitalik 10-19). Copy copies the whole
  id. `lib/src/core/peer_id_label.dart`, `test/peer_id_label_test.dart`.
- List rows with per-item loaded state need `ValueKey(item id)` + a `didUpdateWidget`
  reload; else Flutter re-parents State across different conversations.
  `feedback_listview_state_reuse_keys`.
- Chat lists are `reverse: true` via the shared `reversedChatList()`: newest = index 0,
  bottom-pinned, instant post-frame `jumpTo(0,0)` ONLY, scrolled-up reading FREEZES the
  display, `findChildIndexCallback` mandatory (CI-guarded) and it answers a row's OWN id
  only: two live rows naming one index kill the list, in release too
  (`ui_chat_pane_shared` "One live row per index"). Extend the shared module,
  never copy it. `feedback_reverse_chat_lists`.
- A second section in a chat list (the channel peek, T5) composes through a PURE filter
  (`withPeekedRows` / `peekDisplayRows`), never `_displayMessages`' own side effects (its
  freeze cut and `_albums`); anything added or cut at the near end of the list re-anchors
  the row on screen before the frame (`ChannelPager.holdPlace` / `_restore`), and its rows
  count as seen in `unreadDividerIndex` or the "New" line lands on them.
- Never wrap `SelectionArea` AROUND a scrolling message list: under `UiScale` the
  selection delegate mis-locates the drag edge, so clicks jump the viewport and
  autoscroll never stops (#35). Scope to ROWS via `selectionMustBeScopedToRows()`.
  `feedback_selection_area_scaled_viewport`.
- Media = ONE viewer route (`media_viewer_route.dart`): hosts act via `MediaViewerScope`
  captured at OPEN; the viewer OWNS the video transport; a fullscreen it entered is left
  on leave (Escape FIRST). Pinch focal = position+pan: keep `media_zoom_view.dart`'s
  re-anchor. `feedback_interactiveviewer_trackpad_focal_pan`.
- Unread counts compare MILLISECOND timestamps only (never rowid/order_us; seen comes
  from a ms-sorted `.last`); `recomputeServerUnread` gated on `newMessageCount > 0`. The
  floor = MAX(seen row, sibling `seen_ts:`, own newest) in SQL; read state crosses
  devices via `ReadMarkers` (live + on sibling verify), applied ONLY through
  `apply_remote_read_marker` (never `markSeen` = ping-pong); own posts carry `is_own`.
  `feedback_unread_ghost_ms_seen`, `project_issue80_read_state_sync`.

## Providers and state

- NEVER pass `WidgetRef ref` as a constructor parameter: use `ConsumerWidget` /
  `ConsumerStatefulWidget` (a passed `ref` causes cascade rebuilds). Moved from CLAUDE.md.
- A `Stack` wrapping a `HollowAvatar` passes `clipBehavior: Clip.none`, or it eats the avatar
  frame (which then LOOKS painted behind the avatar). `feedback_badge_stack_clips_avatar_frame`
  (pointer moved from CLAUDE.md).
- A surface that would say "offline" reads `linkDownProvider`: a relay refusal reads "Refused
  by this relay" and opens the refusal dialog, never "offline" (874767c6).
- A chat empty state claims where a channel starts only after the coverage read answered
  (`channelHistoryCoverageProvider`): "Older messages were cleared from this device.", "Older
  messages aren't on this device yet.", no line for a window or a reason this build does not
  know, else "This is the beginning of the channel." (AR-39). The Archive's viewers and export
  dialog read the same coverage (one `HistoryNoticeRow`; this device's copy never says older
  messages are absent, since older rows can be listed under it); an imported archive's
  statement is always worded as the archive's claim, never this device's knowledge
  (`archive_history_banner.dart`).
- Desktop's channel-topic subscribe listener microtask-defers past the server-switch
  selection batch (the channel is written BEFORE the server); subscribes ALWAYS go through
  `subscribeChannelTopics()`. Moved from CLAUDE.md (`feedback_channel_topic_subscriptions`).
  A subscribe only pulls the opened channel's relay ring: the node keeps every server room
  unfiltered (0.14.1), so a list built from stored rows (the Archive) holds unopened
  channels too. Never reintroduce a topic filter (`couplings_gotchas`).
- Server switching batches the 4 selection providers atomically in ONE synchronous
  block; canonical `server_strip.dart:_selectServer`. Wiki `couplings_gotchas`.
- Split view's right pane (its list and chat, never the left pane) overrides
  `selectedServer/Channel/PeerProvider` in a nested `ProviderScope`. A widget inside a message
  goes by the message's own server, passed down, never a selection (still open:
  `video_message_bubble.dart` reads the selection for a vaulted video, right in both panes only
  because each reads its own). A root-only provider read there (one shared state for both panes, like
  `unreadMarkerProvider`) must never `ref.watch`/`ref.listen` those three: Riverpod asserts in
  DEBUG. Subscribe on `ref.container` and close in `ref.onDispose`; `dependencies:` would
  split it into one instance per pane. Test: `unread_marker_test.dart` split scope group.
- Channel layout = ONE write path, ONE read shape: writes via
  `ChannelLayoutNotifier.mutate` ONLY (never `updateChannelLayout`); channel LISTS render
  `effectiveLayoutFrom`, never the stored layout, and a list that leaves channels out and
  offers edits goes through `shownLayout` (places in the FULL layout). Both CI-guarded.
  `feedback_one_mutation_path_per_state`.
- A route (dialog, card, menu) is built ABOVE a split's panes: its `ref` reads the app's
  selection and it does not know its pane. One that can open a conversation carries a
  `SplitPane` from the context it was opened at; from the right pane, what must reach the
  app's own selection goes through `splitViewProvider.notifier`. Wiki `ui_shell_layout`.
- `channelListProvider` / `channelLayoutProvider` are the server ON SCREEN's, never "this
  `serverId`'s". Code that is handed a `serverId` reads `serverChannelsProvider(id)` or
  `channelInfoProvider`, or sits in `ForeignServerSettingsScope` (which carries `visibleChannelsProvider` too: a provider
  derived from an overridden one needs an override of its own); a write through them for
  another server is refused (`mutate`). Split view once published one server's categories
  to another's members this way. Wiki `ui_channel_sidebar`, "Whose layout an edit writes".
- CRDT property changes: optimistic UI update BEFORE the fire-and-forget FFI, and NEVER a
  read-back right after the write returns (set_* only queues; the read sees the PREVIOUS
  value; seed the cache via `applyLocalWrite`). `feedback_crdt_optimistic_update`,
  `feedback_crdt_read_after_write_race`.
- Channel visibility/posting UI reactivity: `_refreshServerState` reloads
  `channelListProvider` + invalidates `serverChannelsProvider(id)` on a retry ramp; the
  mobile chat route calls `loadForServer` on open. NEVER `ref.invalidate` in `initState`.
  `feedback_channel_visibility_posting_ui_reactivity`.
- Connection indicators read `overallConnectionProvider` ONLY (both user bars via
  `connectionVisual()`): never node status (green with no internet), never who ELSE is
  online; sync may refine "Online", never contradict it. Header `Offline` = OUR link
  down. `feedback_genuine_connection_status`.
- User actions visibly succeed, fail, or show busy: mutating wrappers RETHROW; call sites
  await + toast the failure (a bare call = zone crash); slow FFI behind a button =
  `_busy` + spinner; the success toast only AFTER the await.
  `feedback_ux_feedback_sweep_2026_07`.
- Profiles/avatars: profiles load light (`getAllProfilesLight()`, no blobs);
  `HollowAvatar` self-fetches, never pass `imageBytes:`; banners via `bannerProvider`; a
  reload MUST reuse the SAME `Uint8List` when unchanged (`reuseIfUnchanged`).
  `feedback_lazy_avatar_pattern`, `feedback_reload_unchanged_bytes_identity`.
- Event streaming: Rust->Dart `StreamSink`: `watch_network_events()` feeds
  `EventStreamNotifier`.
- A block takes the person off every surface at once (Apple 1.2): a surface that shows a
  person's words, reactions, typing, pins, search hits, requests or a way to call them asks
  `peerBlockedProvider(id)` (device ids collapse inside); the DM header keeps back, name and
  profile only, and the desktop profile panel drops its bell. Member lists keep them (decided
  10-19), but their profile card (every density, one `ProfileIdentityColumn`) says "Blocked"
  with Unblock as its primary, no presence, status, Message or Add friend; counts of their
  things (the header pin count, `shownPinCountProvider`) skip them too. A sibling's block lands through
  `BlockedUsersNotifier.load`, so react to the provider, never to the `block()` call.
  `test/widget/block_reach_test.dart`; real-app journeys `fleet/block_reach_desktop.json`
  (macOS a=t,b=u) and `fleet/block_reach_mobile.json` (a=ios:t,b=u), fresh identities each run.
- A way to call someone shows only for an accepted FRIEND: the node drops a call invite from
  anyone else, so a stranger's "Start a call" would ring nothing.
- Temp nicknames live in relay RAM; the node re-claims a held one on every reconnect and before the relay's 10 minutes run out, so the UI keeps it across `RelayDisconnected`.

## Input and shortcuts

- The macOS and Linux engines show a key to the framework BEFORE the IME, so an
  `onKeyEvent` that takes Enter, Escape or an arrow in a text field asks
  `keyBelongsToIme(event, controller.value)` first (`components/ime_keys.dart`: macOS
  and Linux only, a composing range not collapsed; suggestion overlays pass
  `withTab: true`), or a Japanese confirm sends the half-composed text. With macOS
  Live Conversion (on by default) the converted 日本語 is still marked text with the
  candidate list open, so the first Enter only confirms there too. A handler ABOVE
  the field (the Settings place's Escape) asks `keyBelongsToFocusedIme(event)`. Windows
  is left out on purpose (IME keys arrive as VK_PROCESSKEY, so an Enter it shows over a
  range is a stale range that must still send), phones too (Gboard composes every word).
  A composer whose Enter sends passes `ChatComposerRow(enterSends: true)` so its field
  declares `enterSubmitsAction` and an Enter the IME hands back (Korean, Vietnamese)
  reaches `runPlatformEnter`; a range still open at that point is kept as text and
  NOTHING is sent (macOS `insertNewline:` commits without telling the framework). The
  mobile shell's composer keeps its newline key. `onSubmitted` fields are safe as is.
  `test/widget/ime_enter_test.dart` (incl. a per-handler source scan with a
  no-text-field allowlist), `settings_escape_test.dart`, fleet `ime_enter_desktop.json`.
- A text field inside a `SelectionArea` (the message edit box in its row's) threw on every
  Up/Down: SelectableRegion overrides the vertical caret move and casts the field's action
  to the wrong intent type (Flutter 3.47). `HollowTextField` wraps itself in a nearer
  override (`_FieldVerticalMove`) that hands the move back to the field; another field
  type inside a SelectionArea needs the same. `test/widget/field_in_selection_area_test.dart`.
- Every Hollow input draws `HollowCaret` (as tall as the glyphs, a gap after the last
  one) through `HollowCaretScope`: on macOS AND iOS the field alone sees Linux/Fuchsia,
  because Material shifts an Apple caret 2 px into the last glyph with no parameter to
  undo it (Vitalik judged the iOS fix better too, 10-19). Raw `TextField`s are banned
  for visible inputs; `test/widget/hollow_caret_test.dart`.
- Composer paste (#142, `chat/clipboard_paste.dart`): Cmd+V on macOS and iPad, Ctrl+V
  elsewhere (`isPasteChord`). Copied FILES (Explorer, ShareX "Copy file to clipboard" = CF_HDROP
  only, Finder, Nautilus) are the WHOLE paste: staged as themselves, any type, all of them,
  under their own names; the text beside them (Finder's file name, Nautilus's path) and the
  image bytes (Finder's ICON, also for a folder) are never pasted. Folders are left out with a
  toast ("Folders can't be sent"). Only with no file listed are image bytes read (PNG first;
  ShareX "Copy image" = CF_DIB + registered "PNG"; a bare DIB is offered as PNG by
  super_native), and the text still lands. Windows decides during the key event
  (`ClipboardSnapshot.hasFiles`, #101); elsewhere the composer takes the key and ONE read
  decides, pasting the text itself. `planPaste` is the pure decision
  (`test/clipboard_paste_test.dart`, composer `test/widget/snapshot_paste_test.dart`). A
  clipboard read that never starts answers null and one that stalls gives up after 15 s
  (`readClipboardFile`). Pasted image bytes go to the data root's temp through `AtRest.write`
  (sealed, emptied at launch), and the paste path never stats a file on the UI thread.
  iOS and macOS read the pasteboard through `packages/hollow_apple_clipboard` (Swift package;
  `usesAppleClipboard`, never `SystemClipboard` there) ITEM BY ITEM: several copied photos
  paste as several files, up to the album cap (past it "You can attach up to 10 files at a
  time"), each named `clipboard_<ms>[_N]`. `appleImageReads` picks each item's type: iOS never
  reads a photo as PNG (UIKit's PNG of a 12 MP photo is ~20 MB, a 24 MP one is past the send
  limit): GIF/WebP as they are, a PNG with no JPEG/HEIC beside it (screenshot) as PNG, a
  UIImage encoded natively (JPEG 0.9, PNG only when a pixel is not opaque), HEIC converted to
  JPEG, all drawn upright with no metadata, off the main thread; macOS keeps PNG first and
  never converts. Past the send limit = `fileTooLargeNotice` (the size, never the bytes,
  crosses to Dart). iOS Files app copies list File Provider paths our sandbox cannot open:
  those give way to the image beside them (`unopenedFilesGiveWay`); a paste that stages
  nothing always says why ("The copied file can't be opened", "The copied image can't be
  pasted"). Mock-channel tests `test/apple_clipboard_paste_test.dart`; the native side on a
  Simulator in `integration_test/apple_clipboard_test.dart` (debug-only `debugSet*` methods
  put photos there as other apps do).
- Touch composer menu (`ChatComposerRow.onPasteFiles` -> `composerContextMenu`): Flutter's
  menu offers Paste only for TEXT, so an image alone on the iPhone pasteboard had no Paste
  (Dec 19). On iOS the menu probes the pasteboard by type only (`AppleClipboard.probe`:
  `contains(pasteboardTypes:)`/`hasImages`, no paste prompt) and adds or takes over Paste to
  run the composer paste; Android keeps Flutter's menu. A `HollowTextField` with a
  `contextMenuBuilder` switches to `materialTextSelectionHandleControls` (full controls draw
  their own toolbar and ignore the builder). The composer passes `autofillHints: null`:
  Flutter's default empty list still registers the field with iOS AutoFill, which showed an
  empty band over the keyboard while the field was empty, word suggestions off.
  `test/widget/composer_image_paste_test.dart`, `integration_test/apple_clipboard_test.dart`
  (Simulator only: it writes the pasteboard).
- AltGr = Ctrl+Alt on Windows: a hand-rolled `isControlPressed` needs
  `&& !isAltPressed` (else AZERTY @/€ are swallowed); `SingleActivator` is immune.
  `feedback_altgr_ctrl_alt_shortcuts`.
- App shortcuts are REBINDABLE: no hardcoded key checks; match `appShortcutsProvider` via
  `matchesEvent`; the shell handler no-ops during keybind capture.
  `project_rebindable_shortcuts`.

## Frame budget

- A running `Ticker` requests a frame EVERY VSYNC even when idle: never a clock or a
  constantly restarted `AnimationController`; decorative motion = `Timer` +
  `GatedNotifier`. `feedback_ticker_is_a_frame_request`.
- Perf sentinels: `[SENTINEL]`, `timedChannelCall`, `FrameCensus`, `FrameScheduleProbe`
  (release too), `scripts/perf_*.ps1`. `RssWatch` logs resident memory at start and each
  time it climbs 64 MB past its last mark (`[SENTINEL] rss ...`), so a leak report's log
  carries its own curve (#176). Leak soaks: the fleet probe's `mem` op (RSS + Dart heap
  after a GC + top classes + per-leg transceivers) and `voice_pref` (wiki `fleet_probe`).
- A URL our code did not build (chat text, link cards, news and status feeds, game cards,
  shop, Twitch) opens ONLY via `openUntrustedUrl` (`core/services/untrusted_link.dart`):
  https (http where real links need it), `hollow://` handled in-app by `DeepLinkService`,
  everything else refused; a link card's domain is derived from its url, never the wire
  field. Never `launchUrl` on someone else's string (Windows = ShellExecute). HOL-SEC-146.
- Markdown from a feed renders with an `imageBuilder` that fetches nothing (news posts).
- A secret the user copies (recovery phrase, redeem codes) goes through `SecretClipboard`
  (sensitive flag, local-only, cleared after 60 s); a screen showing the phrase wraps
  `SecretScreen` (Android FLAG_SECURE, iOS cover). HOL-SEC-158.
- A typed password or PIN in Settings goes through `withTypedSecret` (duress check, ends
  the session like a duress unlock); a new PIN needs 6 digits, a backup passphrase 12
  characters. HOL-SEC-157, -159.
