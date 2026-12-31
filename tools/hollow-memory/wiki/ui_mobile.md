# Mobile UI — Shell, Chat Route, and Actions

Covers all mobile-specific UI: the shell layout, chat route, message actions bottom sheet, and navigation. All files under `lib/src/ui/mobile/`.

---

## MobileShell

**File:** `lib/src/ui/mobile/mobile_shell.dart`
**Class:** `MobileShell extends ConsumerStatefulWidget` (stateful since 2026-06: registers push-notification tap handlers)
**Purpose:** the phone layout (four tabs and the centre add button), used instead of desktop HollowShell below 600px and at every width on Android and iOS.

### Push-tap navigation registration
`initState` (mobile platforms only) registers `PushNotificationService.registerOpenChatHandler(_openChatFromPush)` and `registerOpenChannelHandler(...)`. `_openChatFromPush(peerId)`: no-op if `selectedPeerProvider` already == peerId; else set selectedPeer, null selectedServer, `markDmSeen`, push `MobileChatRoute(peerId)` via rootNavigator, clear selection in `.then()` — identical to the in-app banner pattern. Taps that arrive BEFORE the shell mounts (cold start) are buffered inside PushNotificationService and delivered on registration.

### Tabs (#154, 0.14.3)

The tab body is a `Stack` with one `Offstage` per tab (`_tabs`, a `MobileTab` -> widget map): switching is instant, and every tab stays mounted so its scroll and state survive the switch.

| `MobileTab` | Bar slot | Tab | Widget | Icon |
|-------------|----------|-----|--------|------|
| `chats` | 0 | Chats | `MobileChatsTab` | `LucideIcons.messageCircle` |
| `servers` | 1 | Servers | `MobileServersTab` | `LucideIcons.layoutGrid` |
| (none) | 2 | + (Add a server) | `_AddButton` | `LucideIcons.plus` |
| `friends` | 3 | Friends | `MobileFriendsTab` | `LucideIcons.users` |
| `settings` | 4 | Settings | `MobileSettingsTab` | `LucideIcons.settings` |

Tab state: `mobileTabProvider` (`StateProvider<MobileTab>`, default `MobileTab.chats`) in `lib/src/ui/shell/mobile_nav.dart`; `MobileTab.slot` skips the centre +. **Named, never an int:** before #154 the desktop shell's channel sidebar wrote `= 1` meaning "the chat tab" of a layout long gone, which by then opened Friends; the enum makes a bare index a compile error. Those two writes (`hollow_shell.dart` `onPeerSelected` / `onChannelSelected`) now go to Chats and Servers. Archive is no tab since #154: the Chats header opens it as a page (`MobileArchivePage` below). The legacy `MobileNav` widget (Home/Chat/Members/Settings, no callers) is deleted.

