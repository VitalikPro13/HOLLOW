import 'dart:typed_data';

import 'package:hollow/src/rust/api/emotes.dart';
import 'package:hollow/src/rust/api/own_gifs.dart';
import 'package:hollow/src/rust/api/stickers.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// The personal vault's FFI in memory: stickers in packs (in order), own GIFs,
/// personal emotes and settings. Every write is recorded in [calls]; anything
/// else answers an empty future.
class FakeVaultApi implements RustLibApi {
  final List<String> calls = [];
  final Map<String, String> settings = {};
  List<PersonalSticker> stickers = [];
  List<PersonalGif> gifs = [];
  List<PersonalEmote> emotes = [];

  void reset() {
    calls.clear();
    settings.clear();
    stickers = [];
    gifs = [];
    emotes = [];
  }

  @override
  Uint32List crateApiStickersStickerLimits() =>
      Uint32List.fromList([50, 120, 50, 600, 32]);

  @override
  Uint32List crateApiOwnGifsOwnGifLimits() =>
      Uint32List.fromList([100, 25, 300, 32]);

  @override
  Future<List<PersonalSticker>> crateApiStickersListPersonalStickers() async =>
      [...stickers];

  @override
  Future<void> crateApiStickersAddPersonalSticker({
    required String pack,
    required String hash,
    required String name,
    required bool animated,
    required int w,
    required int h,
    required String source,
  }) async {
    calls.add('add $pack $hash');
    if (stickers.any((s) => s.pack == pack && s.hash == hash)) return;
    stickers = [
      ...stickers,
      PersonalSticker(
          pack: pack,
          hash: hash,
          name: name,
          animated: animated,
          w: w,
          h: h,
          source: source),
    ];
  }

  @override
  Future<void> crateApiStickersRemovePersonalSticker(
      {required String pack, required String hash}) async {
    calls.add('remove $pack $hash');
    stickers =
        stickers.where((s) => !(s.pack == pack && s.hash == hash)).toList();
  }

  /// Rust's rule: out of a named pack a sticker no other pack holds moves to
  /// the end of Ungrouped; out of Ungrouped it leaves.
  @override
  Future<int> crateApiStickersRemoveFromPersonalStickerPack(
      {required String pack, required List<String> hashes}) async {
    calls.add('remove from $pack ${hashes.join(',')}');
    var moved = 0;
    for (final h in hashes) {
      final here = stickers.where((s) => s.pack == pack && s.hash == h);
      if (here.isEmpty) continue;
      final row = here.first;
      stickers = stickers.where((s) => s != row).toList();
      final elsewhere = stickers.any((s) => s.hash == h);
      if (pack.isNotEmpty && !elsewhere) {
        stickers = [
          ...stickers,
          PersonalSticker(
              pack: '',
              hash: h,
              name: row.name,
              animated: row.animated,
              w: row.w,
              h: row.h,
              source: row.source),
        ];
        moved++;
      }
    }
    return moved;
  }

  @override
  Future<void> crateApiStickersRemovePersonalStickerPack(
      {required String pack}) async {
    calls.add('remove pack $pack');
    stickers = stickers.where((s) => s.pack != pack).toList();
  }

  @override
  Future<void> crateApiStickersRenamePersonalStickerPack(
      {required String from, required String to}) async {
    calls.add('rename pack $from $to');
    stickers = [
      for (final s in stickers)
        s.pack == from
            ? PersonalSticker(
                pack: to,
                hash: s.hash,
                name: s.name,
                animated: s.animated,
                w: s.w,
                h: s.h,
                source: s.source)
            : s,
    ];
  }

  @override
  Future<void> crateApiStickersReorderPersonalStickerPack(
      {required String pack, required List<String> hashes}) async {
    calls.add('reorder $pack ${hashes.join(',')}');
    final inPack = stickers.where((s) => s.pack == pack).toList();
    final first = [
      for (final h in hashes) ...inPack.where((s) => s.hash == h),
    ];
    final rest = inPack.where((s) => !hashes.contains(s.hash));
    stickers = [
      ...stickers.where((s) => s.pack != pack),
      ...first,
      ...rest,
    ];
  }

  @override
  Future<BigInt> crateApiStickersExportPersonalStickerPack(
      {required String pack, required String outputPath}) async {
    calls.add('export $pack');
    return BigInt.zero;
  }

  @override
  Future<String?> crateApiStickersSaveStickerFromMessage(
      {required String hash, required String pack}) async {
    calls.add('save sticker $hash');
    final kept = stickers.where((s) => s.hash == hash).firstOrNull;
    if (kept != null) return kept.pack;
    return null;
  }

  @override
  Future<List<PersonalGif>> crateApiOwnGifsListPersonalGifs() async => [...gifs];

  @override
  Future<void> crateApiOwnGifsRenamePersonalGif(
      {required String hash, required String name}) async {
    calls.add('rename gif $hash $name');
    gifs = [
      for (final g in gifs)
        g.hash == hash
            ? PersonalGif(
                hash: g.hash, name: name, w: g.w, h: g.h, source: g.source)
            : g,
    ];
  }

  @override
  Future<void> crateApiOwnGifsRemovePersonalGif({required String hash}) async {
    calls.add('remove gif $hash');
    gifs = gifs.where((g) => g.hash != hash).toList();
  }

  @override
  Future<void> crateApiOwnGifsReorderPersonalGifs(
      {required List<String> hashes}) async {
    calls.add('reorder gifs ${hashes.join(',')}');
  }

  @override
  Future<PersonalGif> crateApiOwnGifsSaveGifFromMessage(
      {required String hash}) async {
    calls.add('save gif $hash');
    return PersonalGif(hash: hash, name: '', w: 480, h: 270, source: 'saved');
  }

  @override
  Future<List<PersonalEmote>> crateApiEmotesListPersonalEmotes() async =>
      [...emotes];

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
