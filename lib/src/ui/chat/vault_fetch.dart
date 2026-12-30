import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;

const kVaultFetchFailed =
    "Couldn't get the file from other members. Try again later.";

// How a failed vault download ends in Rust's words (`vault_ops.rs`), pinned by
// `test/vault_fetch_test.dart`.
const kVaultAuthorOffline = 'author offline';
const kVaultAuthorHasNone = 'author has no copy';

/// Why a vaulted file did not come, for the person who asked. [name] sent it;
/// null when it was us.
String vaultFailureLine(String error, String? name) {
  final offline = error.endsWith(kVaultAuthorOffline);
  if (!offline && !error.endsWith(kVaultAuthorHasNone)) {
    return kVaultFetchFailed;
  }
  if (name == null) {
    return 'This device no longer has the file, and too few others do.';
  }
  return offline
      ? '$name is offline, and too few others have this file. Try again later.'
      : '$name no longer has this file, and too few others do.';
}

/// [vaultFailureLine] with the sender [author], a master id, named.
String vaultFailureLineFor(
    ProviderContainer container, String error, String? author) {
  if (author == null || author.isEmpty) return vaultFailureLine('', '');
  final mine = container.read(identityProvider).peerId == author;
  return vaultFailureLine(
      error,
      mine
          ? null
          : displayNameForPeer(
              container.read(profileProvider)[author], author));
}

/// How one download of a vaulted file ended: with its [path], with the
/// [error] it failed for, or with neither when nobody waits for it any more.
typedef VaultFetch = ({String? path, String? error});

/// The node reports how every download ends; this long without a word from it
/// the download is over all the same. Longer than the node's own patience.
const Duration kVaultIdle = Duration(seconds: 150);

/// Waits for the vaulted file [contentId] while [wanted]: from the cache, from
/// its holders, or from the member who sent it, as the node decides.
///
/// [onWaiting] is called once it turns out not to be here already. [asked] is
/// false when the node already pulls it, and [before] the download's state then: an earlier try's failure is no answer to this one.
Future<VaultFetch> fetchFromVault(
  ProviderContainer container, {
  required String serverId,
  required String contentId,
  required bool Function() wanted,
  void Function()? onWaiting,
  bool asked = true,
  VaultFileStatus? before,
}) async {
  container
      .read(vaultStatusProvider.notifier)
      .onDownloadAsked(serverId, contentId);
  VaultFileStatus? status() =>
      container.read(vaultStatusProvider)[serverId]?.activeDownloads[contentId];
  Iterable<FileTransferState> landed() => container
      .read(fileTransferProvider)
      .values
      .where((t) => t.contentId == contentId);
  // An earlier download's path may name a file the cache has dropped since.
  final old = asked ? landed().toList() : const <FileTransferState>[];
  if (asked) {
    before = status();
    final cached = await crdt_api.vaultDownloadFile(
      serverId: serverId,
      contentId: contentId,
    );
    if (cached.isNotEmpty) return (path: cached, error: null);
  }
  // The media budget and "Clear cached server files" say nothing when they take
  // a rebuild, so its old path would pass for the answer.
  container.read(fileTransferProvider.notifier).forgetGoneRebuild(contentId);
  onWaiting?.call();
  const beat = Duration(milliseconds: 500);
  var last = before;
  var quiet = Duration.zero;
  while (quiet < kVaultIdle) {
    await Future<void>.delayed(beat);
    if (!wanted()) return (path: null, error: null);
    for (final t in landed()) {
      final path = t.diskPath;
      if (path == null || path.isEmpty) continue;
      if (old.any((o) => identical(o, t))) continue;
      return (path: path, error: null);
    }
    final now = status();
    if (identical(now, last)) {
      quiet += beat;
      continue;
    }
    if (now?.phase == 'failed') return (path: null, error: now?.error ?? '');
    last = now;
    quiet = Duration.zero;
  }
  return (path: null, error: '');
}