### MobileNavBar
**File:** `lib/src/ui/mobile/mobile_nav_bar.dart`
Bottom bar (56px): Chats, Servers, the centre `_AddButton`, Friends, Settings. Uses `LayoutBuilder` + `Stack` for the active-tab bar.
- **Active-tab bar (2026-09-24, Vitalik's pick over accent-only and the old radial glow):** a 32 x 2 px accent bar on the bar's top edge above the active tab, sliding by `AnimatedPositioned` (`HollowDurations.normal`, `HollowCurves.subtle`, zero under reduce motion), so the active tab reads by POSITION as well as colour. Placed by `MobileTab.slot`. Icons 24; the label keeps one weight whether active or not (a bold active label reflowed).
- **Badges (#154):** Chats = DM unread (`dmUnreadBadgeProvider`, the dock's Home count: a muted DM adds nothing). Servers = `mobileServersBadgeProvider`: channel mentions across listed servers (red `@N`), else their unread posts; a muted server and an age-hidden one add nothing. Channel mention rows live in Chats (under Mentions) but count on Servers, where the channel is. Friends = pending incoming requests. The screen-reader label composes tab, count and noun ("Servers, 2 mentions").
- **Center "+" button** (`_AddButton`): 40×40 accent-filled rounded container with plus icon, no shadow (the accent glow went with the tab glow). Semantics "Add a server". Opens `showMobileAddServer` (`tabs/mobile_servers_tab.dart`): it switches to the Servers tab, where the new server arrives (servers left Chats), then opens `showCreateServerDialog` (`dialogs/create_server_dialog.dart`), the desktop "Add a server" dialog, whose two halves ("Join a server" / "Start your own") stack on a phone. Join refuses text that is not an invite link or a 32-hex server id (`isServerIdShape`), inline: "That isn't an invite link or server ID. Check what you pasted." Passed via `onAdd` callback from `MobileShell`. The phone's own `NewConversationDialog` is deleted (2026-09-25). It is the Servers tab's only add: that tab's header carries none. Home's "Add a server" and the Servers empty state call the same `showMobileAddServer`, and a confirmed `hollow://` server invite sets `MobileTab.servers` too (`DeepLinkService._confirmJoinServer`, `test/widget/deep_link_lock_test.dart`).

### Background Image Layer
`MobileShell` sits under `HollowHome`'s `WallpaperBackdrop` (its own wrap adds nothing there) and
`MobileChatRoute` (a pushed route that fully covers the shell) wraps its scaffold in one: the picture, ONE dim from Appearance > Darken
(`HollowTheme.wallpaperDim`, 0.62 to 0.92), and `HollowTheme.overWallpaper` for the subtree (clear
canvas, translucent chrome and raised). Any other pushed page that should show the wallpaper wraps
itself the same way; one that does not keeps the opaque canvas. Rules and the #144 history: wiki
`ui_shell_layout` "Theme over a wallpaper".

### The minimised call (was the floating pills)
`MobileMinimisedCall()` is always DOCKED in its page's own column, never floated over it (#154 review M1: floating above the nav bar it covered the last list rows and the status strip with its close): in `MobileShell` between the tab body and `SystemStatusBanner`/`ClockSkewBanner` (so on every tab), at the foot of a server page, and under the header in `MobileChatRoute`. Test `mobile_shell_test` "a minimised call docks above the status strip on every tab". Call routes are pushed on top and cover it. **CRITICAL:** never in the `app.dart` builder: that layer is above the navigator and no route can cover it. Only the incoming screen lives there. See wiki `ui_call_surfaces` (Phone).

### The connection indicator (2026-10-07, resumable sessions wave 2)
**File:** `lib/src/ui/mobile/mobile_connection_indicator.dart`. The phone had no app-wide link state (desktop has the user bar); Vitalik asked for one on ALL screens. A small `overlay` card (hairline, `radiusMd`, float shadow) centred 8 px under the status bar, over the content with no layout shift: spinner + "Connecting…" (first connect) or "Reconnecting…" (session held), wifi-off + "No connection" (offline, or a node that failed). Words and colours come from `OverallConnection.label` / `connectionVisual()`, so phone and desktop say the same thing.
- **Refused (0.14):** while the relay refuses our login (`relayLoginDenialProvider`), the indicator and every "offline" surface (user bar, member list, home rail, conference dashboard, friends) say "Refused by this relay" (`linkDownProvider`), and a tap opens `RelayDeniedDialog` (wiki `ui_dialogs`). A refused server's chat shows `RelayDeniedNotice` in place of the composer; its voice room does not open, and a phone stays out of it.
- **Access key full (#153):** while the relay refuses our access key because all its device seats are taken (`OverallConnection.keyFull`), the indicator, the user bar and the phone's bottom bar say "Access key full" (key icon on the phone), never "No connection"; a tap opens `AccessKeyFullDialog` (`dialogs/access_key_full_dialog.dart`: what it means, ask the relay's owner for a key of your own or close Hollow on another device that uses it, and "Enter another key", which opens the key prompt with Cancel (`showLicenseKeyDialog(cancellable: true, onKey:)`); the new key is saved and the node restarted INSIDE the prompt (`enterAnotherAccessKey`: Connect loads, a failure shows in the prompt with the typed key kept, it closes only on success)). It shows through Invisible, like a refusal. Tests: `test/widget/access_key_full_test.dart`.
- **Host:** `MobileConnectionIndicatorHost` in the `MobileShell` stack inserts ONE entry into the ROOT overlay; the Navigator re-stacks foreign entries above each route it pushes (#76), so pages, dialogs, sheets, settings, archive viewers and the voice room all sit under it without opting in. Registered with `OverlayHosts`: `setLocked(true)` removes it before the cover is pushed, the unlock re-inserts it (post-frame). Below the `app.dart` builder, so the full-screen incoming call covers it by z-order (and it also goes silent while a call rings in, for screen readers).
- **Timing:** speaks only after `kConnectionIndicatorDelay` (1.5 s) down with the app on screen; `hidden`/`paused`/`detached` reset the count and drop it at once (no frames are drawn away, so an exit would play on the return); the count restarts at the return, so a normal resume never flashes it. Leaves the moment the link is back (100 ms exit).
- **Steps aside** over `ConnectionIndicatorCover` (the DM call screen and the fullscreen share wrap themselves): those show their own link state, and a call rides peer to peer through a relay outage. The cover counts only while its route is on stage (`TickerMode`), so a page pushed above the call shows the indicator again.
- `IgnorePointer` (never takes a tap), a live region (`Semantics(liveRegion:)`), text scale honoured (one line, ellipsis), reduce motion = no fade or drop. Tests: `test/widget/mobile_connection_indicator_test.dart` (25). `pumpHollowMobile` starts tests CONNECTED (`TestRelayStatus`), or the indicator's spinner never lets the shell settle.

### MobileChatsTab: the phone's Home (2026-09-24)
**File:** `lib/src/ui/mobile/tabs/mobile_chats_tab.dart`

The desktop Home inbox on a phone. Servers left it for the Servers tab in #154 (0.14.3); channels that mention you stay here, under Mentions. Wiki `ui_home_dashboard` has the shared pieces.
- **Title row:** `HomeGreeting(shedName: true)` (the desktop greeting; when the whole line would not fit beside the actions it drops the name, "Good evening", never cutting the greeting itself; desktop keeps the full line), then 44 px icon actions: Conferences, Archive (`LucideIcons.archive`, opens the Archive page via `openMobileArchive`) and New message (`LucideIcons.squarePen`, only once there is a friend; `showNewMessageDialog` with the phone's `onOpen` / `onAddFriend`). New message is an icon, not a filled button, because the nav bar's centre + already carries the accent.
- **One `CustomScrollView`:** the first-run line, a search field (`Search conversations`, once there is any DM or mention), `HomeAttention` and `HomeSetupChecklist` with `_MobileHomeActions` (touch layout; no update row, the stores update phones; add friend = `showMobileAddFriendSheet`, add server = `showCreateServerDialog`, profile = `openMobileProfileSettings`), the `HomeFilters` chips, then the list.
- **All:** Saved messages pinned first, then DMs ranked unread first, then newest, then by name. **Unread:** the hot DMs. **Mentions:** one `ConversationRow` per channel that mentioned us; a tap goes through `openMobileChannel` (`mobile/server/mobile_server_navigation.dart`), which leaves the stack as [shell, server page, channel] so Back lands on that server's channel list. Mention rows are not repeated in All, and they count on the Servers nav badge, not Chats. Empty: `homeNothingToShow` with the desktop line ("Add a friend and your chats with them land here.").
- **Names follow local nicknames:** the shared `home_inbox.dart` rows `ref.watch(localNicknameProvider)` (`displayNameFor` reads the nickname cache), so a rename shows at once here and on desktop Home.
- **Rows:** DMs, Saved messages and mentions are `ConversationRow(touch: true)` with 48 px leading, full-bleed, long press = the DM sheet. No server rows and no channel tree here any more (the accordion, `_ServerRow`, `_ChannelList` and the server sheet left in #154; the server page and its channel list live in `mobile/server/`).
- **Active Now** (2026-09-24): above the chips, only while a voice room has people in it: a `HollowSectionHeader` + up to two `HomeVoiceRoomTile(touch: true, onOpen:)` (then "and N more rooms"), from `homeVoiceRooms(ref)`; Join goes through `openMobileVoiceChannel` (leave-your-call toast, `confirmVoiceRoomSwitch` which asks only while you are in a room with others, chat + voice routes). News and Relay are NOT here: rendered at the end of the list and rejected by Vitalik ("takes so much space"); they close mobile Settings instead.
- `AmbientBackground` still wraps the tab (draws nothing unless the Ambient opt-in is on). The old teal "Hollow" wordmark and `_HeaderShimmerLine` are gone.

### MobileServersTab (#154, 0.14.3)
**File:** `lib/src/ui/mobile/tabs/mobile_servers_tab.dart`

The phone's server list, a tab of its own (Vitalik, Nov 21). Header: the "Servers" heading only, as tall as the Chats header's touch actions so the title stays put across tabs; no + (the nav bar's centre + adds a server).
- **Order = the dock** (`serverStripLayoutProvider`, never ranked by unread), built by the pure `mobileServersEntries(layout:, listed:, pending:)` (`server/mobile_server_order.dart`, which the switcher sheet's `mobileServerOrder` reads too, so the two orders are one; `listed` = `mobileListedServers`, never an age-hidden server): a folder is a dense `HollowSectionHeader` (its name as typed) over its servers, and a `HollowDivider` ends a folder's group before servers in no folder; parked joins sit where the dock has their tile. Servers the layout has not caught up with follow by name (as the switcher sheet orders them), then parked joins it lacks. A folder with nothing listed draws nothing.
- **Only listed servers show:** `serverListProvider` minus `serverAgeHiddenProvider` (belt and braces over Rust's own filter), so an age-hidden server never shows or counts.
- **Row** (`_ServerRow`, `ConversationRow` touch metrics): `ServerAvatar` 48, `ServerNameText` (NSFW badge), one line under it from `mobileServerSubline` (the switcher sheet's line: "Muted", "N in <room>" with a success `volume2` icon while a voice room has people, else "N members"), then `AwaitingSetupBadge` while admitted-not-set-up, then `HollowCountBadge` (mention `@N` beats unread). Muted = name and line in `textTertiary`, no count, as on the dock. Tap = `openMobileServer`, long press = `showMobileServerSheet` (both builder B's, `mobile/server/`). Rows keyed by server id.
- **States:** still reading = nothing (never "none yet"); a failed read = "Your servers didn't load" + Try again (`loadFromDb`); none = `HollowEmptyState` "No servers yet" with one ghost action "Add a server"; held by the phone's age hold = `AgeHoldNotice` ("Age-restricted servers appear once Hollow connects.") instead of the empty state, or under the list.
- Tests: `test/widget/mobile_servers_tab_test.dart` (fixture `test/helpers/mobile_servers_fixture.dart`), renders `test/screenshots/nav154_shell_screenshot_test.dart`.

### Pending Join Row (pending joins rung 1, 2026-08-29)
**File:** `lib/src/ui/mobile/tabs/mobile_servers_tab.dart` (`_PendingJoinRow`, on the Chats tab until #154), `lib/src/ui/components/pending_join_ui.dart` (`showPendingJoinSheet`, shared with desktop's menu)

A join into a server whose members were all offline PARKS instead of failing (Rust persists the request, answers it whenever a member returns, which can be days). Each entry in `pendingJoinsProvider` becomes a `_PendingJoinRow` on the Servers tab, where the dock layout puts its tile (a `PendingStripItem`), so it never sinks out of sight.

Row visual: greyed on purpose (`hollow.textTertiary` icon + text) — not a conversation, nothing to open. 48px icon box (`hollow.elevated`) with `LucideIcons.clock` (pending) or `LucideIcons.ban` (rejected), title (`pendingJoinTitle`) + subtitle (`pendingJoinSubtitle`, the reason text when rejected). No spinner — the wait is for another person to open their app.

Tap AND long-press both open `showPendingJoinSheet()`, the mobile bottom-sheet idiom, built from the SAME action helpers as desktop's `showPendingJoinMenu` (`pending_join_ui.dart`): "Request again" (rejected only), "Copy invite link", "Discard request"/"Remove". A tile that did nothing on tap would read as broken, same reasoning as the desktop tile's click-and-right-click.

### Server page (#154, 0.14.3)
**Files:** `lib/src/ui/mobile/server/` (`mobile_server_route.dart` page + header, `mobile_server_channels.dart` list, `mobile_server_switcher.dart` switcher + the server line, `mobile_server_order.dart` the one dock order, `mobile_server_sheet.dart` server actions, `mobile_server_navigation.dart` every way in)

A server opened on the phone is its own full-screen page (`MobileServerRoute`, `RouteSettings(name: kMobileServerRouteName, arguments: serverId)`), opened only through `openMobileServer` (Servers tab tap). From another server's page (the switcher) it REPLACES that page (`pushReplacement`, instant), never stacks.
- **Header** = a pinned `SliverPersistentHeader` (`kMobileServerHeaderKey`). With a banner (`serverBannerProvider`, loaded on demand) it opens at `top + kMobileServerBannerHeight` (156): the art (`AnimatedGifImage`, still under Reduce motion), a dark top scrim for the status bar, the desktop's bottom-up scrim into the canvas, back (`arrowLeft`, as on every phone page) / Invite / More as `HollowIconButton(onMedia: true)` (the round dark scrim; the row's edge padding grows to `sm` there so a circle keeps 8 px from the screen edge), and the big name row (avatar 44 with a canvas ring, `ServerNameText` heading + chevron, "N online · M members" tabular). As the list scrolls it folds to the plain 56 px bar: a surface wash covers the art, the controls drop their scrim past 0.6 and the bar's own title (avatar 32, subheading, chevron, caption) fades in. No banner = the plain bar from the start. Both titles open the switcher ("<name>, switch server"); the header grows with large text (`textScaler.scale(36) - 36`).
- **Channel list** (`MobileServerChannelList`, slivers) reads `mobileServerChannelsProvider(serverId)`, which re-reads on the server's channels (`serverChannelsProvider`, refreshed on `ChannelAdded`/`ChannelRemoved`/`ChannelRenamed`, on `SyncCompleted` and by the page's own reload, never only the list built on it: `mobile_server_page_live_test`), its layout, the server entry and our role/permissions, and shows `skipLoadingOnReload` (a list on screen stays). Rows come from `mobileChannelEntries`: `meCanSee` first, then `effectiveLayoutFrom` (ONE normalisation; `test/sidebar_effective_layout_guard_test.dart` names this file). Categories = the name as typed in `label` `textSecondary` + a 14 px chevron, folding their channels; folded and keyed by their PLACE in the list, never the name (two may share one; the desktop sidebar's `_categoryCollapsedState` is keyed `server#layoutIndex` for the same reason, `test/widget/sidebar_duplicate_category_test.dart`). Row = 44 px touch `HollowPressable`, 20 px glyph from `mobileChannelGlyph` (hash, lock for a `restricted` channel, `volume1`/`volume2` for voice; the channel page's header uses the same one), `bodyTouch` name; unread = `textPrimary` + `HollowCountBadge`, mention = red `@N`, muted = `textTertiary` + bell-off 16. The channel last opened here (`mobileLastChannelProvider`) wears the `elevated` fill. A voice room with people: success glyph, "N here" success `HollowBadge`, and a line of up to 4 faces (`HollowAvatar` 22) + `NameLine.several` ("Mira, Juno and Kai", "and N more" past three; chosen name colours kept). "Create channel" row for `manageChannels`. Loading = `HollowSkeleton` rows, failure = "Channels didn't load" + Try again, nothing visible = "No channels".
- **Taps:** a text channel = `openMobileChannel`, a voice room = `openMobileVoiceChannel` (relay refusal toast, "Leave your call first", `confirmVoiceRoomSwitch`, the room's chat pushed instantly under the voice page when its chat is on), long press = `showMobileChannelActions` (below).
- **Switcher** (`showMobileServerSwitcher`): `HollowSheetTitle('Your servers')`, rows in `mobileServerOrder` (the Servers tab's order, folders flattened, parked joins out), `ServerAvatar` 40, `mobileServerSubline` ("Muted" / "N in <room>" / "N members"), the current one checked in `accentText`, else mention beats unread. A muted server reads as on the tab: no count at all and `HollowListRow(muted: true)` (`textTertiary` name and line). The sheet closes itself when its server leaves the list (the page under it leaves through `LeaveWithServer`; without this every row was a dead tap).
- **Held out** (`serverHeldOutProvider`, R-CR-19 residual: our own fold no longer counts us): the channel list gives way to `HeldOutServerPane(touch: true)` in a `SliverFillRemaining` (the pane scrolls itself; `hasScrollBody: false` asserts on its `LayoutBuilder`), the header stays without its Invite people button (the server sheet drops that row too: an invite would hand out a key the recovery may have retired), the leftward drag is off, and a channel route already open keeps its strip and closed composer but offers no members (button and drag; `_hasMemberPanel`). Its Leave is `confirmLeaveServer` (the held-out body: removed from this device only, no one told). `mobile_server_page_test` "a server that no longer counts us opens to Leave, not channels", "a channel already open of a held-out server offers no members".
- **Leaves with its server** (`LeaveWithServer`, as the chat page). The minimised call docks at the page's foot, then `SystemStatusBanner` and `ClockSkewBanner` (self-hiding, as on the shell and the channel page).
- **Leftward drag** brings back the channel last opened here (`lastMobileChannelSwipeIn`): never a voice room (its chat is reached through the room, and may be off or left), never before the channels load, never one we can no longer see.
- **Server actions** (`showMobileServerActions`, the seam's `showMobileServerSheet`; More in the header, long press on a Servers tab row): the desktop strip menu's rows minus folders: Mark as read, Mute/Unmute server, Invite people, Create channel (manageChannels), Server settings, Copy server ID, a divider, Delete server (owner) or Leave server. Toasts go to the root overlay, since a leave closes the page that opened the sheet. The sheet WATCHES role and permissions: opened from the Servers tab they can still be loading, and a one-time read offered an owner "Leave server" and no "Create channel" (caught by the fleet, Nov 21).
- **ONE way into a channel:** `openMobileChannel` / `openMobileChannelOn(nav, ...)` (push taps in `MobileShell._openChannelFromPush`, the in-chat banner, Chats mention rows, Active Now, the call's "Open the chat") writes the selection FIRST, then pops to that server's page (pushing it instantly when it is not on the stack) or to an open page of the same channel, then pushes the channel (`RouteSettings(name: MobileChatRoute.routeName, arguments: (serverId:, channelId:))`). The stack is always [shell, server page, channel (, voice room)]; the popped page's guarded cleanup clears the selection only if it still names that channel. A meeting's chat (`conf:`) keeps the old stacking.
- Tests: `test/widget/mobile_server_page_test.dart` (header fold, categories incl. two with one name, the stack after every entry, drags, no voice room by drag, members panel, the banner above it, system back order, switcher incl. closing with its server, the status strips, Reduce motion, text scale 1.5/2.0 at 320 px); `test/widget/mobile_servers_tab_test.dart` "Switcher sheet".

### Channel Long-Press Context Sheet
**File:** `lib/src/ui/mobile/mobile_channel_actions.dart`
Long-press on a channel row of the server page opens `showMobileChannelActions()` (rows = touch `HollowListRow`s with grey icons, the desktop channel menu's labels):
- `HollowSheetTitle(channel.name)`
- Text channels: Mark as read, Mute channel / Unmute channel (a voice channel has neither)
- If `canManage` (Permission.manageChannels): Rename channel (`renameChannelFlow`, the desktop prompt), Visibility and Who can post (text channels only) as drill-in views with the current setting as a trailing hint, Temporary access (`showChannelGrantsDialog`), a divider, Delete channel (`confirmDeleteChannel`, the desktop confirm; no inline confirm view any more)
- Visibility / Who can post views: a back row, then Everyone / Moderator and above / Admin and above (`accessTierLabel`) and "Require access labels" or "Edit access labels (N)" (`showAccessLabelPicker(gate:, target:)`). A plain tier on a label-gated channel asks `confirmClearLabelGate`, the same wording as desktop.
- `AnimatedSize` switching between actions, visibility and posting; `onChanged` re-reads the server page's list

### Channel editing in Server settings
The phone's server settings are the desktop pages under `SettingsDensity(touch: true)` (wiki `ui_server_settings`); the old `_ChannelLayoutEditor` is gone.

### NSFW servers and channels on phones (Apple 1.2, 0.14; channels #137, 0.15.3)
`lib/src/core/age_gate.dart`: `AgeGateMode` is `desktop` (Windows, Linux, macOS: always shown, the 18+ consent dialog is the gate, and the identity's choice for its phones is set there), `phoneRemote` (iPhone, iPad, store Android: hidden unless a computer of ours allowed them, no setting on the phone) or `phoneLocal` (sideloaded Android, judged by the shop verdict, and the F-Droid build, which has no shop: hidden by default, its own toggle). The mode only picks UI; Rust decides what is hidden (`node/age_gate.rs`) and never widens on Dart's word. Every surface that opens, names, counts or notifies for a server reads `serverAgeHiddenProvider(id)` (code with no container: `serverAgeHiddenNow`, fails closed on a phone): the server list, unread counts, badges, mention previews, banners, push taps and Storage leave a hidden server out, a voice room or meeting in it is left, and hiding never leaves the server. A tap or join on one opens `showAgeRestrictedJoinDialog` ("NSFW server"). Flagged servers stay off a phone's list until the relay confirmed it delivered what it held, without closing open pages. The choice syncs to every own device by the carried `AgeGateSync` (also deposited in our inbox; later-linked phones inherit it). R-rated GIFs and stickers stay hidden on the iPhone, DMs included; DMs are never gated. Server names everywhere draw through `components/server_name_text.dart` (one NSFW badge that never ellipsizes). Push side: wiki `push_notifications`; gates `security_write_gates` §68 and §71.

**A channel marked NSFW** is hidden the same way on every device, computers included, by the device's own switch (`security_write_gates` §111). A phone with 18+ closed says NOTHING of one: no line under the list, no badge, no name in Profile, Labels, a member card or a lost device review, no search hit (`AgeGateState.namesMarked` is what every such surface asks). An open phone shows `HiddenChannelsLine` under the list, which opens Settings, Network. While a phone back from away waits for the relay (`held`), marked channels are off the lists but an open page stays. The one place a closed phone says the word is the switch in Server settings, Channels: `confirmMarkNsfw` asks first, since only a computer (or a sideloaded phone's own setting) brings the channel back.

---

## MobileChatRoute

**File:** `lib/src/ui/mobile/mobile_chat_route.dart`
**Class:** `MobileChatRoute extends ConsumerStatefulWidget`
**Purpose:** Shared chat view for both DM and channel conversations. Pushes onto root navigator (bottom nav disappears). A server's channel always sits on its server page (opened through `openMobileChannel`, see "Server page"): Back ("Back to channels") lands on the channel list.
**Drags (#154):** the page is wrapped in `HollowPageSwipe` (`mobile_page_route.dart`): for a server's channel a drag anywhere toward the reading end goes back to the list on BOTH platforms (the finger drives the page, past a third or a flick pops); the other way pulls in the members panel. The composer cluster and the search bar are `HollowPageSwipeExclusion`s; message long press, vertical scrolls and sideways scrollers in messages win first (see "Pushed pages" below). DMs keep only the iOS edge swipe.
**Members panel (#154):** `MobileMemberSidePanel` (`mobile_member_panel.dart`) in the route's Stack: the shared `MemberList(touch: true)` in an `overlay` panel from the end edge (85% of the width, at most 400), a `scrim` over the chat that closes it, a close button, a drag back toward its edge, and system back (its `PopScope` refuses the page's pop while it shows). Opened by the header's Members button or the drag; opens with `HollowCurves.enter` (250 ms), closes with `HollowCurves.exit` (150 ms); Reduce motion = no travel. `MobileInChatBanner` sits ABOVE the panel in the Stack, so a banner for another conversation stays readable and tappable while it is open. The old members sheet (`showMobileMemberPanel`) is deleted: every server channel page has the panel.
- **Spec deviation, kept (#154 review L2):** the panel's content is the shared `MemberList(touch: true)` unchanged: role groups and the Online/Offline folding it already has. NAV_SPEC also asked for "In <room>" lines and "Show all (N)"; MemberList is shared with the desktop and the spec said to change only the container, so those wait for a MemberList change that covers both.
- **Android trap (#154 review L16, no fix):** Android's system back gesture owns BOTH screen edges, so a members drag that starts at the right edge goes back instead; start it a little in from the edge (the Members button always works).
**Leaves with its server (2026-10-05):** a channel page (not a DM, not a `conf:` meeting) listens to `serverListProvider.select((s) => s.containsKey(serverId))` and leaves when the server drops out (kick, ban, delete, our own leave), never while `serverListLoadStateProvider` is still loading; `_leaveRoute` pops when on top, else `removeRoute` on this route only. Test `test/widget/mobile_chat_route_server_gone_test.dart`; fleet `mobile_voice_kick` ends on Chats. The server settings SUB-pages do not do this yet (tmp4 DEFERRED item 4).

### Constructor
| Parameter | Type | Description |
|---|---|---|
| `peerId` | `String?` | Set for DM conversations |
| `serverId` | `String?` | Set for channel conversations |
| `channelId` | `String?` | Set for channel conversations |
| `channelName` | `String?` | Display name for channel header |

`isDm` getter: `peerId != null`.

### State Variables
- `_controller` / `_focusNode` — main text input
- `_scrollController` / `_positionsListener` — `ScrollablePositionedList` controllers
- `_replyToMessageId` / `_replyToText` / `_replyToSenderName` — reply state
- `_editingMessageId` — inline edit mode (message ID being edited)
- `_editController` / `_editFocusNode` — edit TextField controllers
- `_lastTypingSent` — 3s throttle for typing indicators. `_onTextChanged` sends `sendTypingIndicator` for BOTH DMs (`serverId:''`, `channelId:peerId`) AND server channels (`serverId`/`channelId`) — previously it early-returned on `!isDm`, so a phone never showed as "typing…" in a server channel (fixed 2026-06-19; the Rust path was already correct).
- `_isInAutoScrollZone` — auto-scroll on new messages
- `_staged` (`List<StagedAttachment>`) — staged attachments, up to 10; two or more send as one album
- `_dmAlbums` / `_channelAlbums`: album grouping of the list last displayed (`collapseDmAlbums` / `collapseChannelAlbums`), read by the row builders
- `_isRecordingVoice` — swaps input bar for VoiceRecorderBar
- `_searchOpen` / `_searchController` / `_searchFocusNode` / `_searchResults` — channel search
- `_highlightIndex` — search result highlight (auto-clears after 1.5s)
- `_channelKey` — getter for `'$serverId:$channelId'` (channelChatProvider map key)

### Provider Management (Critical)
On entry: `_openDmChat` sets `selectedPeerProvider`, clears `selectedServerProvider`. `_openChannelChat` sets both `selectedServerProvider` and `selectedChannelProvider`.
On exit: Providers are cleared in `Navigator.push().then()` in `mobile_chats_tab.dart` — AFTER the route fully pops. `MobileChatRoute.dispose()` does NOT touch selection providers. This ensures `isViewingChannel` guard works during viewing but unreads accumulate after returning to Chats tab.
Unread clearing: `_markSeen()` called after history loads in `initState` `.then()` callback (with real message IDs). Never calls `markChannelSeen`/`markDmSeen` with null.

### Decomposed structure (2026-07-15 Sonar item-3, chat-pane shape)
`build()` is a slim skeleton; sections are private builders on the State: `_buildHeader` (→ `_MobileChatHeader`, itself decomposed into `_leadingAvatar`/`_titleBlock`/`_trailingActions`/`_pinnedButton`), `_buildSearchBar`, `_buildSyncIndicator`, `_buildNoReadPermission` / `_buildMessageArea` (→ `_buildDmMessages`/`_buildChannelMessages` → shared `_buildMessageListShell` → `_buildDmRow`/`_buildChannelRow`) + `_buildUnreadPillOverlay`, `_buildSlowModePill`, `_buildComposerOrBanner` (→ `_buildBlockedBanner` / `_buildInputArea`), `_wrapWithBackground`. `_registerBuildListeners()` (called from build) holds the `visibleChannelsProvider` eviction listener (`_onVisibleChannelsChanged`); the message-growth listeners (`_onDmMessagesChanged`/`_onChannelMessagesChanged`) stay registered inside the list builders so they don't register while the read-permission gate replaces the list. Action-sheet callbacks are nullable factories (`_replyActionFor`/`_editActionFor`/`_copyActionFor`/`_downloadActionFor`/`_pinActionFor` — gate order preserved) with proof dialogs in `_showDmProof`/`_showChannelProof`; reactions via `_toggleDmReaction`/`_toggleChannelReaction` (shared by bubble + sheet). `_sendFileMessage` is the one optimistic-insert+`fileTransferProvider.sendFile` pipeline for staged files AND voice notes. It ADOPTS `chat_pane_shared.dart` — see wiki ui_chat_pane_shared.

### Widget Tree
```
Scaffold
├── SafeArea (inside EmoteScope)
│   └── Column
│       ├── _MobileChatHeader (back ("Back to channels" on a server's channel), name + `VerifiedMark` for a verified contact, status; DM: calls, search (the mute bell lives in the profile sheet the name opens, after the nickname button, as on the desktop DM panel; Vitalik, Nov 23); channel: status, pins, members (opens the side panel), search). A 56 px FLOOR, not a height: at large text sizes it grows (`dm_header_verified_test`)
│       ├── MobileMinimisedCall (the call or room you are in, docked)
│       ├── _buildSearchBar (DM, channel and meeting, when _searchOpen)
│       ├── _buildSyncIndicator (channel only)
│       ├── Expanded → GestureDetector(opaque, tap = _dismissKeyboard) → SizedBox.expand → Stack   (or _buildNoReadPermission when read gate denies)
│       │   ├── reversedChatList (shared shell, selectionArea: false)
│       │   │   └── LongPressMessage → MessageBubble / ChannelMessageBubble (isHighlighted for search)
│       │   └── _buildUnreadPillOverlay → shared UnreadJumpFade
│       ├── SystemStatusBanner (bottom anchor)
│       └── _TypingBar → typingMastersFor + shared TypingIndicatorHost, floating the label over this cluster:
│           ├── _buildMentionPanel / _buildEmotePanel (autocomplete)
│           ├── ChatReplyPreviewBar (if replying, shared)
│           ├── StagedLinkArea (shared; hollow-link or OG preview)
│           ├── StagedAttachmentStrip (if files staged, shared; reorderable for an album)
│           ├── _buildSlowModePill (channel, cooldown active)
│           ├── _buildComposerOrBanner: blocked banner (no-post/muted) OR VoiceRecorderBar (inside `chatInputBarShell`, as on desktop) OR the shared `ChatComposerRow` ([+] attach sheet (Photo or video, File) + text with the expression button inside + mic that becomes Send; no autofocus)
│           └── MobileKeyboardSpacer (the keyboard's inset, else the home indicator strip, painted `surface` so the composer bar runs to the screen's bottom edge)
```

**Keyboard** (one app-wide rule, `phone_keyboard.dart`, Dec 18; the rule itself is in `rules_mobile_push` "Phone keyboard"): a tap anywhere on the message area unfocuses the composer, the inline edit field and the search field (`_dismissKeyboard`); a control in a row that takes the tap does its own job instead (a reaction, a link), and one that opens something takes the keyboard through the route rule. The area is `SizedBox.expand` so an empty or loading conversation counts too (the history skeleton is zero-width for its first second). A finger dragging the list back through older messages puts the keyboard away (`_dismissOnDragToOlder`, the iOS onDrag; a chat too short to scroll takes no drag, so the message area's own `onVerticalDragUpdate` does the same, and it never wins against a list that scrolls); toward the newest it stays (heading back to type, and at the bottom that drag is only the overscroll). Sending keeps it up. The three fields are `OnTopFocusNode`s: a late refocus (the attach picker answering after a sheet opened, the edit field's post-frame focus) is refused while anything covers the chat. Tests `test/widget/mobile_keyboard_test.dart`.

**Read while away:** `_markSeen` does nothing while `appLifecycleProvider.isBackground`; `_onLifecycleChanged` marks seen on the return when at the bottom and not frozen (`late: false`, as after a send and an arrival: a late post further up stays unread, `providers_chat`). Same as desktop's unfocused window: arrivals in the background stay unread until the person is back.

**Search:** `_onSearch` runs `searchDmMessages` for a DM, `searchChannelMessages` for a channel, and `searchLoadedChannelMessages` (in memory) for a meeting, whose chat is never stored. The bar is `HollowTextField` + `ChatSearchResultsView` + `ChatSearchResultRow`, the desktop panes' pieces.

### Message Rendering
Uses the shared `reversedChatList()` shell: `reverse: true`, newest at builder index 0 bottom-pinned, `findChildIndexCallback` keyed-row reuse, `_frozenLen` display freeze while scrolled up (see chat_pane scroll model). The displayed list folds every album into its earliest item; `indexById` also maps each album item to its anchor row (replies, jumps, unread marker), and the anchor's bubble gets `album: dmAlbumItems(...)` / `channelAlbumItems(...)` with a preview from `albumPreviewText`.

**Grouping:** shared `shouldGroup()` (same sender within 5 min; channel rows compare device→master collapsed sender ids). Date separators via shared `dateSeparatedChatRow`/`DateSeparator` ("Today"/"Yesterday"/"February 16, 2026" — desktop format since 2026-07-15).

**Reply context:** For each message with `replyToMid`, O(1) lookup via the per-build `indexById` map; passes `replyToSenderName` + `replyToText` (`_attachmentPreviewText`, a thin wrapper over `messagePreviewText()` from `lib/src/core/message_preview.dart`: covers file, emote AND asset tokens, not file tokens alone, and never emits an emoji glyph) to the bubble.

**Edit mode:** When `_editingMessageId` matches a message, `_editRow()` renders `_buildEditView()` instead of the bubble — an inline `TextField` with accent border + Save/Cancel buttons.

### _LongPressMessage Widget
Wraps each message bubble. Provides:
- `HitTestBehavior.opaque` — full-width tap target (not just painted content)
- Teal highlight animation during long-press hold (`AnimatedContainer` with `hollow.accent.withValues(alpha: 0.08)`)
- Triggers `showMobileMessageActions()` on long-press complete

### File Actions
- `_saveFile(FileAttachment)` (the media viewer's Save as) is the shared `saveAttachment`; the message sheet's file row is `saveOrDownloadAttachment` (wiki `ui_chat_channel`, File Download Logic). On a phone both end in `saveFromPhone`, our own `hollow/save_sheet` channel: a stored WebP is read whole (PNG for a still), everything else goes a piece at a time. On an iPhone a picture (only as our own PNG/JPEG/GIF re-encode, "Preparing the picture..." past 1 s), and a video iOS says Photos can play, goes to Photos (add-only access, toast "Saved to Photos"); anything else, a picture that will not convert, and everything while Photos access is off (a toast says where to turn it on) or restricted, goes to the Files sheet (wiki `rules_files_assets`). Picked files: the picker's plain copies are deleted once sent, unstaged, refused or left, and every launch sweeps what is left (`PickedCopies`, R-AR-18).
- `_handleSend()` — slow-mode + media-only gates (`_blockedBySlowMode`/`_passesMediaOnlyGate`), clears composer state (`_clearComposerState`), then `_sendFiles(staged, caption: text, ...)` if files are staged (shared `sendStagedAttachments`: every optimistic insert first, then sequential `fileTransferProvider.sendFile(album:)`, caption on item 0) else the text `sendMessage`. An album row's action sheet drops the single-file actions and its delete asks `confirmDeleteAlbum` then deletes every item (`_deleteActionFor`).
- `_pickFile({bool photosAndVideos = false})` — `PickedCopies.pickFiles(allowMultiple: true)` (never the plugin directly: on iOS it moves each Files pick into a folder of its own) filtered by `phonePickFilter` (`staged_attachments.dart`): "Photo or video" = iOS's photo library picker with pictures AND videos (`FileType.media`, current representation, no transcode; `FileType.image` hid every video until Dec 18), Android the SYSTEM PHOTO PICKER through our own `hollow/media_pick` channel (`MediaPick.kt`, its own `MediaStore.ACTION_PICK_IMAGES` intent with no type so videos show, documents browser filtered to image/* video/* where there is no system picker; copies streamed into `<cache>/file_picker/<ms>/` counting bytes, so a pick past the send limit is cut, deleted and refused by size whatever the provider's SIZE said; it asks for at most the album's room (10 minus what is staged; a full album toasts without opening), a copy that fails comes back `failed` and the composer toasts `pickFailedNotice`; `busy` (a picker already open) is ignored, `no_picker` falls back to the plugin; the plugin offered only the documents browser, whose MIME list falls back to every file when one extension has no type, or pictures alone); File = anything, or a media-only channel's formats; STAGES the files above the input bar through `admitStagedAttachments` + `appendStaged` (media-only filter, 10-item cap, one large-file Share question for the batch; caption-friendly, desktop parity). One [+] attach button opens `_showAttachSheet` (Photo / File rows).

### Pin Messages (Channel Only)
- `pinnedProvider` loaded after channel history loads in `initState` `.then()` callback
- `_MobileChatHeader` title: DM → friend display name + Online/Offline subtitle; channel → `# channelName` + the **server name** as a subtitle (read from `serverListProvider.select((m) => m[serverId]?.name)`, ellipsis-truncated) so the user knows which server the channel belongs to
- `_MobileChatHeader` shows pin icon with count badge when `pinnedProvider[key]` is non-empty (between members icon and search icon)
- Tapping pin icon opens `_showPinnedMessagesSheet()`, which calls the shared `showPinnedMessages(touch: true)` (wiki `ui_chat_channel`, "Pinned Messages"): a sheet with `HollowSheetTitle('Pinned messages')`, rows that jump to the message, Unpin always visible for whoever may pin, and the sheet closes when the last pin goes
- `_showChannelActions()` wires `onPin` callback — permission-gated (`Permission.manageChannels`), toggles `crdt_api.pinMessage()`/`unpinMessage()`
- `isPinned` param passed to bottom sheet for the "Pin message" / "Unpin message" label

### Action Callbacks Wired
Both DM and channel builders wire:
- `onToggleReaction` on bubbles → reaction pills are tappable
- Long-press → `_showDmActions()` / `_showChannelActions()` → bottom sheet
- `onDownload` — shows when message has file attachment. Saves locally or requests from peer. Guards duplicate downloads via `fileTransferProvider`.

### Channel Permission Gates
- **Read gate:** If `myPermissionsProvider` `readMessages` bit is 0, replaces message list with eyeOff icon + "no permission" text. DMs unaffected.
- **Post gate:** If `canPostInChannelProvider` returns false, replaces input bar with "no permission to send" notice. Checks bitmask AND channel posting mode.
- **Sync indicator:** Below header for channel chats. Uses `serverSyncStatusProvider`. Shows spinner + "Syncing..."/"Retrying..." (warning color) / "Sync failed" with tappable "Retry" link. Hidden when idle/synced/connecting.

### Expression picker sheet (2026-10-07, was a keyboard-slot panel)
The smiley inside the composer (`_openExpressions`) opens the shared `ExpressionPanel` (Emoji / GIFs / Stickers, `expression_picker.dart`) in a `showHollowSheet` at `kSheetTallHeightFactor` (Vitalik: Discord's taller sheet; the keyboard-height panel was too small to pick from). The keyboard-slot panel, `MobileKeyboardPanelDock`, `_expressionsOpen` and the "Show keyboard" toggle are gone.

- Like the desktop popover: an emoji goes into the text, closes the sheet and raises the keyboard; a GIF or sticker sends (issue #36) and closes; sharing a pack closes first. Closed with no pick, the keyboard returns only if it was up before.
- The sheet pads by the keyboard inset, so the panel's own search keeps its results above the keyboard.
- The route's `Scaffold` keeps `resizeToAvoidBottomInset: false`, and `_UnderStatusBar` is its `SafeArea(bottom: false)`
  with the status-bar strip painted in the header's `surface` (#156: in the canvas's colour it was a band above the
  header in any theme whose panels differ). Over a wallpaper the strip stays clear. The page and its swipe preview share it; `MobileKeyboardSpacer` makes room for the keyboard.
- Tests: `test/widget/mobile_chat_route_touch_test.dart` (tall sheet, keyboard away, DM search, bottom strip colour), `test/widget/mobile_keyboard_panel_test.dart` (the spacer).

---

## MobileServerSettingsRoute

**File:** `lib/src/ui/mobile/mobile_server_settings_route.dart`
**Purpose:** a server's settings on a phone: a list of pages (grey icons, values) that pushes the SAME page widgets the desktop rail shows, at touch density. Pushed from the server long-press sheet. Detail in `ui_server_settings.md` ("Phone"). The old phone-only members, roles, labels, emotes and Twitch routes were folded into the shared pages and deleted (2026-09-24).

---

## MobileSettingsTab

**File:** `lib/src/ui/mobile/tabs/mobile_settings_tab.dart`
Since the Settings rebuild (2026-09-24) the tab is a ROOT LIST whose rows push the SHARED desktop page widgets under `SettingsDensity(touch: true)` (`MobileSettingsSubPage`); the old phone-only `_ProfileTab` / `_SystemTab` / `_AppearanceTab` / `_AccessibilityTab` / `_AudioTab` / `_FilesTab` / `_DevicesTab` / `_BackupTab` / `_AboutTab` bodies and their private rows are gone. Pages, groups and rows: wiki `ui_user_settings`. The list ends with `HomeStatusCard`, `HomeNewsCard` and `HomeRelayCard(loadBars: mobileTab == 3)` (the bars and their 7 s poll run only while Settings is the visible tab).

### Security Tab (App Lock: PIN / password / biometric)
- **App lock** (the shared `SecurityAppLockSection` in `settings/security_section.dart`, phone branch): Enable → `_chooseLockType()` sheet ("Choose a lock": touch `HollowListRow`s PIN "4 to 8 digits, quick to type" / Password "Anything you like, stronger" / a third, inert row naming the biometric, "Available once a PIN or password is set": a biometric is a layer on top of a PIN/password, not its own lock type) → `askSecretDialog(ask: SecretAsk.create, isPin:)`, whose `onSubmit` runs `identity_api.enablePasswordProtection` (PIN = numeric secret through the SAME Rust Argon2id flow) + `AppLockService` bookkeeping INSIDE the dialog: the confirm loads through the seconds of Argon2id, a wrong current secret lands on its field, nothing typed is lost. Change and "Turn off the app lock" (confirm "Turn off", a filled button, not red: it deletes no data) use the same dialog with `SecretAsk.change` / `.current`.
- **Biometric row** (mobile + lock enabled + `canUseBiometrics()`): Switch (`activeThumbColor`). ON → needs the secret (`sessionSecret` or re-ask) → one live `promptBiometric()` check → `enableBiometric(secret)` stores it in flutter_secure_storage. See `lib/src/core/services/app_lock_service.dart`. (`canUseBiometrics()` requires `getAvailableBiometrics().isNotEmpty` — some Pixels report Face Unlock as class-2/weak and return empty even with enrolled biometrics; relax that check if the Switch never appears.)
- Device Protection: enable/disable OS keychain (Windows/macOS only)
- Recovery Phrase button (loads from identity or storage API)
- **Check a message proof**: the shared `VerifyProofSection` (Security, Advanced) on both platforms.
- **Backup file** (`BackupFileRow`, `settings/backup_section.dart`): "Export a backup" dialog with its options inside ("Include downloaded files", "Include files you keep for your servers"). Rust `exportBackup` writes to a path it owns, so a phone exports to a temp file under `hollowDataDir`, reads the bytes, hands them to `FilePicker.saveFile(bytes:)` (required on Android/iOS), then deletes the temp file. IMPORT is NOT here: it lives in the first-launch welcome dialog (`welcome_dialog.dart`), since `importBackup` overwrites the data dir and must run before the node starts; that picker is `PickedCopies.pickImport(ImportKind.backup)` like every Hollow import (`rules_files_assets`, "Import pickers").
- Unlock-at-launch flow lives in `hollow_shell.dart _showPasswordUnlockDialog`: biometric prompt FIRST, then `UnlockDialog` (`shell/identity_unlock_dialogs.dart`: PIN or password, a biometric retry, "Forgot PIN?" / "Forgot password?"; a wrong secret reopens it with the error ON THE FIELD, never a toast, since the lock cover silences toasts) and `RecoveryPhraseDialog` (24 words checked by count, recovery runs inside the dialog, the phrase kept on failure).
- **Unlocking… spinner** (`_UnlockingOverlay`, flag-driven `Stack` over the shell — NOT a dialog, so nothing races it dismissed): the post-unlock Argon2id derivation (~1.5-3s) + the local DB load can't begin until unlock finishes (the SQLCipher passphrase is derived from the just-unlocked identity — local-first render can't help). `_unlocking` is set the instant a secret is in hand (both `tryBiometric` and the password-entry path) and cleared after `profileProvider`/`friendsProvider` load in `_bootstrap` (conversation list renderable). Only shows when an App Lock is active; wrong-secret + identity-error paths clear it. See `feedback_app_lock_unlock_ux` memory.

### About Tab
See "Audio, ringtone and About on the phone" below.

---

## MobileFriendsTab (Enhanced)

**File:** `lib/src/ui/mobile/tabs/mobile_friends_tab.dart`
**Purpose:** Friend list with search, favourites, and long-press actions.

### Search
`HollowTextField` with search icon at top. Filters accepted friends by name (case-insensitive substring via `_resolvedName`).

### Sections (in order)
Each section is headed by `_sectionHeaderSliver(title, count)`, a `SliverToBoxAdapter` around `HollowSectionHeader(title, count:, dense: true)`. Requests hide while searching.

1. **Received**: incoming requests, Decline + Accept (`_PendingRow`; under larger text or in a row narrower than 360 px (its own constraints, a `LayoutBuilder`, never the screen width) the buttons wrap under the name, they overflowed a 320 px phone by 13 px). While Rust turns requests away for room (`waitingFriendRequestsProvider` above 0) the section ends with `FriendRequestsWaitingNote` and stays up even with no rows; `test/widget/friend_requests_waiting_test.dart`.
2. **Sent**: outgoing requests, Cancel request
3. **Favourites**: starred friends in `favouriteFriendsProvider` order
4. **All friends**: everyone else. Empty: "No friends yet" / "No friends match".

### Add friend (`showMobileAddFriendSheet`, `_AddFriendSheet`)
A sheet, not a dialog: "Add friend", "User ID or nickname" (`kAddFriendHint`, mono) with `kAddFriendNote` under it, a full-width filled "Send request" directly below, then `HowOthersAddYou` (the temporary-nickname claim). Opened from the tab's "Add friend" button and the Chats tab's add-friend action.

### Long-Press Actions (bottom sheet with `SafeArea`)
The desktop person menu's labels, as touch `HollowListRow`s under `HollowSheetTitle(name)`: Message, Start a call (online, no call up; `startMobileDmCall`), Profile (`showMobileProfileSheet`), Add to favourites / Remove favourite, Move up / Move down (favourites only, the keyboard-free reorder), Set nickname / Edit nickname (`showLocalNicknameDialog`, THE nickname dialog), a divider, Remove friend (`confirmRemoveFriend`, THE remove confirm, run inside the dialog).

**Profile sheet DM bell** (`ProfileIdentityColumn` at touch density, `_DmNotifyButton`): right after "Set a nickname", for a friend or the DM on screen, never for someone blocked, a stranger or yourself; desktop's compact card has none (its bell is on the DM panel). Keyed by the MASTER (`isDmEnabled`/`setDmEnabled`), "Mute notifications" / "Unmute notifications" (`selected` while muted), a toast after the save lands ("Notifications muted"/"unmuted", or "Could not change notifications"). Saved messages has no bell, like desktop. Tests: `test/widget/block_reach_test.dart` "the phone DM bell".

---

## Bottom Sheet Motion

`showHollowSheet` passes `sheetAnimationStyle: _sheetMotion()`, read per open so Reduce motion reaches the next sheet: zero durations when `HollowDurations.animationsDisabled`, else `HollowDurations.normal` in and `fast` out. The curve is `_kSheetCurve` (`HollowCurves.enter`) both ways and under Reduce motion too: the pull below maps the finger through it. A sheet travels its full height: it is attached to an edge and dismissed by a gesture (design language 3.8).

## Pull to close (2026-10-07)

Every `showHollowSheet` closes the way a phone's own sheets do. Flutter's sheet drag lost every pull that started on scrolling content (the content's Scrollable wins the vertical drag), so a pull on the profile only overscrolled it.

- Route `enableDrag: false`; `_SheetPullScope` owns all drags. A `GestureDetector` takes drags on content that cannot scroll; `_SheetPullPhysics` (injected through `ScrollConfiguration`, one instance per sheet, since a new physics object rebuilds every scroll position and ends the drag) hands a downward drag at the content's top to the sheet, and an upward one back to the sheet first while it is pulled down. Content scrolled down scrolls back to its top first, then the sheet follows.
- It drives the route's own controller (`TransitionRoute.controller`, protected; the curve inverse `_valueFor` keeps it under the finger), so the scrim fades with the pull and a close runs the normal exit from where it was let go.
- Release: closes past `_kSheetCloseShare` (25%) of the sheet's height or on a downward fling (`_kSheetFlingVelocity`, 700 px/s), else settles back. `ScrollEndNotification` is the fallback release for content whose own physics never asks its parent for a fling. `enableDrag: false` on a call turns all of it off.
- `kSheetTallHeightFactor` (0.85) is the height cap of a tall sheet (profile, game card, support marks, expression picker): the strip above shows what it covers and takes the tap that closes it.
- `DraggableScrollableSheet` builders (member panel, legal sheet) keep their own behaviour: they close at min extent before the pull engages.
- Test: `test/widget/hollow_sheet_pull_test.dart`.

## Bottom Sheet SafeArea Pattern

**CRITICAL:** All `showHollowSheet` builders must wrap content in `SafeArea(child: ...)` for Android 3-button navigation bar compatibility. The canonical pattern is `mobile_chats_tab.dart:_showServerSheet`.

**`HollowSheetTitle(title, {subtitle})`** (`components/hollow_sheet.dart`, 2026-09-25): the name at the top of every phone action sheet (the person, server, channel or message the rows act on), start-aligned `subheading`, one line, full width so it starts on the rows' leading edge even in a centring column. Rows under it are touch `HollowListRow`s with grey 20 px icons; destructive rows carry no red, the confirm they open does. Used by the DM, server, channel, friend, pinned-messages, pending-join and archive-filter sheets. For `DraggableScrollableSheet`, use `viewPadding.bottom + HollowSpacing.xl` in ListView padding instead.

---

## Mobile Message Actions

**File:** `lib/src/ui/mobile/mobile_message_actions.dart`
**Function:** `showMobileMessageActions()` — `showHollowSheet(scrollControlled: true)` with contextual actions.

### Bottom Sheet Layout
```
Column (mainAxisSize: min)
├── _MessagePreview (sender name + truncated text + timestamp)
├── _QuickReactionsRow (kQuickReactionEmojis + "More reactions")
└── Groups split by HollowDivider, the desktop message menu's order (_ActionRow = touch HollowListRow, grey icon)
    ├── Reply
    ├── Copy text, the file row (Save file / Try again / Stop waiting via fileBarAction), Pin message / Unpin message, Edit message
    ├── Message proof
    └── Delete message (own messages; runs at once, no confirm)
```

### Two Views (AnimatedSize transitions)
1. **actions**: default view with action rows
2. **allEmojis**: back row + "Add a reaction" over `EmojiPickerBody` (half the screen height). Back returns to actions.

**A single message's delete never asks** (Vitalik, 2026-09-25, as on desktop): the old inline `deleteConfirm` view is gone. An album row still asks once, in the caller (`confirmDeleteAlbum`).

### Parameters
All action callbacks are nullable — only shown when non-null:
- `onReply`, `onEdit`, `onDelete`, `onCopy`, `onDownload`, `onPin` — `VoidCallback?`
- `onReaction` — `void Function(String emoji)?`
- `onInfo` — `VoidCallback?`
- `isPinned`: `bool` (toggles "Pin message" / "Unpin message")

Note: `onCopyImage` was removed — `super_clipboard` image operations don't work on Android. "Save File" covers the use case.

### Emoji Source
The quick row reads `kQuickReactionEmojis`; "More reactions" embeds `EmojiPickerBody` (`chat/emoji_picker.dart`, with the server's emotes via `serverId`) in the sheet. It does NOT use the desktop's `showEmojiPicker()` overlay, to avoid a raw `OverlayEntry`.

---

## Widget Test Framework

**Files:**
- `test/helpers/test_app.dart` — `pumpHollowMobile()` + 20 mock notifiers
- `test/helpers/test_data.dart` — fake peer IDs, servers, channels, friends, unread state
- `test/helpers/mock_rust_lib.dart` — documentation only (mocking is at provider level)

### Key Pattern
All FFI-dependent providers are overridden with mock notifiers that return static test data. No native library loading needed. Tests run in ~1s.

`pumpHollowMobile(tester)` sets viewport to 400×800 and wraps `MobileShell` in `ProviderScope` with all overrides.

### Test Files
- `test/widget/mobile_shell_test.dart` — 7 tests (rendering, nav bar, tab switching)
- `test/widget/desktop_shell_test.dart` — 5 tests (responsive breakpoints, themes)
- `test/widget/mobile_nav_badge_test.dart` — 3 tests (unread badges, pending friends)
- `test/widget_test.dart` — 1 smoke test

---

## Phone call screens (rebuilt 2026-09-25, session 23)

`MobileCallScreen` (DM, `mobile_call_video_view.dart`), `MobileVoiceChannelRoute` (voice room and meeting), `MobileMinimisedCall`, `MobileIncomingCallOverlay`, `MobileShareFullscreen` and the shared pieces in `mobile_call_chrome.dart`. Built on the desktop adapters (`DmCallStageSource`, `VcCallStageSource`). Full description in wiki `ui_call_surfaces`, section "Phone". Deleted: `mobile_active_call_pill.dart`, `mobile_voice_channel_pill.dart`, `mobile_source_switch_pill.dart`, `mobile_voice_avatars.dart` (`MobileClusteredAvatars`, `MobileSpeakingAvatar`, `MobileControlButton`), `components/speaking_border.dart`, `MobileCallStatusStrip`, `_VoiceChannelStatusStrip`.

### Navigation pattern (unchanged)
A voice channel tap in the Chats tab pushes TWO routes: `MobileChatRoute` (the channel's text chat) underneath, `MobileVoiceChannelRoute` on top (slide up). "Open the chat" on the call screen pops back to that chat, or opens it when the call was reached from elsewhere (`openMobileCallChat`).

---

## Audio, ringtone and About on the phone

The Audio & video and About pages are the shared `settings/audio_section.dart` and `settings/about_section.dart` at touch density (wiki `ui_user_settings`); the phone-only `_MicGainSlider`, `_VoiceEnhanceToggle`, `_InfoRow`, `_MobileBrandIcon` and friends are gone. Provider semantics (mic gain, Voice Enhancement, ringtone keys): wiki `providers_event_settings`. The ringtone row's Trim opens `showRingtoneClipEditor()`, whose waveform is REAL since 2026-09-25: `loadRingtoneWaveform` asks Rust `audio_waveform(path, buckets)` (`api/waveform.rs` over `audio_peaks.rs`, symphonia) for the decoded duration and per-bucket min/max + RMS, drawn by `RingtoneWaveformPainter`; a format symphonia lacks (Opus in Ogg) falls back to the player's duration with no waveform, so it still trims by time. Legal documents open in `_showLegalSheet` (`about_section.dart`). About ends with Diagnostics on iOS AND Android (since 2026-10-07): "Debug logs" exports one redacted text file (push log, debug log tail, crash log tail; the NSE metrics and heartbeat only on iOS) through `FilePicker.saveFile(bytes:)`.

---

## MobileImageCropRoute

**File:** `lib/src/ui/mobile/mobile_image_crop_route.dart`
**Entry point:** `showMobileImageCrop({context, imageBytes, aspectRatio, title})` → pushes route, returns `Uint8List?`

### Design: Fixed Frame + Movable Image
Standard mobile crop pattern (like iOS Photos). The crop frame is fixed in the center; the user drags and pinch-zooms the image underneath.

### Layout
- Scaffold (black background) → SafeArea → Column
- Header: back arrow + title + "Pinch to zoom" hint
- Expanded: `LayoutBuilder` → `GestureDetector(onScaleStart/Update/End)` → Stack with positioned image + IgnorePointer crop overlay
- Bottom: Cancel (ghost) + Apply (filled)

### Gesture Handling
Manual `_scale`, `_offsetX`, `_offsetY` state (no `InteractiveViewer`). On every gesture update:
- Scale: clamped 1.0–8.0, zooms around focal point
- Pan: offset applied from gesture delta
- **Clamping** (`_clampOffset`): image left edge ≤ crop left, image right ≥ crop right, same for top/bottom. Ensures crop frame NEVER shows empty space.

### Crop Rendering
1. Compute source rect: `(cropFrame - offset) / scale * (imgPixels / basePixels)`
2. `PictureRecorder → Canvas.drawImageRect → picture.toImage → toByteData(format: png)`
3. Safety clamp to image bounds

### Aspect Ratios Used
- Avatar: 1.0 (square)
- Banner: 3.0 (wide)
- Background: 9.0/16.0 on mobile (portrait), 16.0/9.0 on desktop (landscape)

### Crop Overlay Painter
`_CropOverlayPainter`: dark overlay outside crop (clipRect difference), 2px accent border, rule-of-thirds grid (0.3 alpha), corner brackets (3px stroke, 20px length).

---

## MobileStorageRoute: RETIRED (2026-09-26)

The phone's storage dashboard is gone with the desktop dialog. Server settings on the phone lists Files & storage like any other page (`server_settings/pages/files_storage_page.dart` at touch density, every choice through one picker sheet); see wiki `ui_server_settings`.

---

## MobileArchivePage (was MobileArchiveTab)

**File:** `lib/src/ui/mobile/mobile_archive_page.dart`
**Class:** `MobileArchivePage extends ConsumerWidget`, opened by `openMobileArchive(context, ref)`
**Purpose:** the whole Archive (Messages, Vault files, Imported) as a page above the shell. Since #154 (0.14.3) it is no nav tab: the Chats header's Archive icon pushes it (`hollowMobileRoute`, root navigator), Back returns to Chats. Opaque canvas (no wallpaper behind it).

### Loading
Built only when pushed, so nothing reads the message store before the app opened it (the tab used to render nothing until index 2 showed). `openMobileArchive` invalidates `archiveDmListProvider` and `archiveChannelListProvider` before each push: they are non-autoDispose and keep their first result for the app's lifetime, so without it every visit shows launch-time counts (test "fresh on every visit" in `mobile_servers_tab_test.dart`).

### Top-Level Structure
- Back + "Archive" heading row (the Conferences page's header), then `HollowChipTabs<ArchiveSection>(expand: true)`: Messages | Vault files | Imported (`archiveSectionProvider`, the desktop place's tabs; they stack full width when a label would not fit)
- Switches between the three views instantly

### _MobileMyDataView (ConsumerStatefulWidget)
- Inner pill tabs: DMs | Channels (uses `myDataInnerTabProvider`, no Vault Files — deferred to Section 25)
- Search field (uses `archiveSearchProvider`)
- **DM list:** Avatar + name + message count + eye icon (hide/unhide). Hidden section with expandable `AnimatedSize`. Tap → push `MobileArchiveViewerRoute(peerId:)`. Long-press → bottom sheet (Export, Hide/Unhide).
- **Channel list:** Grouped by server headers (`HollowSectionHeader(serverName, dense: true)`, name as written, export icon as the `action`). Each channel: # + name + count. Tap → push `MobileArchiveViewerRoute(serverId:, channelId:)`. Long-press → export bottom sheet.
- Selection providers set before push, cleared in `.then()`.

### _MobileImportedArchivesView (ConsumerStatefulWidget)
- "Load Archive" button → `FilePicker` (no drag-drop on mobile)
- List of `_MobileArchiveEntryCard` widgets showing: type icon, name, verification shield badge, detail text, message count, date
- Tap → push `MobileImportedArchiveViewerRoute(path:)`. Long-press → remove bottom sheet.

---

## MobileArchiveViewerRoute

**File:** `lib/src/ui/mobile/mobile_archive_viewer_route.dart`
**Class:** `MobileArchiveViewerRoute extends ConsumerStatefulWidget`
**Purpose:** Full-screen read-only message viewer for My Data (DMs and channels).

### Constructor
| Parameter | Type | Description |
|---|---|---|
| `peerId` | `String?` | DM peer (mutually exclusive with serverId/channelId) |
| `serverId` | `String?` | Server ID for channel viewer |
| `channelId` | `String?` | Channel ID for channel viewer |

`isDm` getter: `peerId != null`.

### Header (ArchiveMobileToolbar, shared)
Back button, avatar (DM) or # icon (channel), title, subtitle "in serverName" (channel), icon buttons: filter (channels, >1 sender), calendar (jump-to-date), search toggle, export, "read-only" badge. From `lib/src/ui/archive/shared/archive_toolbar.dart`.

### Message List (shared core)
Renders `ArchiveDmMessageList` / `ArchiveChannelMessageList` from `lib/src/ui/archive/shared/archive_message_list.dart` (`desktopChrome: false`, ReduceMotionController-aware `scrollDuration`), with `LongPressMessage` action wrapper → `showMobileArchiveMessageActions()`. Loading spinner to content is an instant swap. See wiki `ui_archive` "Shared Viewer Core" for the full rendering stack.

### Search
`ArchiveListSearchBar` (shared) rendered OUTSIDE the list, above loading/empty states; drives scroll-to-match via `ArchiveMessageListController` (1.5s highlight).

### Sender Filter (Channel only)
`showArchiveFilterSheet()` (shared) — bottom sheet with searchable participant list. Sets `archiveFilterSenderProvider`.

### Jump-to-Date
`showDatePicker()` → `archiveJumpToDateProvider` → the shared core's `ref.listen` (in build) does the binary-search scroll.

### File Save
The shared `saveAttachment()` (an imported archive passes its `serverId`).

### Provider Cleanup
Resets `archiveFilterSenderProvider`, search/jump providers in `dispose()` via `addPostFrameCallback`.

---

## MobileImportedArchiveViewerRoute

**File:** `lib/src/ui/mobile/mobile_imported_archive_viewer_route.dart`
**Class:** `MobileImportedArchiveViewerRoute extends ConsumerStatefulWidget`
**Purpose:** Full-screen viewer for imported `.hollow-archive` files.

### Constructor
| Parameter | Type | Description |
|---|---|---|
| `path` | `String` | File path of the `.hollow-archive` |

### Data Loading
Uses `importedArchiveDataProvider(path)`; spinner to content is an instant swap.

### Derivation + Rendering (shared)
All conversion/filtering/banner derivation happens in one `prepareImportedArchive(..., mobile: true)` call (`lib/src/ui/archive/shared/imported_archive_prep.dart`); the route renders `ArchiveVerificationBanner` (`dense: true`) → `ArchiveChannelSelector` (server archives; resets filter/search on switch, uses `importedArchiveSelectedChannelProvider`) → `ArchiveMobileToolbar` → the shared message lists, same as `MobileArchiveViewerRoute` but with exporter-relative DM proof contexts from prep.

---

## MobileArchiveMessageActions

**File:** `lib/src/ui/mobile/mobile_archive_message_actions.dart`
**Function:** `showMobileArchiveMessageActions(context, messageText, senderName, timestamp, {onCopy, onDownload, onInfo})`
**Purpose:** Read-only long-press bottom sheet for archive messages.

### Actions (subset of showMobileMessageActions)
- Copy Text — when message has text
- Save File — when file attachment with diskPath
- Message Info — opens message proof dialog

### Animation
None of its own: the rows render in place and the sheet's own slide (`showHollowSheet`) is the only motion.

## MobileInChatBanner (in-app notification)

**File:** `lib/src/ui/mobile/mobile_notification_banner.dart`
**Class:** `MobileInChatBanner extends ConsumerStatefulWidget`
**Purpose:** The ONLY mobile in-app notification banner. Shown WHILE the user is inside a chat, for messages arriving in OTHER conversations. (The old top-tabs `MobileNotificationBanner` was removed — outside a chat, mobile relies on OS notifications.)

### Mounting & behavior
- Mounted in `MobileChatRoute`'s return Stack with `currentPeerId`/`currentServerId`/`currentChannelId` (suppresses the conversation being read, but for a card whose newest message is `outOfSight`: a late post that landed above the screen, wiki `providers_chat`) and `topOffset = MediaQuery.paddingOf(context).top + 64` (clears the chat header).
- Watches `systemNotificationProvider`; iterates `cards.reversed` (newest first) and picks the newest FRESH card that isn't the current conversation.
- **What reaches it:** every card `notifyChannel`/`notifyDm` makes while the phone is in the foreground, including a post in ANOTHER channel of the server whose channel is open (only the open conversation itself is suppressed). The card follows the event gate: the channel's level (a never-set server = mentions only, a muted channel = nothing), blocked senders and age-hidden servers dropped. `appLifecycleProvider.isBackground` counts iOS `inactive` (a system alert over the app) as away, so the OS notification carries it instead and no banner shows; an iOS Simulator's unanswered notification prompt keeps the app there for a whole fleet run (wiki `fleet_probe`, iOS trap). Test `test/widget/mobile_mention_banner_test.dart`; fleet `mention_banner_mobile` (Android receiver).
- **Freshness window (10s, UX audit 2026-07-02):** only surfaces a card whose newest message is ≤10s old (`_freshnessWindow`, keyed on `messages.last.timestamp`). Cards can be created while NO banner is mounted (user on a main tab), so stale cards are PRUNED post-frame instead of replayed when a chat opens. Current-conversation cards are pruned too (not just hidden), and `dispose()` dismisses the card being shown (post-frame) so it doesn't replay in the next chat. `MobileChatRoute.initState` additionally dismisses the opened conversation's card via `dismissDm`/`dismissChannel` — POST-FRAME ONLY (synchronous provider write in initState throws "Tried to modify a provider while the widget tree was building").
- Slides down from top by its FULL height (it hangs from the edge and is swiped up, the one exception to the 8 px rule) + fade: `HollowDurations.normal` in, `fast` out, `HollowCurves.enter`, durations re-read at every run. Body wrapped in `Material(type: transparency)` (avoids the yellow debug double-underline on a Positioned-in-Stack `Text`).
- **Accumulation:** adopts the FRESH card when the same source grows (the cached `_currentCard` is an immutable snapshot — must re-point to it). Shows the last **3** messages (provider caps the stack at 5).
- **Countdown ring (`_CountdownRing`):** depleting `CircularProgressIndicator` + remaining seconds (5→1) in the banner's right space, driven by a 5s `AnimationController` that auto-dismisses on complete. Swipe-up or tap also dismiss; tap navigates to the source conversation.
- **Emote tokens:** message lines render via `Text.rich` + `emotePreviewSpans` inside an `EmoteScope(serverId, peerHint)` (see wiki `emotes` > Notification Previews) — never raw text.

### Mobile @mention autocomplete (channels)
`mobile_chat_route.dart`: `_updateMentionAutocomplete` (from `_onTextChanged`, channels only) scans back from the cursor for an `@` at word-start, builds candidates from `serverMembersProvider` + `@everyone` (`serverDisplayNameFor`/`serverNicknamesProvider`), and renders `_buildMentionPanel` ABOVE the input bar (a Column child after `_TypingBar`, NOT an OverlayEntry). `_acceptMention` replaces `@query` with `@sentName ` (`publicNameForPeer`, never the local nickname the row may show). Cleared on send. Class `_MobileMentionCandidate`.

## DM Long-Press Context Menu

**File:** `lib/src/ui/mobile/tabs/mobile_chats_tab.dart` (`_showDmSheet`)
**Trigger:** `onLongPress` on a DM's `ConversationRow` in the Chats tab list.

### Actions (the desktop person menu's labels for a DM tile)
`HollowSheetTitle(name)`, then Mark as read (`markDmSeenLatest(master)`), Mute conversation / Unmute conversation (`notificationSettingsProvider.setDmEnabled`), Export conversation (`showExportArchiveDialog`, messageCount: 0), Hide from archive / Show in archive (`hiddenArchiveDmsProvider`), Copy user ID (the MASTER id). Rows are the tab's `_sheetRow` (same as the server sheet); failures toast through `_report`.

## Notification Levels (Server Settings)

The phone shows the desktop Notifications page (server level chips + `ChannelOverrideDropdown`) under `SettingsDensity(touch: true)`: wiki `ui_server_settings`. The old `_NotificationSection` is gone.

## Vault Files Tab (Archive)

**File:** `lib/src/ui/mobile/mobile_archive_page.dart` (`_MobileVaultFilesView`)
**Purpose:** Third inner pill tab in My Data (DMs | Channels | Vault).

### Layout
- When `recoveryPoolProvider` is active and not pending, shows the desktop `RecoveryPoolDashboard` widget directly (zero desktop-specific deps)
- Otherwise: "Join Recovery Pool" accent button (reuses `showJoinRecoveryPoolDialog`) + server list
- Server list: `_VaultServerSection` expandable per-server (auto-expands if files exist)
- Per-server: `_VaultFileRow` with file icon, name, size, shard progress bar, "X/Y" badge
- Badge colors: green (reconstructable), orange (partial), gray (no shards)
- Long-press on server header (or tap ellipsis icon): bottom sheet with Export Shards, Import Shards, Start Recovery Pool actions
- Shard export uses mobile file save pattern (temp dir → FFI → bytes → `FilePicker.saveFile(bytes:)`) on Android/iOS

## Mobile Call Screens — Audio Routing, Badges, Proximity, Wakelock, Screen Share

Implemented 2026-06 across `mobile_call_video_view.dart` (1:1) and `mobile_voice_channel_route.dart` (VC).

### Control rows (session 23: one row, `MobileCallControlRow`)
Mute, Deafen, Speaker (phones), Camera, Share, [Flip while the camera is on, phones], then End (DM; Cancel while ringing out) or Leave (room). Round 56 px buttons with the word UNDER each (`caption`, `textSecondary`); a seventh shrinks the row to 48, a narrow phone shrinks it to fit. Tones: rest = `hover` fill, on = `textPrimary` fill, muted/deafened = error 18%, End/Leave = error fill. The visible word is short ("Camera"), the semantics label says the purpose ("Turn on camera", "Leave the call", "Leave the room", "Leave the meeting").

### Share-audio volume (2026-07-17)
While you watch a share, a "Share volume" scrim button sits bottom-left on the live share (`MobileLiveShare`), opening `showShareVolumeSheet`: the received-share-audio volume slider (0 to 200%, persisted `shareAudioVolumeProvider`; 100% = -6 dB calibration, 200% = source loudness) and "Quieter when people talk" (`shareAudioDuckProvider`). Values flow through the `ShareAudioLevel` bus (see providers_voice_files.md).

### Audio routing + device picker (mobile-gated)
Defaults (#154, 0.14.3): every phone call starts loud, a 1:1 voice call included; Settings > Audio & video > "Start calls on the speaker" (`startCallsOnSpeakerProvider`, on by default, shown only where the device has an earpiece: `hasEarpieceProvider` asks `hollow/audio_hardware` `hasEarpiece` = iOS idiom phone / Android a TYPE_BUILTIN_EARPIECE output, so tablets and desktops have no row and no search hit) off sends a 1:1 VOICE call to the earpiece (`dmCallStartsLoud`, applied in `onConnected`). TRAP: the setting is read at `startCall`/`acceptCall` (`_readStartRoute`, invalidating a failed read), never in `CallNotifier.build`: the first frame builds the notifier before the message store opens, and a failed read sticks for the process (the row re-reads on open for the same reason). 1:1 video and VC join start loud whatever the switch says; camera-on mid-call auto-switches to speaker (DM `toggleVideo`, VC `toggleCamera`). A headset still wins every one of these (`preferLoudRoute`). Reset rules: `_cleanup` resets the route only for a call that reached media (`_ownsRoute`) and only with no voice room live (a ring declined inside a room used to drop the room to the earpiece); `onLocalLeft` skips its reset while a DM call is starting (accepting from a room). Tests: `test/call_speaker_default_test.dart`, `test/widget/start_calls_on_speaker_setting_test.dart`.

**IRON RULE — a connected headset ALWAYS beats the built-in loudspeaker (2026-08-15).** Every speaker decision goes through `AudioRoutes.preferLoudRoute()` (`core/services/audio_route.dart`), NEVER a bare `Helper.setSpeakerphoneOn(true)`: iOS's `overrideOutputAudioPort(.speaker)` OUTRANKS headphones and drags capture to the built-in mic with it, so the old speaker-on default left a headset user in silence (field bug). With a headset attached, "speaker on" degrades to `setSpeakerphoneOnButPreferBluetooth` (DefaultToSpeaker, no override — the loudspeaker still wins on unplug). Same guard exists natively in `AudioUtils setSpeakerphoneOn:` via `+hasExternalAudioRoute` (covers the plugin's own re-asserts) and on Android in `AudioSwitchManager.enableSpeakerphone` (audioswitch's `selectDevice` PINS the speaker, so a later hotplug never took over).

**Picker (`mobile_audio_route_sheet.dart` + `core/providers/audio_route_provider.dart`).** The speaker button is an audio-device button: plain toggle while only built-in routes exist, route sheet once a headset is attached (`hasExternalRoute`), long-press always opens the sheet; the icon shows the LIVE route (`audioRouteIcon` — `headset` for wired, so it doesn't collide with deafen's plain `headphones`). Routes are enumerated from `enumerateDevices()` — on iOS from `availableInputs` FIRST (an active override hides a headset from `currentRoute.outputs`, but its input port stays listed and carries the UID `setPreferredInput:` needs) plus a always-synthesized Speaker; on Android straight from audioswitch's device classes. Selecting on iOS clears the override THEN pins the input (output follows — iOS has no pick-an-output API); on Android it's `Helper.selectAudioOutput(kind)`. The active route is read from the platform (`hollowSelectedAudioOutput`, Hollow fork channel), never from our own last write, because the OS re-routes on its own; `onDeviceChange` drives the refresh. Tests: `test/audio_route_test.dart`.

**Route DURABILITY history:** below.

**Route DURABILITY (2026-07-20, device-confirmed):** iOS makes the route durable by baking it into libwebrtc's session template (`AudioUtils setSpeakerphoneOn:` sets `DefaultToSpeaker` + mode `videoChat`/`voiceChat` on `webRTCConfiguration` — audio-unit restarts then re-apply OUR route, not WebRTC's earpiece default) plus a native self-heal (`healSpeakerRouteIfClobbered`: any route change landing output on the RECEIVER while `_speakerOn` → re-assert; also fired from `startScreenAudioPlayer` so an incoming share can't drag audio to the earpiece). Since 2026-08-15 it heals the MIRROR case too — output pinned to the built-in speaker while a headset is attached = stale override, release it. Dart re-assert points: VC join re-asserts after `startAudio` + at +1200ms (the early set runs before the service exists); DM `toggleVideo` / VC `toggleCamera` re-assert at +1200ms after ANY camera flip. Full story: memory `feedback_mobile_call_audio_route`.

### Mute/deafen marks
Session 23: the phone uses the desktop's marks, the red mic-off beside the name (`MobileCallFace`, `CallPersonTile`). Data: VC = `peerAudioStates`; 1:1 = `CallState.isMuted/isDeafened/remoteMuted/remoteDeafened` (synced via the `audio_state` call signal, see providers_voice_files.md).

### Proximity + wakelock
**Proximity is GLOBAL (since 2026-06-21), not per-screen.** `CallProximityController` (`lib/src/ui/mobile/call_proximity_controller.dart`) — a pure side-effect `ConsumerWidget` mounted in `app.dart`'s mobile `Stack` (next to `MobileIncomingCallOverlay`, always alive) — watches BOTH `callProvider` and `voiceChannelProvider` and engages `proximity_sensor` screen-off whenever EITHER is in earpiece mode (active call/VC, no local/remote video; `_vcHasVideo` mirrors the VC route's `_hasVideo`). **Earpiece is decided by the ACTUAL route** (`audioRouteProvider.activeKind == earpiece`) since 2026-08-15, falling back to `!isSpeakerOn` only when the platform can't name it — headphones in a voice call leave that flag false while audio is nowhere near the ear, and the screen blanked at every passing object. This blanks the screen on ear-hold from ANY screen, not just the call sheet (the old per-screen `_syncProximity` only ran while that widget was built). Android needs WAKE_LOCK (present); iOS blanks natively while the events stream is subscribed. **Wakelock stays screen-scoped:** `_syncWakelock` in each call screen uses `wakelock_plus` (^1.5.2 — 1.6+ conflicts with file_picker via win32) to keep the screen on while video/screen share is displayed; disabled in dispose.

### Shares on the phone (session 23)
Opt-in (#38) on both screens: an offer is `MobileShareOffer` (a card in a room, "Sharing their screen" + Watch under the name in a DM, also over the video in a DM with a camera on, which used to hide it). Watching puts `MobileLiveShare` (`ShareTile` large: name, quality, Stop watching) on top with the people as a row of faces; tap it or Full screen for `MobileShareFullscreen` (landscape via `FullscreenMediaChrome` + `toggleForcedLandscape`, pinch zoom through `ZoomSurface`, which is `media_zoom_view.dart`'s re-anchoring viewer extracted; a tap toggles the controls, they fade after 2 s, Reduce motion keeps them). Your own share is never previewed (the phone would film itself): `MobileOwnShare` says who is watching and offers Stop sharing. The source-switch pill is gone. Starting a share on a phone opens `showMobileScreenShareSheet` (`mobile_screen_share_sheet.dart`): "Share your screen", a "Share audio" switch that starts OFF (Vitalik 2026-09-25, desktop's picker too) with the platform note under it (Android 10+ for audio; apps that block capture stay silent), Cancel + Share.

### PiP
In a DM with both cameras on, yours is a `CallPersonTile(strip)` in a corner you drag, clamped inside the video area. Its box takes the picture's shape (`MobileCallMetrics.pipFor`, read live off the renderer, rotation included): 90x160 upright, 160x90 wide, 90x120 or 120x90 for a 3:4 camera, 90x160 until the first frame. `test/widget/mobile_self_picture_test.dart`.

### Drag-to-minimize (2026-07)
Both call screens are wrapped in `MobileSheetDragToMinimize` (`mobile_sheet_drag.dart`): swipe down anywhere pulls the sheet with the finger (chat visible behind), release past 30% or a downward fling pops the route (the minimised call remains), otherwise it springs back. Mechanism = Cupertino back-swipe vertically: `onVerticalDrag*` drives the enclosing route's `TransitionRoute.controller` (`// ignore: invalid_use_of_protected_member` — no public API), guarded on `route.isCurrent && animation.isCompleted`, with `navigator.didStart/StopUserGesture`. Zero paint cost at rest (routes stay opaque); the labelled "Minimise the call" chevron remains the accessible path. Descendant gestures (InteractiveViewer pinch, PiP pan, buttons) win the arena where present.

### Speaking state + duration (2026-07 perf)
VAD speaking flags live in `speaking_provider.dart` (`callSpeakingProvider` record, `vcSpeakingProvider` Set) — NOT in CallState/VoiceChannelState (a flip used to rebuild both whole call Scaffolds 1-4x/sec). The avatar clusters are wrapped in scoped `Consumer`s watching those providers. Call/VC duration renders via `CallDurationText` (`ui/components/call_duration_text.dart`), a self-ticking leaf Text — the old per-second `setState` rebuilt the entire screen (and kept ticking while backgrounded). `_statusText`'s active branch returns '' (the duration widget takes over).

### Settings-tab relay stats gate (2026-07)
`relayStatsProvider` is autoDispose + lifecycle-gated; `_MobileOnlineCounter` and `_AboutTab` watch it ONLY while `mobileTabProvider == 3` (all four tabs stay mounted, so an ungated watch would poll from launch). Leaving the tab drops the last listener → poll timer disposes; re-entering re-creates it (immediate fetch).

## Mobile UX Hardening (2026-06)

One-pass fixes from the production-readiness audit:

- **Keyboard-aware dialogs (global):** `showHollowDialog` wraps every pageBuilder in `AnimatedPadding(MediaQuery.viewInsetsOf)` + `MediaQuery.removeViewInsets` (mirrors Flutter's Dialog). NEVER add viewInsets padding inside a dialog builder — double-pad. `HollowDialog` itself: full-width-minus-padding under 600px, content in `Flexible > SingleChildScrollView`, actions in `Wrap`.
- **Add friend** is a bottom sheet (`_AddFriendSheet` in mobile_friends_tab.dart): input + full-width "Send request" directly below, the temporary-nickname claim (`HowOthersAddYou`) under it. `isScrollControlled` + manual viewInsets bottom padding + SafeArea.
- **Send jump fix (mobile_chat_route.dart):** sending uses post-frame `_jumpToBottom()` (instant), never animated scrollTo — the animated path raced the chatProvider listener auto-scroll + the input bar collapsing after `clear()` (the iOS "jump for a second"). `_scrollToBottom` (incoming messages) is post-frame-safe with mounted/isAttached guards.
- **In-chat search (DM, channel, meeting):** results box sizes to `(visible height - keyboard) * 0.35` clamped 120–360 (was fixed 200px).
- **Inline edit:** `_startEditing` scrolls the editor to alignment 0.15 after a 300ms delay (post keyboard animation) so it's never hidden behind the keyboard.
- **Message actions sheet:** `isScrollControlled` + 85%-height cap + internal `SingleChildScrollView` (emoji grid clipped on short phones).
- **Toast position:** `HollowToast` bottom = 32 + keyboard inset + (width<600 ? 56 + viewPadding.bottom : 0) — floats above the nav bar and keyboard.
- **Minimised call:** no longer draggable (session 23): it spans the width 12 px in from each side above the nav bar, and its body opens the call.
- **Image crop:** portrait orientation lock while open (rotation reset the crop), decode capped at `targetWidth: 2048, allowUpscaling: false` (raw RGBA OOM guard).
- **Welcome dialog:** compact-aware minWidth + internal scroll.
- **iOS:** `audio` added to UIBackgroundModes (calls survive backgrounding).

### Accessibility — Reduce Motion + Larger Text (2026-06-25)

- **ALL mobile page pushes go through `hollowMobileRoute()`** (`lib/src/ui/mobile/mobile_page_route.dart`), NOT raw `MaterialPageRoute`/`PageRouteBuilder`. (Docs elsewhere in this file that still say "pushed as `PageRouteBuilder`" / `MaterialPageRoute(...)` are describing the pre-2026-06-25 code — the transition mechanism is now `hollowMobileRoute()` everywhere; the destination widgets are unchanged.) `hollowMobileRoute({builder, transition: slideRight|slideUp|fade, duration (default HollowDurations.normal), settings})` builds its own `_HollowPageRoute` and gates the transition duration on `ReduceMotionController.instance.isReduced` (`Duration.zero` when reduced). See "Pushed pages: swipe back" below. **Why it matters:** a raw `MaterialPageRoute`'s transition is governed ONLY by Flutter's built-in `MediaQuery.disableAnimations` (OS reduce-motion flag) — the in-app tri-state control couldn't stop it (On) nor force it back on (Off, when OS was on). Routing through `hollowMobileRoute()` makes `ReduceMotionController` the single authority: **On = instant, Off = animates even with OS reduce-motion on, Auto = follows OS.** Default `slideRight`; voice-channel/call routes use `slideUp`.
- **Noticeable one-shot animations (300ms+)** that hardcode their own durations also gate on `isReduced`: nav-bar glow `AnimatedPositioned` (`mobile_nav_bar.dart`), scroll-to-message `scrollTo` (`mobile_chat_route.dart` + both archive viewers), (the archive viewers' content swaps are instant now). `Future.delayed` LOGIC timers are NOT animations — left alone. Sub-200ms micro-fades intentionally left. Implicit `Animated*` using `HollowDurations.fast/normal/slow` already snap to zero via the controller.
- **Interface scale + chat text size (issue #20, 2026-07-26):** in-app display scaling on top of the OS setting. `UiScale` wraps the mobile Stack in `app.dart` (INSIDE `withClampedTextScaling`, so the text clamp still applies), capped at 1.5x on mobile — a 360dp phone lays out at 240dp there and the shell is verified to fit (`text_scale_overflow_test.dart` "Interface scale" group). `ChatTextScale` wraps the message list (via `reversedChatList`) and `_MobileInputBar`. Mobile has no title bar, so there is no `ZoomIndicator` escape hatch — the ceiling and the un-clippable Settings list are what keep it recoverable. Tablets (0.14.1): until the slider is moved the default comes from the screen (computed once, from the first display), shortestSide / 690 clamped 1.0..1.5 (`autoUiScaleFor`, wiki `providers_event_settings`), so a 13" iPad lays out like a ~690 pt screen instead of a giant phone.
- **Larger Text (P3 stage 1):** mobile text-scale cap raised to **2.0×** (`app.dart` `withClampedTextScaling(0.8, 2.0)`). Mobile chrome bars stay fixed-height but **cap their labels** with `MediaQuery.withClampedTextScaling(maxScaleFactor: 1.3, child: Text(...))` (tab-bar norm): `mobile_nav.dart` + `mobile_nav_bar.dart` nav captions. Mobile chat header (`mobile_chat_route.dart`) uses `Container(constraints: BoxConstraints(minHeight: 52))` to GROW. **NEVER wrap a full-width bar in a bare `ConstrainedBox(minHeight:)`** — it unbounds width and collapses the layout; put `constraints:` on the Container or cap the label. CI: `test/widget/text_scale_overflow_test.dart` pumps the mobile shell at 1.0×/1.5×/2.0× asserting no RenderFlex overflow.

### Pushed pages: swipe back (2026-09-24, full surface #154)

`hollowMobileRoute()` returns `_HollowPageRoute`, a `PageRoute` of its own (`mobile_page_route.dart`):
- `slideRight` pages slide in from the right with `HollowCurves.enter`; `slideUp` from the bottom; `fade` fades. Reduce motion = no transition (except that a swipe back still drags the page, since the finger drives it).
- **iOS only**, for `slideRight` pages: `_BackSwipeDetector` puts a 20 px strip on the leading edge (widened by a notch's padding, RTL-aware); a horizontal drag starting there drives the route's own controller (`_BackSwipe`), then pops on a fling or once a third of the width is travelled (`_kCommitShare`), or settles back (350 ms `fastEaseInToSlowEaseOut`). It respects `popGestureEnabled` (so a `PopScope` that refuses the pop, like an open members panel, blocks the swipe) and keeps `navigator.userGestureInProgress` until the settle lands. Android's system back gesture owns the edge there, so no strip.
- **Full-surface drags (#154), both platforms:** a page opts in with `HollowPageSwipe` (the channel page, the server page). Its `_PageDragRecognizer` claims a pointer only once the move is 1.5x wider than tall AND in a direction the page takes (`onlyAcceptDragOnThreshold`, so winning the arena by default never starts a drag early; the slop already moved counts, `DragStartBehavior.down`). Anything nearer the finger registers first and wins ties: a message long press, a vertical scroll, a sideways scroller inside a message. A `HollowPageSwipeExclusion` (the composer, the search bar) keeps a pointer away from it altogether. Toward the reading end = `_startBackSwipe`; the other way = `onSwipeLeft` (a `HollowSwipeDrive`, the members panel) or `swipeIn`.
- **Trap: navigating cancels every pointer down** (`NavigatorState._cancelActivePointers` after each push/pop), the dragging finger's too. So a drag can never push a page mid-drag: `HollowSwipeIn` (the server page's leftward drag back into the last channel) slides a PREVIEW (`MobileChannelPagePreview` in `mobile_chat_route.dart`: the page's real header with its trailing icons and glyph, the canvas under its wallpaper and the composer frame, inert) in the navigator's overlay while the page below takes the iOS parallax itself; on a release past a third (or a flick) it pushes the real route at exactly that progress (`_startsAt`) and lands it, else slides the preview out and pushes nothing.
- **Trap: the same cancel arrives as a RELEASE** when something else pushes mid-drag (the lock cover, a call screen, a dialog): the recognizer reports `onEnd`. `_SwipeInDrive.end` lands nothing once the host page is no longer current, so the new route stays on top (#154 review H1). The preview is a raw `OverlayEntry`, which the navigator re-stacks above every route it pushes, so it registers with `OverlayHosts` (dismiss = `release`) and the lock clears it before its cover rises.
- Only a finger or a pen moves a page (`supportedDevices` touch + stylus): a narrow desktop window runs the phone shell too, where a mouse drag selects or scrolls.
- `hollowMobileRoute(instant: true)` arrives without a transition (the server page slipped under a channel opened from elsewhere, a switcher replacement); it still leaves with one.
- The page below shifts 30% of the width to the left while covered, iOS style, through `delegatedTransition` (an instance tear-off, so two stacked Hollow pages never compare equal and the lower one still gets the parallax). Linear while the finger drives it, `HollowCurves.enter` otherwise.
- Pinned by `test/widget/mobile_back_swipe_test.dart` and `test/widget/mobile_page_swipe_test.dart` (both platforms: middle-of-page back, the third, long press, wandering vertical scroll, sideways scroller, composer, mouse, swipe-in preview and landing, a route pushed mid swipe-in, the lock clearing the preview, default arena win, instant push, Reduce motion); driven on the iOS Simulator and an Android emulator by `fleet/mobile_swipe_back.json` and `fleet/nav154_after_mobile.json` (wiki fleet_probe).

## MobileChatRoute reversed lists + lifecycle guards (2026-07-03)

Both mobile lists (`_buildDmMessages`, `_buildChannelMessages`) use the reversed-list model (see ui_chat_dm): reverse:true, newest = builder index 0, `chronoIndex = len-1-revIndex`, `_frozenLen` freeze-while-reading, instant `jumpTo(0,0)` maintenance. At-bottom lives in `_checkAutoScroll` (`minIndex <= 0` → `_isInAutoScrollZone` field; edge transitions release/set the freeze + mark seen). **At-bottom growth calls `_scrollToBottom()` (jump + `_markSeen`), never the bare jump** — bare jump left the seen pointer stale (ghost unread).

**`_routeDeactivated` guard:** the route sets a flag in `deactivate()`/clears in `activate()`. A popped route's `ref.listen` callbacks + positions callbacks still fire during the pop frame (banner taps pop the route mid-notification); `mounted` stays true on a deactivated element and `ref.read` there throws "deactivated widget's ancestor". The visibleChannels eviction listener, both growth listeners, and `_checkAutoScroll` all bail on the flag.

**File/image send parity (2026-07-10):** `_handleSend` (file branch) and `_stageVoiceMessage` insert an optimistic `addFileMessage` bubble (diskPath = the picker's local path) BEFORE the network send — desktop parity; previously the sender's bubble only appeared after the FileCompleted → DB-reload round-trip ("image takes seconds to show"). Both now route through `fileTransferProvider.sendFile` (NOT raw `network_api.sendFile`), gaining transfer progress state, video thumbnail pre-extraction, and the 34 MB size refusal (a file over it is left out with a notice since Hollow Share was removed, Nov 2026). Dedup by message_id absorbs the later FileCompleted reload. Chat image bubbles decode at display size (`cacheWidth` on `Image.file` in `file_attachment_widget.dart`; ResizeImage never upscales, fullscreen decodes full-res separately).

**Channel-open subscribe:** `initState` (channel branch) tells the node the channel opened (`subscribeChannelTopics`), route-level so EVERY entry (Chats tab, banner, push tap) gets the channel's relay ring catch-up. Since 0.14.1 the node keeps the room unfiltered, so every channel's posts arrive live whatever was opened (the Archive lists unopened channels; `couplings_gotchas`). Since 2026-07-03 this goes through `subscribeChannelTopics()` (`lib/src/core/services/channel_topic_service.dart`): never throws, retries ~30s until the node is up (a cold-start push tap opens the route BEFORE `start_node()` completes — a bare call crashed with an uncaught "Node is not running"), and carries a per-server sequence so a stale retry can't clobber a newer subscription (Rust `SubscribeChannels` REPLACES the per-server topic set). Same helper used by MobileShell push-tap, the in-app banner, and desktop `_subscribeActiveChannel`.

**Element reuse (2026-07-03 blink fix):** both mobile lists pass `findChildIndexCallback` (local `indexById` map: messageId → chrono index → `len-1-i`) to the VENDORED `scrollable_positioned_list` so row elements move across index slots instead of remounting on every arrival — see ui_chat_dm "Element reuse".

**Banner tap (MobileInChatBanner._onTap):** pop-then-push — chat routes carry `RouteSettings(name: MobileChatRoute.routeName)`; a DM tap `popUntil`s past any chat route before pushing, so chats never stack. A channel tap goes through `openMobileChannelOn` (#154), which lands it under its server's page (see "Server page"). Selection writes happen BEFORE the pop, and every chat-open `.then()` cleanup is GUARDED (`only clear if selection still equals what I set`) so the popped route's cleanup can't clobber the new chat.
