import 'dart:convert';
import 'dart:io';

import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show AnyhowException;
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/friendly_error.dart';

/// People read "storage box", then "box". "Storage node" is the code's word,
/// and "node" is also the app's own Rust half, which nobody on a screen knows.
void main() {
  test('no text in lib/ says node to a person', () {
    final hits = <String>[];
    for (final f in Directory('lib').listSync(recursive: true).whereType<File>()) {
      final path = f.path.replaceAll(r'\', '/');
      if (!path.endsWith('.dart') || path.startsWith('lib/src/rust/')) continue;
      for (final (line, text) in _nodeTexts(_read(path))) {
        hits.add('$path:$line "$text"');
      }
    }
    expect(hits, isEmpty,
        reason: 'Write "storage box", or "box" after the first mention. A log '
            'goes through debugPrint; words only the settings search reads '
            'belong in the keywords of a SettingsSearchEntry.');
  });

  test('nor do the guides and the Android notification', () {
    final help = <String>[];
    void walk(Object? o) => switch (o) {
          Map() => o.values.forEach(walk),
          List() => o.forEach(walk),
          String() when _node.hasMatch(o) => help.add(o),
          _ => null,
        };
    walk(jsonDecode(_read('assets/help/manifest.json')));
    expect(help, isEmpty);
    const kotlin = 'android/app/src/main/kotlin/com/anonlisten/hollow';
    for (final name in ['StorageKeepAlive.kt', 'StorageKeepAliveRules.kt']) {
      expect(_nodeTexts(_read('$kotlin/$name')), isEmpty, reason: name);
    }
  });

  test('nor do the Rust errors the storage box screens show', () {
    for (final path in [
      'api/storage_node.rs',
      'node/hbp_client.rs',
      'node/node_connect.rs',
      'node/node_offer_wire.rs',
      'node/storage_nodes.rs',
    ]) {
      expect(
          _nodeTexts(_read('rust/hollow_core/src/$path'))
              .where((t) => t.$2.contains(RegExp('[Ss]torage node'))),
          isEmpty,
          reason: path);
    }
  });

  // friendlyError drops a sentence over 160 characters for "Something went
  // wrong", which tells nobody how to get their box connected.
  test('every reason a connect is refused reaches the screen as written', () {
    final said = RegExp(r'ConnectRefused::\w+ => (?:\{\s*)?"([^"]+)"')
        .allMatches(_read('rust/hollow_core/src/node/node_connect.rs'))
        .map((m) => m.group(1)!)
        .toList();
    expect(said, hasLength(5));
    for (final s in said) {
      expect(friendlyError(AnyhowException(s)), s);
    }
  });

  // The same for a box that can't be reached or refuses, and no word of the code
  // in it ("did not answer (connect)").
  test('every failure of a storage box reaches the screen as written', () {
    final source = _read('rust/hollow_core/src/node/hbp_client.rs');
    final block =
        RegExp(r'mod say \{\n(.*?)\n\}', dotAll: true).firstMatch(source)![1]!;
    final said = RegExp(r'const \w+: &str = "([^"]+)";')
        .allMatches(block)
        .map((m) => m.group(1)!)
        .toList();
    expect(said, hasLength('const '.allMatches(block).length));
    expect(said, hasLength(greaterThan(12)));
    for (final s in said) {
      expect(friendlyError(AnyhowException(s)), s);
      expect(s, isNot(matches(RegExp(r'[(){}:\u2014]|\bnode|roster|status'))),
          reason: s);
    }
  });

  test('the scan sees split and interpolated text, and leaves the rest', () {
    List<String> texts(String source) =>
        [for (final (_, t) in _nodeTexts(source)) t];
    expect(texts("const a = 'On your storage node';"), hasLength(1));
    expect(texts("const a = 'Send it to your storage '\n    'node.';"),
        hasLength(1));
    expect(texts("'let \${n.isEmpty ? 'them' : n} use your node in Settings'"),
        hasLength(1));
    expect(texts("const kTitle = 'Node';"), hasLength(1));
    expect(texts('Text("\$name\'s node is off")'), hasLength(1));
    for (final fine in [
      "import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';",
      "const key = 'node';",
      "key: const ValueKey('node-offer-note'),",
      "'Run hollow-blobd node-key on the box'",
      "'No answer from \${node.name} yet'",
      "// 'On your storage node'",
      "final n = 1; // the node's own 'storage node' count",
      "debugPrint('[HOLLOW] storage node '\n    'routes unavailable: \$e');",
      "SettingsSearchEntry('Box', SettingsCategory.storageNode, 'storage node key')",
    ]) {
      expect(texts(fine), isEmpty, reason: fine);
    }
  });
}

/// The word on its own: not part of a key, a path, a command or an identifier.
final _node = RegExp(r'(?<![\w./:-])[Nn]odes?(?!\w|-|[./:(]\w)');

/// Texts no person reads although they look like a sentence.
const _notShown = {
  // What Rust says before the app's own node runs (friendly_error.dart).
  'node is not running',
  'node not running',
  'node not started',
  // A send's end when the app closes; notSentReason shows no reason for it.
  'the node stopped',
};

/// The line and text of every run of adjacent string literals that says node.
List<(int, String)> _nodeTexts(String raw) {
  final source =
      raw.replaceAllMapped(RegExp(r'(^|\s)//.*', multiLine: true), (m) => m[1]!);
  const literal = r"""(?:'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*")""";
  final hits = <(int, String)>[];
  for (final m in RegExp('$literal(?:\\s+$literal)*').allMatches(source)) {
    final text = RegExp(literal)
        .allMatches(m[0]!)
        .map((l) => l[0]!.substring(1, l[0]!.length - 1))
        .join()
        .replaceAll(RegExp(r'\$\{[^}]*\}|\$\w+'), '_');
    if (!_node.hasMatch(text) || _notShown.contains(text)) continue;
    // One lower-case word is a value the code compares, not a text.
    if (!text.contains(' ') && !text.startsWith('N')) continue;
    final before = source.substring(0, m.start);
    if (RegExp(r'SettingsCategory\.\w+,\s*$').hasMatch(before)) continue;
    final statement =
        before.substring(before.lastIndexOf(RegExp(r'[;{}]\s*\n')) + 1);
    if (RegExp(r'\b(debugPrint|_pushLog|hollow_log!)\(').hasMatch(statement)) {
      continue;
    }
    hits.add(('\n'.allMatches(before).length + 1, text));
  }
  return hits;
}

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');
