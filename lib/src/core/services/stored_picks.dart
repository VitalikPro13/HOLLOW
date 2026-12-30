import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:hollow/src/core/providers/archive_provider.dart'
    show kImportedArchivePathsSetting;
import 'package:hollow/src/core/providers/settings_provider.dart'
    show kRingtonePathSetting;
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/core/services/setting_edits.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:path/path.dart' as p;

/// The launch's sweep of plaintext a killed or older app left outside the
/// data root, before anything can pick or stage. Until the picks an earlier
/// version stored by path are kept ([keepPicksStoredBeforeThisVersion]), only
/// Save stages go: those picks lie in the folders the rest empties. The same
/// while a large send an earlier run left may read its pick again
/// ([settleStoredPicks] sweeps then).
Future<void> sweepAtLaunch() async {
  if (await PickedCopies.storedPicksKept() &&
      !await PickedCopies.sendsHoldPicks()) {
    await PickedCopies.sweep();
    await sweepStaleSaveStages();
  } else {
    await sweepStaleSaveStages(stagesOnly: true);
  }
}

/// Once the database is open and before the shell opens on it: the first
/// launch's [keepPicksStoredBeforeThisVersion], then every kept pick no
/// setting names goes, and every picker copy no unfinished large send reads.
/// True when the settings may have changed, so the caller reads them again.
Future<bool> settleStoredPicks() async {
  final changed = await keepPicksStoredBeforeThisVersion();
  await _sweepAroundSends();
  final named = await _namedPicks();
  if (named != null) await PickedCopies.sweepKept(named);
  return changed;
}

/// Tells Rust where this run's picker folders are: the row of a large send
/// names its pick relative to them. Before anything reads or writes one.
Future<void> namePickFolders() async {
  final folders = await PickedCopies.pickFolders();
  node_api.storageNodePickFolders(
      documents: folders.documents, temp: folders.temp);
}

/// The files Rust's unfinished large sends read; null when it cannot be asked,
/// so nothing is judged unneeded.
Future<List<String>?> _sendSources() async {
  try {
    return [
      for (final s in await node_api.storageNodeLargeSends()) s.path ?? '',
    ];
  } catch (_) {
    return null;
  }
}

/// The sweep [sweepAtLaunch] held back for the large sends an earlier run
/// left, sparing the picks they read and what this run picked meanwhile.
Future<void> _sweepAroundSends() async {
  if (!await PickedCopies.storedPicksKept() ||
      !await PickedCopies.sendsHoldPicks()) {
    return;
  }
  final sources = await _sendSources();
  if (sources == null) return;
  await PickedCopies.sweep(spareThisRun: true, spare: sources);
  await sweepStaleSaveStages();
  if (sources.isEmpty) await PickedCopies.clearSendMark();
}

/// Every pick a setting names, as this run finds it; null when a setting
/// cannot be read, so nothing is judged unnamed.
Future<List<String>?> _namedPicks() async {
  try {
    final ring = await storage_api.loadSetting(key: kRingtonePathSetting);
    final raw =
        await storage_api.loadSetting(key: kImportedArchivePathsSetting);
    final archives = raw == null || raw.isEmpty
        ? const <String>[]
        : (jsonDecode(raw) as List).cast<String>();
    return [
      if (ring != null && ring.isNotEmpty) PickedCopies.resolveStored(ring),
      for (final a in archives) PickedCopies.resolveStored(a),
    ];
  } catch (_) {
    return null;
  }
}

