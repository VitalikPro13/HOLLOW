import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/rust/api/crdt.dart';

/// File extensions the chat renders inline (images / GIFs / videos) — the
/// only attachment types a media-only channel accepts. Mirrors the Rust
/// ingest gate (is_image_mime || video mime); GIFs convert to animated WebP.
const kMediaOnlyExtensions = {
  'png', 'jpg', 'jpeg', 'gif', 'bmp', 'webp', // images
  'mp4', 'webm', 'mov', 'mkv', 'avi', 'm4v', // videos
};

/// Human label for a slow-mode interval in seconds ('Off', '30s', '5m', '1h').
String slowModeDurationLabel(int secs) {
  if (secs <= 0) return 'Off';
  if (secs < 60) return '${secs}s';
  if (secs < 3600) return '${secs ~/ 60}m';
  return '${secs ~/ 3600}h';
}

/// Compact remaining-time label for a mute ('3d 4h', '2h 10m', '45m', '30s').
String formatMuteRemaining(Duration d) {
  if (d.inDays >= 1) return '${d.inDays}d ${d.inHours % 24}h';
  if (d.inHours >= 1) return '${d.inHours}h ${d.inMinutes % 60}m';
  if (d.inMinutes >= 1) return '${d.inMinutes}m';
  return '${d.inSeconds}s';
}

/// When the newest of one author's [posts] began. An album is one post, begun by
/// its first file, as Rust `slow_mode.rs` judges it.
DateTime? newestPostStart(Iterable<({DateTime at, String? albumId})> posts) {
  final albums = <String, ({DateTime first, DateTime last})>{};
  DateTime? newest;
  void begun(DateTime at) {
    if (newest == null || at.isAfter(newest!)) newest = at;
  }

  for (final p in posts) {
    final id = p.albumId;
    if (id == null || id.isEmpty) {
      begun(p.at);
      continue;
    }
    final held = albums[id];
    albums[id] = (
      first: held == null || p.at.isBefore(held.first) ? p.at : held.first,
      last: held == null || p.at.isAfter(held.last) ? p.at : held.last,
    );
  }
  for (final a in albums.values) {
    begun(a.last.difference(a.first) > kAlbumSpan ? a.last : a.first);
  }
  return newest;
}

/// When the local user may next post in a slow-mode channel, given when their last
/// post began ([newestPostStart]), DERIVED from the rows in memory (never ephemeral
/// widget state, so it survives channel switches and cannot drift from the Rust gate).
/// Null = none.
DateTime? slowModeReadyAfter(DateTime? lastOwn, int slowSecs) {
  if (slowSecs <= 0 || lastOwn == null) return null;
  final ready = lastOwn.add(Duration(seconds: slowSecs));
  return ready.isAfter(DateTime.now()) ? ready : null;
}

/// Input-bar banner for the local user's mute, or null when not muted
/// (including a stale record whose expiry has already passed).
String? muteBannerText(MutedMemberFfi? mute) {
  if (mute == null) return null;
  if (mute.permanent) return 'You are muted on this server';
  final expires = DateTime.fromMillisecondsSinceEpoch(mute.expiresAtMs);
  final remaining = expires.difference(DateTime.now());
  if (remaining.isNegative) return null;
  return 'You are muted on this server: ${formatMuteRemaining(remaining)} left';
}
