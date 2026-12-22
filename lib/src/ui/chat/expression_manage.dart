import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../core/providers/server_settings_provider.dart';
import '../../core/providers/settings_place_provider.dart';
import '../../core/providers/shell_tab.dart';
import '../mobile/mobile_server_settings_route.dart';
import '../mobile/tabs/mobile_settings_tab.dart';

/// Where a picker's Manage button leads: a tab of Settings > Stickers, GIFs &
/// emotes, or the server's own Emotes & stickers page.
enum ExpressionManageTarget { stickers, gifs, emotes, serverStickers }

/// What a picker calls for Manage. Null hides every Manage button (a host with
/// nowhere to go, or a widget test).
typedef ExpressionManage = void Function(ExpressionManageTarget target);

ExpressionsTab? _tabOf(ExpressionManageTarget target) => switch (target) {
      ExpressionManageTarget.stickers => ExpressionsTab.stickers,
      ExpressionManageTarget.gifs => ExpressionsTab.gifs,
      ExpressionManageTarget.emotes => ExpressionsTab.emotes,
      ExpressionManageTarget.serverStickers => null,
    };

/// Desktop: Settings on the right tab, or the server's settings. Closing
/// Settings returns to the chat underneath.
void openExpressionManageDesktop(
    ProviderRead read, ExpressionManageTarget target, String? serverId) {
  final tab = _tabOf(target);
  if (tab == null) {
    if (serverId != null) {
      openServerSettings(read, serverId, page: ServerSettingsPage.emotes);
    }
    return;
  }
  read(expressionsTabProvider.notifier).state = tab;
  openSettings(read, category: SettingsCategory.expressions);
}

/// Phone: the page pushed over the chat, so back returns to it.
void openExpressionManagePhone(BuildContext context, WidgetRef ref,
    ExpressionManageTarget target, String? serverId) {
  final tab = _tabOf(target);
  if (tab == null) {
    if (serverId != null) {
      MobileServerSettingsRoute(serverId: serverId)
          .openPage(context, ref, ServerSettingsPage.emotes);
    }
    return;
  }
  ref.read(expressionsTabProvider.notifier).state = tab;
  openMobileSettingsPage(context, SettingsCategory.expressions);
}
