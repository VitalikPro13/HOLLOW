# ChannelSidebar -- Channel List and Navigation

Primary source: `lib/src/ui/shell/channel_sidebar.dart`

The ChannelSidebar is the 240px left-hand panel that shows either the server channel list (when a server is selected) or the DM friends list (home mode). It is the central navigation surface for selecting channels and peers.

## ChannelSidebar -- Top-Level StatelessWidget

`file:ChannelSidebar` extends `StatelessWidget`. It receives two complete sets of props: one for home/DM mode and one for server mode. The widget decides which content to display based on whether `selectedServer` is null.

**Home mode props:**
- `peers` -- `Map<String, PeerInfo>` of online peers
- `chatHistory` -- `Map<String, List<ChatMessage>>` for DM history
- `selectedPeerId` -- currently selected DM peer (nullable)
- `nodeStatus` -- `NodeStatus` enum (connected/disconnected)
- `onPeerSelected` -- `ValueChanged<String>` callback
- `lastMessage` -- `ChatMessage? Function(String)` for last message preview
- `formatTime` -- `String Function(DateTime)` for timestamp display

**Server mode props:**
- `selectedServer` -- `ServerInfo?` (null means home mode)
- `channels` -- `Map<String, ChannelInfo>` channel map
- `selectedChannelId` -- currently selected channel (nullable)
- `onChannelSelected` -- `ValueChanged<String>` callback
- `onCreateChannel` -- `VoidCallback` for channel creation
- `onOpenSettings` -- `VoidCallback` for server settings
- `canManageChannels` -- `bool` permission gate for create channel button
- `channelLayoutJson` -- `String` JSON array defining category/separator/channel ordering

