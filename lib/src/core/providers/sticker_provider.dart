import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../rust/api/gifs.dart' as gifs_api;
import '../../rust/api/stickers.dart' as stickers_api;
import '../../rust/api/storage.dart' as storage_api;
import '../build_variant.dart';
import 'gif_provider.dart';

/// Sticker state: the personal vault, a server's replicated set, and the KLIPY
/// sticker catalog. Bytes are NOT here: a sticker's image rides the same
/// content-addressed rail as emotes and GIFs. Everything below is metadata.

/// The user's personal sticker vault, pack-major and in upload order. A failed
/// read is an error, never an empty vault.
final personalStickersProvider =
    FutureProvider<List<stickers_api.PersonalSticker>>(
        (ref) => stickers_api.listPersonalStickers());

/// A server's sticker set (CRDT-replicated metadata), invalidated on
/// `ServerUpdated`. A failed read is an error, never an empty set.
final serverStickersProvider =
    FutureProvider.family<List<stickers_api.ServerSticker>, String>(
        (ref, serverId) => stickers_api.getServerStickers(serverId: serverId));

/// Authoring caps, read from Rust rather than mirrored: `[per server, per
/// pack, packs, vault total, label chars]`.
final stickerLimitsProvider = Provider<StickerLimits>((ref) {
  try {
    final l = stickers_api.stickerLimits();
    return StickerLimits(
      perServer: l[0],
      perPack: l[1],
      packs: l[2],
      vaultTotal: l[3],
      labelChars: l[4],
    );
  } catch (_) {
    // Pre-bridge-init (widget tests): shapes the UI, never a security bound
    // — Rust refuses anything over the real limits regardless.
    return const StickerLimits(
      perServer: 50,
      perPack: 120,
      packs: 50,
      vaultTotal: 600,
      labelChars: 32,
    );
  }
});

@immutable
class StickerLimits {
  final int perServer;
  final int perPack;
  final int packs;
  final int vaultTotal;
  final int labelChars;

  const StickerLimits({
    required this.perServer,
    required this.perPack,
    required this.packs,
    required this.vaultTotal,
    required this.labelChars,
  });
}

/// Session RAM cache over the KLIPY sticker FFI, the GIF catalog's twin.
///
/// Subclassing [GifCatalog] rather than copying is deliberate: its class body
/// holds the wrapper whose `whenComplete` BLOCK body is load-bearing.
class StickerCatalog extends GifCatalog {
  StickerCatalog({super.online});

  @override
  Future<gifs_api.GifPage> fetchPage(String query, int page, String rating) =>
      query.isEmpty
          ? stickers_api.stickerTrending(page: page, rating: rating)
          : stickers_api.stickerSearch(
              query: query, page: page, rating: rating);

  @override
  Future<List<String>> fetchCategories() => stickers_api.stickerCategories();
}

final stickerCatalogProvider = Provider<StickerCatalog>(
    (ref) => StickerCatalog(online: ref.watch(onlineCatalogsProvider)));

const _kRecentsSettingKey = 'sticker_recents';
const _kMaxStickerRecents = 48;

/// One recently sent sticker: its BYTES are a local content-addressed blob, so
/// unlike the GIF library there is no media URL to store or re-authorize.
@immutable
class RecentSticker {
  final String hash;
  final int w;
  final int h;

  const RecentSticker({required this.hash, required this.w, required this.h});

  Map<String, Object?> toJson() => {'h': hash, 'w': w, 'y': h};

  /// Tolerant per row — one unreadable entry must not take the list with it.
  static RecentSticker? fromJson(Object? raw) {
    if (raw is! Map) return null;
    final hash = raw['h'];
    final w = raw['w'];
    final h = raw['y'];
    if (hash is! String || !RegExp(r'^[0-9a-f]{64}$').hasMatch(hash)) {
      return null;
    }
    if (w is! int || h is! int || w < 1 || h < 1 || w > 4096 || h > 4096) {
      return null;
    }
    return RecentSticker(hash: hash, w: w, h: h);
  }

  @override
  bool operator ==(Object other) =>
      other is RecentSticker && other.hash == hash && other.w == w &&
      other.h == h;

