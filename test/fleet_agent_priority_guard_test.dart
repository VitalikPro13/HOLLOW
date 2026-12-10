/// The Windows fleet agent starts from a schtasks task, which runs at priority 7:
/// every peer it launched ran BelowNormal, Windows throttled them to the PC's
/// efficiency cores, and a peer sharing its screen stalled for seconds. The agent
/// raises itself to Normal before it starts anything (wiki `fleet_probe`).
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

void main() {
  test('the fleet agent runs at Normal priority before it serves a request', () {
    final src = File('scripts/fleet_remote_agent.ps1')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    final raise = src.indexOf(RegExp(
        r"^\s+if \(\$self\.PriorityClass -ne 'Normal'\) \{ \$self\.PriorityClass = 'Normal' \}$",
        multiLine: true));
    expect(raise, isNot(-1), reason: 'the agent no longer raises its priority');
    for (final later in [". (Join-Path \$PSScriptRoot 'fleet_lib.ps1')", 'Invoke-FleetPeerCommand']) {
      final at = src.indexOf(later);
      expect(at, isNot(-1), reason: '$later moved; recheck the order');
      expect(raise, lessThan(at), reason: 'the priority is raised after $later');
    }
  });
}