**Layout props:**
- `width` -- `double?`, default `240`. Pass null on mobile to fill available space. The shell passes `ref.watch(channelSidebarWidthProvider)` (issue #54) so the seam on the sidebar's right edge drags it; the split view's right pane still pins 200. The shell also passes `edgeBorder: false`: that seam paints the divider itself since 2026-08-21, and a border here too would put a second line 6px inside the first. The split view's `_RightPaneSidebar` has no seam and keeps the default `true`. The column's CONTENTS are wrapped in `PanelScale`, so channel names, icons and avatars zoom with `panelScaleProvider` while the column keeps its slot.
- `dockMode` -- `bool`, default `false`. When true and no server is selected, the entire sidebar renders as `SizedBox.shrink()` (invisible).
- `showUserBar` -- `bool`, default `true`. When false (dock layout), the `UserBar` at the bottom is hidden.

## Build Method -- Dual Mode

The `build()` method first checks `dockMode && selectedServer == null` -- if true, returns `SizedBox.shrink()` immediately. This is how the dock layout hides the sidebar when the user is on the home dashboard.

The sidebar has no startup animation of its own (the shell fades in as one piece; see wiki ui_shell_layout, Startup Fade).

The main container is a `Container` with `hollow.surface` background color, a right `BorderSide` (vertical divider), and — inside a `LayoutBuilder`, which measures the column so the banner header can size itself against it — a `Column` of:
1. Header (server name or "Direct Messages")
2. Content area (`_ServerContent` or `_HomeContent`)
3. `VoiceChannelPanel` (always present, self-hides when not in a voice channel)
4. `UserBar` when `showUserBar`

Switching between Home and a server, or between servers, is instant: no `AnimatedSwitcher` on the header or the content. Each mode's content widget still carries a `ValueKey` (`ValueKey('server-${serverId}')` / `ValueKey('home')`) so its state resets per server.

## Header Area -- Server Name, Icons, and DM Label

`file:ChannelSidebar._buildHeader(context, hollow, bannerHeight)` has two shapes:

**No banner** (always in home/DM mode, and for servers with no banner bytes): a 48px-high `Container` with a bottom border, keyed `ValueKey('header-$label')`.

**Banner header** (issue #25): a `SizedBox` of `bannerHeight`, keyed `ValueKey('header-$label-${banner.hash}')` so a re-upload rebuilds the header even when the label is unchanged. Holds the `AnimatedGifImage` under a bottom-up scrim, with the name + action row overlaid. The image stops `HollowSpacing.xs` short of the header's bottom (#182, 0.15): a header bottom that falls between two physical pixels (a restored window gives `bannerHeaderHeight` a fractional value; any display scale but 1) is drawn half by the image and half by the scrim, and the banner showed through as a bright line that read as a gap above the channel list. The last rows are scrim over the sidebar surface, the same colour as the list below. `test/widget/banner_header_seam_test.dart` paints a bright banner at fractional heights and scales and reads the pixels around the edge. The phone's folding server header (`mobile_server_route.dart`) insets its image the same way; `mobile_server_page_test` checks it at part-folded heights and phone scales.

**`bannerHeaderHeight(available)` — why the banner height is not a constant (issue #37, 2026-07-31).** The interface zoom lays the app out at `viewport / scale`, so raising the zoom does not just magnify the sidebar, it SHORTENS it: on 1080p the sidebar column is ~905 logical px at 100% but only ~401 at 200%. A flat 120px banner therefore went from 13% of the column to 30%, and stacked with the voice panel over half the sidebar was chrome — which is why the reported 200% screenshot fits three channels. The function returns `min(120, max(72, available * 0.22))`; 120/0.22 ≈ 545, so it is INERT at any normal desktop height and engages only on a genuinely short column. Guarded by `test/widget/banner_header_test.dart`.

Inside either shape is a `Row` containing:

1. A plain `Text` showing either the server name or "Direct Messages" (text scale clamped at 1.3). Uses `HollowTypography.subheading`, `FontWeight.w600`, with `TextOverflow.ellipsis`.

2. **Server-only action icons** (conditionally rendered when `selectedServer != null`):
   - **Invite people** -- `LucideIcons.userPlus` (16px). Tapping constructs the web-form invite `webServerInviteLink(serverId)` (`https://hollow.anonlisten.com/join#server={id}` — clickable anywhere, renders as a Join card in-app) and calls `showInviteDialog(context, link, serverId)`.
   - **Files & storage** -- `LucideIcons.hardDrive` (16px). Tapping opens Server settings on its Files & storage page (`openServerSettings(read, serverId, page: ServerSettingsPage.storage)`); the storage dashboard dialog is gone (2026-09-26).
   - **Server settings** -- `LucideIcons.settings` (16px). Tapping calls `onOpenSettings`.

Each icon is wrapped in `HollowTooltip` > `HollowPressable` with `borderRadius: hollow.radiusMd` and `padding: HollowSpacing.xs`. Icon color is `hollow.textSecondary`.

## _ServerContent -- Channel List Display

`file:_ServerContent` extends `StatefulWidget`. Props: `hollow`, `serverId`, `channels`, `selectedChannelId`, `onChannelSelected`, `onCreateChannel`, `canManageChannels`, `channelLayoutJson`.

The `_ServerContentState.build()` method calls `_buildLayoutItems()` to produce a `List<Widget>` of channel tiles, category headers, and separators. It then checks `hasCategories` (whether any `_CategoryHeader` was produced):

- **No categories:** Shows a fallback `HollowSectionHeader('Text channels', dense: true)` whose `action` is the `+` "Create channel" button (gated by `canManageChannels`), then a `Divider`, then the items `ListView`.
- **Has categories:** Skips the fallback header and goes straight to the `ListView`.

If `items` is empty, shows a centered "No channels" text instead of the `ListView`.

The `ListView` has vertical padding of `HollowSpacing.xs`.

## Channel Layout -- _buildLayoutItems()

`file:_ServerContentState._buildLayoutItems()` renders the **EFFECTIVE** layout, not the stored one:

```dart
final layout = effectiveLayoutFrom(_getParsedLayout(), w.channels);
```

`_getParsedLayout()` caches `parseLayoutJson(channelLayoutJson)` and only re-parses when the JSON string changes. `effectiveLayoutFrom` (`core/providers/channel_provider.dart`) is the ONE normalisation shared with the sidebar's context menus and the Channels settings editor: the stored layout, minus references to channels that no longer exist (or that this user cannot see), plus every channel missing from it appended in sidebar order (alphabetical by name).

The loop tracks `currentCategory` (nullable string) and switches on the sealed `LayoutItem` type:

**`CategoryItem`** -- adds a `_CategoryHeader` and sets `currentCategory` to its name so subsequent channels know their parent. The header is passed `layoutIndex: index`, the position **in the effective layout**, which is the identity its context menu edits by.

**`SeparatorItem`** -- resets `currentCategory` to null. Adds a horizontal `Divider` wrapped in `Padding` (horizontal `HollowSpacing.lg`, vertical `HollowSpacing.sm`).

**`ChannelItem`** -- looks the channel up in the `channels` map (a miss means the map changed mid-frame; normalisation already dropped dead ids). Computes `collapsed` from `currentCategory` (the category's layout index) plus `_categoryCollapsedState`, renders `_VoiceChannelTile` or `_ChannelTile`, and wraps it in `_AnimatedChannelTile` with `visible: !collapsed` and a `ValueKey('ach-$channelId')`.

**Why effective and not stored (issue #61).** The sidebar used to walk the raw JSON and then append the leftover channels in a SECOND loop, after the pass that tracks `currentCategory`. Two bugs followed, and both read as "the category does not really contain its channels":

- A channel appended below a trailing category was drawn under it but carried no category, so collapsing the category left it on screen.
- A stored layout holding a dead channel id shifts every index after it once normalisation drops the reference. The category menu edits by INDEX and resolves that index against the normalised layout, so a sidebar handing out stored indices would have edited the neighbouring item. (Issue #61 shipped exactly such an id: `create_channel` returned the literal string `"pending"`.)

**Channels left out of the list (#137).** The rows come from `shownLayout(base, all, shown)`, which gives each row its index in the layout over ALL channels: menus edit by that index, and an index counted over the shown rows renamed or deleted the wrong category. So `ChannelSidebar` takes `allChannels` beside `channels`. A category left empty by hiding NSFW channels goes too (its name would tell); one emptied by access keeps its header. Marked rows carry `NsfwBadge`, and `HiddenChannelsLine` ("2 NSFW channels hidden") closes the list and opens Settings, Network. The split view's right pane reads `shownServerChannelsProvider` and leaves a channel it no longer lists.

`test/sidebar_effective_layout_guard_test.dart` fails the build if either channel list (this one or `mobile/tabs/mobile_chats_tab.dart`) hand-rolls a second normalisation again. `firstTextChannelInLayout` walks the same effective layout, so "the first channel in the sidebar" cannot drift from what the sidebar draws.

## Category Folding -- Collapsible Headers

Category collapsed state is stored in a **module-level** `Map<String, bool>` called `_categoryCollapsedState`. This persists across widget rebuilds and server switches within the same app session. It is keyed `serverId#layoutIndex` (`_categoryKey`), never by the name: two categories may share a name, and keyed by name they folded together (and a "Text" category folded in every server at once). Reordering categories moves a fold with the position, not the name. Test `test/widget/sidebar_duplicate_category_test.dart`.

`file:_CategoryHeader` extends `StatefulWidget`. Props: `hollow`, `name`, `onToggle` (nullable `VoidCallback`), plus what its right-click menu needs: `layoutIndex` (position in the effective layout -- categories are addressed by POSITION, never by name, since duplicate names are legal), `serverId`, `layoutJson` and `canManage`. Secondary tap opens `showCategoryMenu` (`shell/channel_context_menus.dart`).

`file:_CategoryHeaderState` reads `_categoryCollapsedState[_key] ?? false` (server and `layoutIndex`) to determine the collapsed state. The widget renders a `HollowPressable` (subtle mode) containing:
- An `AnimatedRotation` chevron: `LucideIcons.chevronDown` (10px). When collapsed, rotates -0.25 turns (90 degrees clockwise, pointing right). When expanded, rotation is 0.
- The category name exactly as the user typed it (no uppercase), `HollowTypography.label`, single line with ellipsis.

Tapping toggles `_categoryCollapsedState[_key]` and calls both `setState()` (to rebuild the header's chevron) and `widget.onToggle?.call()` (to trigger `setState()` on `_ServerContentState`, which rebuilds the channel list and updates visibility).

Padding: `fromLTRB(HollowSpacing.sm + 2, HollowSpacing.md, HollowSpacing.sm, HollowSpacing.xs)`.

## _AnimatedChannelTile -- Category Collapse Animation

`file:_AnimatedChannelTile` extends `StatelessWidget`. Props: `visible` (bool), `child` (Widget).

Uses `_AnimatedHeight` (an `AnimatedSize` from the top edge) with `HollowDurations.fast` and `HollowCurves.enter`; under Reduce motion it returns the bare child, because an `AnimatedSize` at a zero duration resizes inside its own layout and trips a debug assert on every change. When `visible` is true, the child renders at natural height. When false, forces `SizedBox(height: 0)` containing `SizedBox.shrink()`. The `AnimatedSize` smoothly transitions the height to zero, creating a folding animation.

Alignment is `Alignment.topCenter` so the collapse visually shrinks from the bottom.

## _ChannelTile -- Text Channel Rendering

`file:_ChannelTile` extends `ConsumerWidget`. Props: `channel` (ChannelInfo), `serverId`, `isSelected` (bool), `onTap` (VoidCallback).

**Unread and mute checks:**
- `isMuted` = `notificationSettingsProvider.notifier.isChannelMuted(serverId, channelId)` -- checks if the channel's effective notification level is `NotificationLevel.nothing`.
- `hasUnread` = `!isSelected && !isMuted && unreadProvider.notifier.isChannelUnread(serverId, channelId)` -- only shows unread indicator when the channel is NOT currently selected and NOT muted.

**Visual rendering:**
- Outer padding `evenListRowPadding(context, inset: HollowSpacing.sm, vertical: HollowSpacing.xxs)`: the desktop scroll gutter (10 px, `HollowScrollBehavior`) already insets the right, so the row gives it back and the selected pill sits evenly (10/10 desktop, 8/8 touch). The Home friend and request rows use the same helper.
- `HollowPressable` with `subtle: true`, `borderRadius: hollow.radiusMd`.
- Background: `hollow.accentMuted` when selected (a flat fill, the ONE selected-row treatment), `backgroundColor: null` otherwise. Hover: `hollow.elevated`.
- A plain `DefaultTextStyle` (not animated: a weight tween shifts the name's width every frame): selected or unread channels use `hollow.textPrimary` + `FontWeight.w600`; otherwise `hollow.textSecondary` + `FontWeight.w400`.

**Row contents:**
- Channel icon: `LucideIcons.hash` for text channels, `LucideIcons.volume2` for voice (18px). Color follows the same selected/unread logic as text.
- Channel name with `TextOverflow.ellipsis`.
- Unread dot: 8x8 `Container` with `hollow.accent` color, `BoxShape.circle`. Only rendered when `hasUnread` is true.


## _VoiceChannelTile -- Voice Channel Rendering and Participants

`file:_VoiceChannelTile` extends `ConsumerStatefulWidget`. Props: `channel` (ChannelInfo), `serverId`, `onChannelSelected` (`ValueChanged<String>`).

This widget has significantly different behavior from text channel tiles:

**State management in `_VoiceChannelTileState`:**
- `_leavingPeers` -- `Set<String>` tracking peers currently animating out (kept in tree until animation finishes).
- `_prevParticipants` -- `Set<String>` of the previous frame's participant set, used for diffing to detect departures.

**Connection state:**
- `isConnected` -- true when `voiceChannelProvider.currentServerId` matches `serverId` AND `currentChannelId` matches the channel.
- `participants` -- `vcState.getParticipants(serverId, channelId)` returns the current set of peer IDs in this voice channel.

**Leave detection:**
Each build compares `_prevParticipants` with current `participants`. Any peer in `_prevParticipants` not in `participants` is added to `_leavingPeers`, and every current participant is removed from it. The `visible` list follows `_order` (the order last drawn), keeping every id still a participant or still leaving, then appends new arrivals. A leaving row fades where it stood, and a peer back mid-fade keeps their place even though the room lists them last.

**Trap (#211, fixed after 0.15.2):** a peer who rejoins before their fade-out finished must leave `_leavingPeers` at once. Before the fix they were listed twice under one `ValueKey` (a debug-only assert, silent in release), both rows faded, and the survivor sat at opacity 0: a blank gap holding the person's slot for as long as they stayed. Fades freeze while the sidebar still builds under an opaque route (the fullscreen call or share stage mutes its tickers), so a leave and rejoin while someone watched a share fullscreen was enough. A minimized window stops builds too, so it never saw the leave. `test/widget/vc_rejoin_row_visible_test.dart`.

**Tap behavior:**
- If already connected to this voice channel, tapping calls `onChannelSelected(channelId)` to select it in the main pane (for viewing voice channel text chat).
- If NOT connected, tapping calls `voiceChannelProvider.notifier.joinChannel(serverId, channelId)` to join the voice channel.

**Visual rendering:**
- Same outer padding as `_ChannelTile`.
- `HollowPressable` row with `LucideIcons.volume2` (18px, accent color when connected, textSecondary otherwise) + channel name.
- Connected = the same flat `hollow.accentMuted` fill as a selected text channel.

**Participant list:**
Below the channel row, an `_AnimatedHeight` container (bare under Reduce motion) (duration: `HollowDurations.normal`, `Curves.easeOutCubic`) holds a `Column` of `_AnimatedParticipantRow` widgets. The column is left-padded by `HollowSpacing.sm + 2 + 18 + HollowSpacing.sm` to align under the channel name (past the volume icon).

Each participant row has `ValueKey('vp-$peerId')` and passes `leaving: _leavingPeers.contains(peerId)`. When a leave animation completes, `onLeaveComplete` removes the peer from `_leavingPeers` via `setState()` (guarded by `mounted` check).

**Names (#184, 0.15):** a participant row (`_VoiceParticipantRow`) names the person as the member list does, through `ref.serverName(serverId, master)` (`server_provider.dart`): the server nickname, else the local nickname, profile name or short id, each watched, so a rename shows at once. Rows are keyed by the routable DEVICE id; the name collapses to the master first. The same helper names the call stage tiles and shares (`VcCallStageSource`), the voice room preview, the Home rail's room cards, the phone's room list (`_VoicePeople`) and the user menu's title when it has a server (`userMenuEntries`). A meeting (`conf:`) has no member list and keeps profile names. `test/widget/vc_server_nickname_test.dart`.

**Moving a person (#109, `ui/shell/voice_move.dart`):** the person's menu carries "Move to" (`moveToMenuItem`, every surface with `UserMenuSurface.voice`, so the stage tiles and the phone's long press too), and on a computer the row is a `VoiceSeatDraggable` while the whole room is a `VoiceSeatTarget`. Which rooms take the person is the NODE's answer (`voiceMoveRoomsProvider` -> `voice_move_rooms`), never worked out here: a room lights up only when it is in that answer, and "Move to" is absent when it is empty. A move targets the DEVICE in the row, never the person. A room named the server's AFK room wears an "AFK" badge, on the phone list too.

## _AnimatedParticipantRow -- Fade In/Out for Voice Participants

`file:_AnimatedParticipantRow` extends `StatefulWidget` with `SingleTickerProviderStateMixin`. Props: `child`, `leaving` (bool), `onLeaveComplete` (nullable VoidCallback).

Uses an `AnimationController` whose duration is set to `HollowDurations.fast` as each fade starts (zero under Reduce motion), so a live Reduce motion change reaches rows already on screen.

**Init behavior:**
- If `leaving` is true at init, the controller starts at 1.0 and reverses. When reverse completes, calls `onLeaveComplete`.
- If not leaving, the controller forwards from 0.0 to 1.0 (fade in).

**Update behavior:**
When `leaving` transitions from false to true (via `didUpdateWidget`), starts reverse animation and calls `onLeaveComplete` when done. When it transitions back to false (the peer returned mid-fade), it forwards from where it stopped; that cancels the reverse's `TickerFuture`, so the removal callback never fires for a peer who is back.

Renders as `FadeTransition(opacity: _controller, child: child)`.

## _VoiceParticipantRow -- Individual Participant Display

`file:_VoiceParticipantRow` extends `ConsumerWidget`. Props: `peerId`, `serverId`, `channelId`.

**Device→master collapse (2026-07-15, memory vc-participant-display-master-collapse):** `peerId` is the ROUTABLE WS sender — a DEVICE id for multi-device peers (including our own row). The row computes `master = deviceLinkProvider.identityOf(peerId)` and uses `master` for the avatar and profile/nickname lookups ONLY; every audio/media/volume lookup stays keyed on the raw routable `peerId`.

**State reads:**
- Profile display name via `displayNameForPeer(profiles[master], master)` (resolution: local nickname > profile display name > short peer ID).
- `vcState` from `voiceChannelProvider`.
- `localPeerId` (master) from `identityProvider`; `myDevice` from `localDevicePeerIdProvider`.

**Self detection:** `isSelf = peerId == localPeerId || peerId == myDevice` — deliberately NOT `sameIdentity`: a sibling device of ours in the same channel counts as remote (it has its own mute/camera state).

**Audio state detection:**
For self, reads `vcState.isMuted` and `vcState.isDeafened` directly. For remote peers, reads `vcState.getPeerAudioState(peerId)`.

**Media state detection:**
- `speaking` -- self: `vcLocalSpeakingProvider` (a plain bool); remote: `vcSpeakingProvider` membership-select on `peerId`. **Never test the set for ourselves** -- it is keyed by the ROUTABLE DEVICE id while this row may hold the MASTER id, so a self membership test silently missed (issue #37).
- `isScreenSharing` -- self: `vcState.isScreenSharing`; remote: `vcState.peerScreenSharing[peerId] ?? false`.
- `isCameraOn` -- self: `vcState.isCameraOn`; remote: `vcState.peerCameraOn[peerId] ?? false`.

**Row layout:**
- `SpeakingRing.dense` wrapping `HollowAvatar` (`kVoiceParticipantAvatarSize` = 22px) -- the speaking cue is a ring in the person's own name colour, drawn OUTSIDE the avatar's edge and costing ZERO layout (see "Voice Activity Indicator" below). It replaced a trailing teal `_SpeakingDot` in 2026-07: the cue sits on the thing it identifies and a long display name cannot push it out of view.
- Display name in `HollowTypography.label` (13px), `hollow.textSecondary`, with ellipsis overflow.
- Trailing status icons (all `kVoiceParticipantIconSize` = 14px, with `HollowSpacing.xxs` left padding each):
  - Screen sharing icon -- `LucideIcons.monitor`, green. Conditionally rendered.
  - Camera icon -- `LucideIcons.video`, `hollow.accent`. Conditionally rendered.
  - Muted icon -- `LucideIcons.micOff`, `hollow.error`. Conditionally rendered.
  - Deafened icon -- `LucideIcons.headphones`, `hollow.error`. Conditionally rendered.

**Sizing rationale (issue #37, 2026-07-31):** these were 18px avatar / `caption` (11px) / 12px icons — the smallest thing in the app, sitting directly under a 14px channel name and beside 28px/12px member-panel rows. The interface zoom cannot correct that: it multiplies every size by the same factor, so 11-next-to-14 stays 11-next-to-14 at 200%. It was a RATIO problem inside the panel, not a scaling one. The constants live at the top of `channel_sidebar.dart` and are guarded by `test/widget/banner_header_test.dart`.

**Right-click volume popup:**
For remote peers (`isRemote`), `GestureDetector.onSecondaryTapUp` calls `_showVolumePopup()`.

## Volume Popup -- Per-Peer Volume Control

`file:_VoiceParticipantRow._showVolumePopup()` creates a raw `OverlayEntry` positioned at the right-click location. It includes:

1. A full-screen tap-away barrier (`GestureDetector` with `HitTestBehavior.opaque`).
2. A `Material` card at the click position with `hollow.elevated` background, `hollow.radiusMd` border radius, elevation 4.
3. Inside: a `StatefulBuilder` containing a `Row` with:
   - Volume icon (`LucideIcons.volume2`, 12px).
   - `Slider` (width 110, height 24) ranging 0.0 to 2.0 (200% max volume). Custom `SliderThemeData` with accent colors, 2px track height, 4px thumb radius, 8px overlay radius.
   - Percentage label (e.g., "150%") in a 28px-wide `Text`.

The slider's `onChanged` calls `voiceChannelProvider.notifier.setPeerVolume(peerId, v)` to apply the volume change immediately.

**Note:** This uses raw `OverlayEntry` which is flagged as problematic inside `SelectionArea` per project conventions. However, this popup appears on right-click within the sidebar (not inside a `SelectionArea`), so it is acceptable here.

## Voice Activity Indicator

REMOVED 2026-07 (issue #37): the trailing teal `_SpeakingDot` is gone. Since the call surfaces pass (sessions 22 and 23) there is ONE speaking cue everywhere, `SpeakingRing` (`lib/src/ui/call/speaking_ring.dart`): a ring in the person's own name colour (yours the accent), painted OUTSIDE its child with a gap, so a flip never re-lays anything out. `SpeakingRing.dense` (1.5/1.5) on this sidebar's 20 px avatars, the default (2/2) on tiles, `SpeakingRing.large` (3/3) on the phone's big call avatar. `components/speaking_border.dart` (`SpeakingBorder`, `SpeakingOverlayRing`, `SpeakingAvatarOutline`) is deleted.

## _HomeContent -- DM Friends List

`file:_HomeContent` extends `ConsumerWidget`. Props: `hollow`, `peers`, `selectedPeerId`, `nodeStatus`, `onPeerSelected`, `lastMessage`, `formatTime`.

**Friend categorization:**
Watches `friendsProvider` and splits friends into three lists:
- `accepted` -- `status == 'accepted'`.
- `pendingIncoming` -- `status == 'pending' && direction == 'incoming'`.
- `pendingOutgoing` -- `status == 'pending' && direction == 'outgoing'`.

**Accepted friends sorting:** Online first (present in `peers` map), then alphabetical by `peerId`.

**Layout structure (`Column`):**
1. "Add friend" button -- `HollowButton.outline` with `LucideIcons.userPlus`, full width (`expand: true`). Tapping opens the Friends Manager on its Add tab (`showFriendsManager(addFriend: true)`).
2. Divider.
3. Pending section (conditional, only if `hasPending`):
   - `HollowSectionHeader('Pending', dense: true, count: incoming + outgoing)`.
   - `_PendingRequestTile` for each incoming request (with accept/reject buttons).
   - `_PendingRequestTile` for each outgoing request (with clock icon, no action buttons).
   - Bottom divider.
4. `HollowSectionHeader('Friends', dense: true, count: accepted.length)`.
5. Friends list (`Expanded`):
   - If empty and no pending: empty state with `LucideIcons.users` (48px, 30% opacity), "No friends yet" heading, "Add a friend by their peer ID" caption.
   - Otherwise: `ListView.builder` rendering `PeerCard` for each accepted friend. Each `PeerCard` receives: `peerId`, `isSelected`, `isEncrypted` (from peer info, defaults false), `isOnline` (presence in peers map), `lastMessage`, `formatTime`, `onTap`.

## Add Friend Dialog (removed)

`_SidebarAddFriendDialog` is gone (design language session 24): the sidebar's button opens the Friends Manager's Add tab, so there is one add-friend form (wiki `ui_home_dashboard`).

## _PendingRequestTile -- Friend Request Display

`file:_PendingRequestTile` extends `ConsumerWidget`. Props: `hollow`, `peerId`, `direction` ('incoming' or 'outgoing'), `onAccept` (nullable), `onReject` (nullable).

Watches `profileProvider` and resolves display name via `displayNameFor()`.

**Layout:** `Container` with `hollow.elevated` background, `hollow.radiusMd` border radius. Row contains:
- `HollowAvatar` (28px) with profile avatar.
- Name column: display name (13px body) + subtitle ("Wants to be friends" for incoming, "Request sent" for outgoing, 10px caption).
- **Incoming actions:** check icon (`LucideIcons.check`, `hollow.success`) and X icon (`LucideIcons.x`, `hollow.error`), each in `HollowPressable`. Tap calls `onAccept`/`onReject` which delegate to `friendsProvider.notifier.acceptRequest()`/`rejectRequest()`.
- **Outgoing display:** clock icon (`LucideIcons.clock`, 14px, `hollow.textSecondary`) with no interactive action.

## Unread Dot Indicators

Unread state is tracked per-channel via `unreadProvider`. The `_ChannelTile` uses `.select()` for granular rebuilds: `ref.watch(unreadProvider.select((s) => s.isChannelUnread(serverId, channelId)))` — only rebuilds when THIS channel's unread state changes. Mute check uses `ref.watch(notificationSettingsProvider.select((s) => s.isChannelMuted(serverId, channelId)))`. The unread dot is suppressed when:
- The channel is currently selected (`isSelected`).
- The channel is muted.

The dot itself is an 8x8 circle filled with `hollow.accent`. It appears at the right end of the channel tile row.

When a channel is selected (via `onChannelSelected`), the shell's callback calls `unreadProvider.notifier.markChannelSeen(serverId, channelId, latestId)` to clear the unread state.

## Channel Selection Logic

Text channel selection is straightforward: tapping a `_ChannelTile` calls `onTap`, which is wired by `_ServerContentState` to `onChannelSelected(channel.channelId)`. In the shell's `_buildChannelSidebar()`, this sets `selectedChannelProvider.notifier.state`, updates `lastChannelPerServerProvider` (remembers last channel per server), and marks the channel as read.

Voice channel selection differs: tapping a `_VoiceChannelTile` either joins the voice channel (if not already connected) or selects it as the active channel in the main pane (if already connected). A join first asks `confirmVoiceRoomSwitch` (`shell/voice_room_switch.dart`): "Switch voice room?" appears when `voiceSwitchLeavesPeople` is true (you are in another room with someone else in it; the DEVICE-keyed participant set is checked minus both your master and device ids) or when you sit in a meeting's call (alone too, #192). Moving from an empty voice room, or into the room you are in, never asks; meetings ask more (wiki `ui_dialogs`, `confirmMeetingVoiceSwitch`). The prompt has a "Don't ask again" toggle (`showHollowConfirm(optOutLabel:, onOptOut:)`, saved only with a confirm) and the setting "Ask before switching voice rooms" (Audio settings, "Voice rooms" section; `askBeforeVoiceSwitchProvider`, key `voice_switch_ask`, default ON, local to the device) turns it back on (#106). The same call guards every voice join on desktop and phone (this tile, the room preview's Join in `voice_channel_pane.dart`, Home's Active Now in `home_rail.dart`, the phone Chats tab). A failed join toasts "Couldn't join the voice room". Voice channels do NOT appear as "selected" in the text-channel sense -- their highlight comes from the `isConnected` state tied to `voiceChannelProvider`.

## Permission Gating -- Create Channel Button

The "+" button for creating channels is gated by `canManageChannels`. This prop is computed in the shell:
```
canManageChannels: selectedServer != null &&
    (ref.watch(myPermissionsProvider(selectedServer.serverId)).whenOrNull(
        data: (perms) => (perms & Permission.manageChannels) != 0) ?? false)
```
The button only appears when the fallback "Text channels" header is shown (no categories in layout). When categories are present, there is no create channel button in the sidebar -- but since issue #61 the right-click menus cover that case (see below).

## Context Menus (issue #61)

Built in `lib/src/ui/shell/channel_context_menus.dart` on the shared `showHollowMenu` primitive. Before this, everything except "create channel" lived in Server Settings > Channels on desktop, while mobile could already long-press a channel and rename, re-gate or delete it.

Every one of them is opened through **`ContextMenuTarget`** (`hollow_menu.dart`), never a bare `onSecondaryTapUp`: it handles the right click AND adds Menu / Shift+F10 while the row has keyboard focus plus a "Show menu" `CustomSemanticsAction`. `test/context_menu_keyboard_route_guard_test.dart` fails the build on a regression.

**Channel tile** (`_ChannelTile` and `_VoiceChannelTile`, both gained a `canManage` prop and an `onSecondaryTapUp` wrapper): Mark as read, Mute/Unmute, Rename, Visibility, Who can post, Temporary access, Delete. Visibility and Who-can-post are drill-in submenus offering the three tiers (`accessTierLabel`: Everyone / Moderator and above / Admin and above, trailing hint `accessTrailing`) plus the label gate (`showAccessLabelPicker(gate:, target: '#x')`, trailing hint "Opt-in" when a cosmetic label is on it); picking a plain tier on a label-gated channel still confirms, because it widens access: `confirmClearLabelGate` ("Stop using labels here?", "Anyone at Moderator and above can see #x, not only people with its labels.", confirm "Open to everyone" / "Open to <tier>"), shared with the phone sheet. Rename = `renameChannelFlow` (a `promptForName` that stays open while the rename runs, keeps the typed name on failure, toasts "Channel renamed" on the root overlay); Delete = `confirmDeleteChannel` (wiki `ui_server_settings`). Both are shared with the phone sheet. Voice tiles omit Mark as read, Mute and Who can post -- a channel with no messages has no read state to clear and no posting gate. Since #71 (2026-09-10) the other three surfaces follow the same rule: the desktop channels tab, the mobile server-settings channel editor and the mobile long-press sheet show Visibility and Temporary access for a voice channel and hide Who can post (Rust consults the posting gate for messages and files only).

**Category header** (`_CategoryHeader`, which gained `layoutIndex` / `serverId` / `layoutJson` / `canManage`): Collapse/Expand, Create channel here, Rename, Set access for all channels, Delete. Categories are addressed by **layout POSITION, never by name** -- duplicate names are legal. "Create channel here" works because `showCreateChannelDialog`'s `onCreated` now hands back the new channel id, so it can be placed inside the category instead of landing unsorted at the bottom.

**Sidebar background** (a `Consumer` + `ContextMenuTarget` with `HitTestBehavior.opaque` wrapping the list): Mark server as read, Create channel, Create category, Invite people, Server settings. `_ServerContent` gained `onOpenSettings` for it.

**Voice participant row** (`_VoiceParticipantRow`, issue #61 phase 3): opens the shared USER menu with the per-peer volume slider as its first row. It used to open that slider and nothing else. See `ui_member_panel.md`.

**DM tiles** in home mode (`PeerCard`, `sidebar/peer_card.dart`) open the same user menu with the `dmTile` surface. See `ui_member_panel.md`.

`markServerRead` lives in `lib/src/ui/shell/server_context_menus.dart` so the strip menus can use the same definition. The shared name prompt is `promptForName` in `components/hollow_dialog.dart` (autofocus, Enter submits, `onSubmit` runs inside the dialog with the error on the field, `validator`, `maxLength`, `allowEmpty`).

### Whose layout an edit writes
A layout op replaces the whole layout for every member, and Rust cannot tell a wrong one from a right one, so the menus must edit the server they were opened on:
- The menus take the caller's `ref`, and the two list providers resolve in ITS scope. A category dialog can outlive its pane (the split view shortcut works under it), so the layout notifier is taken when the menu opens: with the pane gone it refuses with `kChannelListGone` instead of a used-after-dispose error. A sidebar for a server that is not the selected one goes inside `ForeignServerSettingsScope`.
- `ChannelLayoutNotifier.mutate` refuses a write whose loaded list or layout is another server's, or not read yet; the dialog stays open and says so.
- A category's index is its place in the effective layout over ALL channels (`shownLayout(base, allChannels, shown)`; `ChannelSidebar.allChannels`), because that is what `mutate` edits. Counting only the listed rows made staff who cannot see one channel edit the wrong category.
- Tests: `test/widget/split_view_server_test.dart` (the real shell, two servers), `test/channel_layout_mutation_test.dart`.

**What 0.10.1 to 0.15.2 did.** A category created, renamed or deleted, or "Create channel here", in the right pane wrote the LEFT server's layout (or, with a direct message on the left, the category names of the server open before it) into the right server. Its members then hold the other server's category names, order and channel ids (each starts with the first 8 characters of that server's id), never its channel names or posts. (By reading: from 0.4.0 to 0.11.1 "Save" in the settings dialog the right pane opened did a smaller version: it kept the right server's categories, dropped its channels from them and added the left server's channel ids.) On screen they see those categories empty, with every channel of their own under the last one, sorted by name. By hand: delete or rename the foreign categories, make the old ones again and drag the channels back (the sidebar menus or Server settings, Channels); a server template exported earlier brings names and order back (Overview, Import template), but it also DELETES channels made since the export and puts back its name, icon and description. No screen shows an earlier layout. The old op stays in the members' databases (`crdt_ops`): folded but outranked until the owner's device writes a checkpoint, stored unapplied (dormant) until the next one, then deleted (a person's own ops stay 30 days longer on their own devices). A checkpoint comes at the earliest an hour after the last one, once anything but pins and lock moves has changed (`cadence_op`), and never while no owner device is on, so there is no fixed date. Nothing in the app reads the old op back: the lost-device review can put a layout back, but only one written by a device its member marked lost.

Management rows appear only with `Permission.manageChannels`; Rust re-checks every op regardless. Layout edits go through `ChannelLayoutNotifier.mutate` -- never a direct `updateChannelLayout` (see `providers_server.md`). "Set access for all channels" shares `runCategoryBulkAccess` with the settings editor, so the two cannot disagree about what a category contains.

Deleting a category removes only the header; its channels survive and become uncategorised.

## DockMode Behavior

When `dockMode` is `true`:
- If `selectedServer == null`, the entire sidebar returns `SizedBox.shrink()` -- it is completely invisible. The dock layout shows the home dashboard instead.
- If a server is selected, the sidebar renders normally but with `showUserBar: false` (the user bar lives in the dock's bottom bar instead).
- In the shell, the dock layout adds the sidebar (plus its seam) only while `selectedServerId` is non-null; it appears and leaves instantly.

## Right-Pane Sidebar for Split View

`file:_RightPaneSidebar` (in `hollow_shell.dart`) is a `ConsumerWidget` that creates a second `ChannelSidebar` instance for the right pane of the split view. Key differences from the primary sidebar:

- **Width:** 200px (narrower than the primary 240px).
- **dockMode:** `true`.
- **showUserBar:** `false`.
- **Channel loading:** it sits in a `ForeignServerSettingsScope` (`server_settings_place.dart`), which overrides `channelListProvider`, `channelLayoutProvider` and `visibleChannelsProvider` with copies for the right server and reloads them on every change to it, and when `serverChannelsProvider` is read again (a lapsed grant sends no server event). The sidebar AND its menus read those, so an edit is always built on the right server's own list, and an optimistic edit shows at once. Do not draw this list from `shownServerChannelsProvider`: it reads the store, so it never shows an optimistic edit.
- **Leaving a channel:** as the main pane does, once its channel leaves the list (hidden as NSFW, access lost, deleted). An empty list that was never read moves nothing.
- **Channel selection:** Calls `splitViewProvider.notifier.setRightChannel(channelId)` instead of the global `selectedChannelProvider`.
- **Settings:** `openServerSettings(ref.read, serverId)`, the settings place over both panes, in a scope of its own for that server (`ui_server_settings`).
- **Home mode props:** All zeroed out (`peers: const {}`, `chatHistory: const {}`, etc.) since the right pane is server-only.
- **Permission check:** Same `myPermissionsProvider` + `Permission.manageChannels` check as the primary sidebar.
- Hides entirely when no server is selected (`selectedServerId == null` returns `SizedBox.shrink()`).

## VoiceChannelPanel Integration

`const VoiceChannelPanel()` is placed between the content area and the user bar in the sidebar column. It is always in the tree but self-hides when the user is not in a voice channel. When active, it shows the current voice channel name, connection state, and control buttons (mute, deafen, camera, screen share, disconnect). See `lib/src/ui/shell/voice_channel_panel.dart` for details.

## ChannelInfo Model

Defined in `lib/src/core/models/channel_info.dart`. Fields:
- `channelId` -- unique ID string
- `name` -- display name
- `category` -- nullable string (not used directly for layout; layout JSON handles categorization)
- `channelType` -- `ChannelType.text` (default) or `ChannelType.voice`
- `visibility` -- string, default `'everyone'` (UI filtering for channel modes)
- `posting` -- string, default `'everyone'` (UI filtering for who can post)

## Shell Integration -- _buildChannelSidebar Helper

`file:HollowShellState._buildChannelSidebar()` is the factory method in `hollow_shell.dart` that wires all callbacks and provider reads into a `ChannelSidebar` instance. Key wiring:

- `onPeerSelected`: resets share/archive tab state, sets `selectedPeerProvider`, marks DM as read via `unreadProvider.notifier.markDmSeen()`, switches mobile tab to chat (tab 1).
- `onChannelSelected`: sets `selectedChannelProvider`, updates `lastChannelPerServerProvider`, marks channel as read, switches mobile tab to chat.
- `onCreateChannel`: calls `showCreateChannelDialog(context, serverId)`.
- `onOpenSettings`: in split view, opens a dialog; otherwise toggles `serverSettingsOpenProvider`.
- `canManageChannels`: computed from `myPermissionsProvider` watching `Permission.manageChannels` bit.

Used in three places:
1. Classic mode -- 240px width, `dockMode: false`.
2. Dock mode -- 240px width, `dockMode: true`, present only while a server is selected.
3. Mobile mode -- `width: null` (fills available space), `dockMode: false`.

## Animation Summary

| Element | Animation | Duration | Curve |
|---|---|---|---|
| Category chevron | `AnimatedRotation` | `HollowDurations.fast` | `HollowCurves.enter` |
| Channel fold | `AnimatedSize` | `HollowDurations.fast` | `HollowCurves.enter` |
| Participant fade | `FadeTransition` | `HollowDurations.fast` | linear |
| Participant list resize | `AnimatedSize` | `HollowDurations.normal` | easeOutCubic |
| Speaking dot | `AnimatedOpacity` | `HollowDurations.fast` | default |

Header and content switches, the selected-row fill and the text style are NOT animated.