  @override
  int get hashCode => Object.hash(hash, w, h);
}

/// Recently sent stickers, newest first, persisted in the encrypted settings
/// store (local-only; never CRDT or wire state).
class StickerRecentsNotifier extends Notifier<List<RecentSticker>> {
  @override
  List<RecentSticker> build() => const [];

  /// Called from the shell's post-unlock boot sequence (the store opens there).
  Future<void> loadCached() async {
    try {
      final raw = await storage_api.loadSetting(key: _kRecentsSettingKey);
      if (raw == null || raw.isEmpty) return;
      final decoded = jsonDecode(raw);
      if (decoded is! List) return;
      state = decoded
          .map(RecentSticker.fromJson)
          .whereType<RecentSticker>()
          .take(_kMaxStickerRecents)
          .toList();
    } catch (_) {
      // Non-fatal: an unreadable list just starts empty.
    }
  }

  void noteUsed(RecentSticker sticker) {
    final next = [
      sticker,
      ...state.where((s) => s.hash != sticker.hash),
    ];
    if (next.length > _kMaxStickerRecents) {
      next.removeRange(_kMaxStickerRecents, next.length);
    }
    state = next;
    _persist();
  }

  void remove(String hash) {
    state = state.where((s) => s.hash != hash).toList();
    _persist();
  }

  void clear() {
    state = const [];
    _persist();
  }

  /// Fire-and-forget: losing a recents write is not worth blocking a send, and an
  /// un-awaited FFI future needs .catchError or it reaches the zone crash handler.
  void _persist() {
    try {
      storage_api
          .saveSetting(
              key: _kRecentsSettingKey,
              value: jsonEncode(state.map((s) => s.toJson()).toList()))
          .catchError((_) {});
    } catch (_) {}
  }
}

final stickerRecentsProvider =
    NotifierProvider<StickerRecentsNotifier, List<RecentSticker>>(
        StickerRecentsNotifier.new);

const _kLastTabSettingKey = 'sticker_last_tab';

/// The tab the sticker picker was last left on, so it reopens where the user
/// left it. Stored as the enum's bare NAME rather than its index: an index
/// silently re-points the moment the enum gains or reorders a case, and an
/// unknown name reads back as null, which the picker resolves to its default.
class StickerLastTabNotifier extends Notifier<String?> {
  @override
  String? build() => null;

  /// Called from the shell's post-unlock boot sequence, alongside recents.
  Future<void> loadCached() async {
    try {
      final raw = await storage_api.loadSetting(key: _kLastTabSettingKey);
      if (raw == null || raw.isEmpty) return;
      state = raw;
    } catch (_) {
      // Non-fatal: an unreadable value just falls back to the default tab.
    }
  }

  void noteTab(String name) {
    if (state == name) return;
    state = name;
    // Fire-and-forget, same as recents: an un-awaited FFI future needs
    // .catchError or the rejection reaches the zone crash handler.
    try {
      storage_api
          .saveSetting(key: _kLastTabSettingKey, value: name)
          .catchError((_) {});
    } catch (_) {}
  }
}

final stickerLastTabProvider =
    NotifierProvider<StickerLastTabNotifier, String?>(
        StickerLastTabNotifier.new);

const _kDeclaredPacksKey = 'sticker_packs';
const _kMaxDeclaredPacks = 50; // matches MAX_PERSONAL_PACKS in Rust

/// Pack names the user has CREATED, whether or not any sticker sits in one yet.
///
/// A pack is a column on `personal_stickers`, so Rust only knows the packs with
/// rows, making "create a pack, then fill it" impossible to express there. This
/// is the local list, unioned with row-derived packs at render time.
class StickerPacksNotifier extends Notifier<List<String>> {
  @override
  List<String> build() => const [];

  /// Called from the shell's post-unlock boot sequence.
  Future<void> loadCached() async {
    try {
      final raw = await storage_api.loadSetting(key: _kDeclaredPacksKey);
      if (raw == null || raw.isEmpty) return;
      final decoded = jsonDecode(raw);
      if (decoded is! List) return;
      state = decoded
          .whereType<String>()
          .map((s) => s.trim())
          .where((s) => s.isNotEmpty)
          .toSet()
          .take(_kMaxDeclaredPacks)
          .toList();
    } catch (_) {
      // Non-fatal: the packs that have rows still show up.
    }
  }