/// Once per install, with the database open: every setting that names a pick
/// by the path the picker gave it through 0.15.2 (the ringtone, the imported
/// archives) is sealed into the data root and its entry rewritten, and then
/// the sweep this launch held back runs, sparing what this run picked
/// meanwhile. True when it ran. If a pick could not be kept, nothing is marked
/// and nothing swept, and the next launch tries again; after
/// [kStoredPickTries] such launches that pick's entry goes (the person is told
/// through [takeStoredPicksNotice]) and the sweep takes its plain copy.
Future<bool> keepPicksStoredBeforeThisVersion() async {
  if (await PickedCopies.storedPicksKept()) return false;
  String? failedRing;
  final failedArchives = <String>[];
  final ring = await storage_api.loadSetting(key: kRingtonePathSetting);
  if (ring != null && ring.isNotEmpty) {
    final kept = await PickedCopies.keepStored(ring,
        alsoSwept: takenByStaleSweep, ringtone: true);
    if (kept.failed) {
      failedRing = ring;
    } else if (kept.path != ring) {
      await _swapRingtone(ring, kept.path);
    }
  }
  final raw = await storage_api.loadSetting(key: kImportedArchivePathsSetting);
  for (final path in _archiveList(raw) ?? const <String>[]) {
    final one =
        await PickedCopies.keepStored(path, alsoSwept: takenByStaleSweep);
    if (one.failed) {
      failedArchives.add(path);
    } else if (one.path != path) {
      await _swapArchive(path, one.path);
    }
  }
  if (failedRing != null || failedArchives.isNotEmpty) {
    if (await PickedCopies.noteFailedSettle() < kStoredPickTries) return true;
    // Fail closed: the plain copy outside the root is never spared for good.
    if (failedRing != null) await _swapRingtone(failedRing, null);
    for (final path in failedArchives) {
      await _swapArchive(path, null);
    }
    _notice = storedPicksDroppedMessage(
      ringtone: failedRing != null,
      archives: [for (final a in failedArchives) p.basename(a)],
    );
  }
  final sending = await PickedCopies.sendsHoldPicks()
      ? await _sendSources()
      : const <String>[];
  await PickedCopies.markStoredPicksKept();
  // Unread, they may read any of the copies: the next launch looks again.
  if (sending == null) return true;
  await PickedCopies.sweep(spareThisRun: true, spare: sending);
  await sweepStaleSaveStages();
  return true;
}

/// Launches a stored pick may fail to be kept before its entry goes.
const kStoredPickTries = 3;

String? _notice;

/// What the launch gave up keeping, for the person once; null when nothing.
String? takeStoredPicksNotice() {
  final notice = _notice;
  _notice = null;
  return notice;
}

/// The notice for picks [keepPicksStoredBeforeThisVersion] gave up on.
@visibleForTesting
String storedPicksDroppedMessage(
    {required bool ringtone, required List<String> archives}) {
  final parts = <String>[
    if (ringtone)
      "Hollow couldn't keep your ringtone after the update, so calls ring "
          'with the default sound. You can pick it again in Settings.',
    if (archives.length == 1)
      "Hollow couldn't keep the archive ${archives.single} after the update, "
          'so it was removed from Imported. You can load it again.',
    if (archives.length > 1)
      "Hollow couldn't keep ${archives.length} imported archives after the "
          'update, so they were removed from Imported. You can load them again.',
  ];
  return parts.join(' ');
}

List<String>? _archiveList(String? raw) {
  if (raw == null || raw.isEmpty) return const [];
  try {
    return (jsonDecode(raw) as List).cast<String>().toList();
  } catch (_) {
    // Unreadable: nothing in it is judged, kept or rewritten.
    return null;
  }
}

/// The ringtone setting moved from [from] to [to] (none when null), unless
/// it names something else by now.
Future<void> _swapRingtone(String from, String? to) => editSetting(
    kRingtonePathSetting, (stored) => stored == from ? (to ?? '') : null);

/// The archive list's entry [from] replaced by [to] (dropped when null), in
/// the list as stored now: an archive imported meanwhile stays.
Future<void> _swapArchive(String from, String? to) =>
    editSetting(kImportedArchivePathsSetting, (raw) {
      final list = _archiveList(raw);
      final at = list?.indexOf(from) ?? -1;
      if (list == null || at < 0) return null;
      to == null ? list.removeAt(at) : list[at] = to;
      return jsonEncode(list);
    });
