import 'package:hollow/src/rust/api/storage.dart' as storage_api;

final _chains = <String, Future<void>>{};

/// Rewrites the setting [key] from what is stored when the edit runs, one edit
/// per key at a time, and returns what is stored after it. Two writers of one
/// setting (the launch's migration of stored picks, an import or a new
/// ringtone from the open shell) then never write back a value read before
/// the other's change. [edit] returns null to leave the setting as it is.
Future<String?> editSetting(
    String key, String? Function(String? stored) edit) {
  final run = (_chains[key] ?? Future<void>.value()).then((_) async {
    final stored = await storage_api.loadSetting(key: key);
    final next = edit(stored);
    if (next == null || next == stored) return stored;
    await storage_api.saveSetting(key: key, value: next);
    return next;
  });
  _chains[key] = run.then((_) {}, onError: (_) {});
  return run;
}