  /// Returns false when the name is empty or already taken (caller toasts).
  bool declare(String name) {
    final clean = name.trim();
    if (clean.isEmpty || state.length >= _kMaxDeclaredPacks) return false;
    if (state.any((p) => p.toLowerCase() == clean.toLowerCase())) return false;
    state = [...state, clean];
    _persist();
    return true;
  }

  void rename(String from, String to) {
    final clean = to.trim();
    if (clean.isEmpty) return;
    state = [
      for (final p in state)
        if (p == from) clean else p,
    ];
    _persist();
  }

  void forget(String name) {
    state = state.where((p) => p != name).toList();
    _persist();
  }

  /// Fire-and-forget, same as recents: an un-awaited FFI future needs
  /// .catchError or the rejection reaches the zone crash handler.
  void _persist() {
    try {
      storage_api
          .saveSetting(key: _kDeclaredPacksKey, value: jsonEncode(state))
          .catchError((_) {});
    } catch (_) {}
  }
}

final stickerPacksProvider =
    NotifierProvider<StickerPacksNotifier, List<String>>(
        StickerPacksNotifier.new);

const _kPackOrderKey = 'sticker_pack_order';

/// The person's order of their sticker packs, by name: the picker strip and the
/// manage page both follow it. Local to this device, like the packs themselves.
class StickerPackOrderNotifier extends Notifier<List<String>> {
  @override
  List<String> build() => const [];

  /// Called from the shell's post-unlock boot sequence.
  Future<void> loadCached() async {
    try {
      final raw = await storage_api.loadSetting(key: _kPackOrderKey);
      if (raw == null || raw.isEmpty) return;
      final decoded = jsonDecode(raw);
      if (decoded is! List) return;
      state = decoded
          .whereType<String>()
          .where((s) => s.trim().isNotEmpty)
          .toSet()
          .take(_kMaxDeclaredPacks)
          .toList();
    } catch (_) {
      // Non-fatal: packs fall back to their name order.
    }
  }

  void setOrder(List<String> packs) {
    state = packs.where((p) => p.isNotEmpty).toSet().toList();
    _persist();
  }

  void rename(String from, String to) {
    final clean = to.trim();
    if (clean.isEmpty) return;
    // A rename onto an existing pack merges the two, so the name stays once.
    final renamed = <String>[];
    for (final p in state) {
      final name = p == from ? clean : p;
      if (!renamed.contains(name)) renamed.add(name);
    }
    state = renamed;
    _persist();
  }

  void forget(String name) {
    state = state.where((p) => p != name).toList();
    _persist();
  }

  void _persist() {
    try {
      storage_api
          .saveSetting(key: _kPackOrderKey, value: jsonEncode(state))
          .catchError((_) {});
    } catch (_) {}
  }
}

final stickerPackOrderProvider =
    NotifierProvider<StickerPackOrderNotifier, List<String>>(
        StickerPackOrderNotifier.new);

/// Every pack to show: Ungrouped first while it holds stickers, then the named
/// packs in the person's [order]; packs the order does not name yet (imports,
/// older data) follow by name.
List<String> orderedStickerPacks({
  required Iterable<stickers_api.PersonalSticker> rows,
  required List<String> declared,
  required List<String> order,
}) {
  final named = <String>{
    for (final s in rows)
      if (s.pack.isNotEmpty) s.pack,
    for (final p in declared)
      if (p.isNotEmpty) p,
  };
  final placed = [
    for (final p in order)
      if (named.contains(p)) p,
  ];
  final rest = named.where((p) => !placed.contains(p)).toList()
    ..sort((a, b) => a.toLowerCase().compareTo(b.toLowerCase()));
  return [
    if (rows.any((s) => s.pack.isEmpty)) '',
    ...placed,
    ...rest,
  ];
}

/// The stickers of [pack] in their order (the vault lists each pack in order).
List<stickers_api.PersonalSticker> stickersInPack(
        Iterable<stickers_api.PersonalSticker> rows, String pack) =>
    [
      for (final s in rows)
        if (s.pack == pack) s,
    ];
