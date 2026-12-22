import 'package:file_picker/file_picker.dart';

/// The kinds of file a person picks for Hollow to import, each known by the
/// endings its name may have.
///
/// Every platform filters by these endings where it can: computers by name,
/// iOS by the types `ios/Runner/Info.plist` exports for Hollow's own endings
/// (an ending iOS has no type for greys every file out), Android by MIME type,
/// which it knows only for the common endings and otherwise shows every file.
///
/// A kind whose import checks the bytes (no [what]) is never refused by its
/// name: on Android a valid file can arrive renamed (`x.hollow.zip`, or a
/// provider's `unamed`), and the import's own check decides. The others are
/// checked by name again after the pick ([accepts]).
enum ImportKind {
  backup(['hollow']),
  archive(['hollow-archive']),
  shards(['hollow-shards']),
  hollowpack(['hollowpack']),
  // A pack IS a ZIP and often comes back renamed from a mail client.
  stickerPack(['hollow-pack', 'zip']),
  serverTemplate(['json'], 'a server template'),
  proof(['json'], 'a message proof'),
  ringtone(['mp3', 'wav', 'ogg', 'flac', 'm4a'], 'a sound file');

  const ImportKind(this.extensions, [this.what]);

  /// Name endings, without the dot, lower case.
  final List<String> extensions;

  /// What a file of this kind is, for [wrongFile]; null when the import
  /// checks the bytes and the name decides nothing.
  final String? what;

  /// Whether a pick of another name is refused before it is used.
  bool get refusesByName => what != null;

  /// Whether a file named [name] has one of this kind's endings, in any case
  /// (Windows and Android keep the case a file was saved with).
  bool accepts(String name) {
    final lower = name.toLowerCase();
    return extensions.any((e) => lower.endsWith('.$e'));
  }

  /// What to tell a person who picked a file of another kind ([refusesByName]
  /// kinds only).
  String get wrongFile {
    assert(refusesByName, '$this is never refused by name');
    final endings = [for (final e in extensions) '.$e'];
    final list = endings.length == 1
        ? endings.single
        : '${endings.sublist(0, endings.length - 1).join(', ')} or '
              '${endings.last}';
    return "That isn't $what. Pick a file that ends in $list.";
  }
}

/// A person's answer to an import picker: the file they picked, or a file of
/// another kind, whose picker copy is already gone.
class ImportPick {
  const ImportPick.picked(PlatformFile this.file) : wrongKind = false;
  const ImportPick.wrong() : file = null, wrongKind = true;

  final PlatformFile? file;
  final bool wrongKind;

  /// The picked file's path, or null for a wrong file or a pick with no path.
  String? get path => file?.path;
}
