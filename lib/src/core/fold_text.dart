import 'package:flutter/services.dart';

import 'package:hollow/src/core/message_limits.dart';

/// What a server's shared state takes of a typed name or description,
/// measured the way Rust's fold measures it (HOL-SEC-261..263): characters
/// are Unicode scalar values and the description counts UTF-8 bytes, never
/// grapheme clusters, so one family emoji is 7 characters and 25 bytes.
/// Every number is Rust's own (`crdt/limits.rs`; the Rust test
/// `the_apps_text_bounds_are_the_folds` reads this file).
class FoldText {
  FoldText._();

  /// A member's server nickname (`MAX_NICKNAME_CHARS`).
  static const int nicknameChars = 64;

  /// A server's name (`MAX_SERVER_NAME_CHARS`).
  static const int serverNameChars = 100;

  /// A channel, category or label name (`MAX_NAME_CHARS`).
  static const int nameChars = 100;

  /// A server's description, in UTF-8 bytes (`SETTINGS`' "description").
  static const int descriptionBytes = 4096;

  /// Characters as Rust counts them: a lone surrogate reaches Rust as one
  /// replacement character, which `runes` counts as one too.
  static int chars(String text) => text.runes.length;

  /// Whether [text] is free of the control characters the fold refuses
  /// (Unicode Cc).
  static bool noControl(String text) =>
      !text.runes.any((r) => r < 0x20 || (r >= 0x7F && r <= 0x9F));

  static bool nicknameFits(String text) =>
      chars(text) <= nicknameChars && noControl(text);

  static bool serverNameFits(String text) =>
      chars(text) <= serverNameChars && noControl(text);

  static bool nameFits(String text) =>
      chars(text) <= nameChars && noControl(text);

  static bool descriptionFits(String text) =>
      utf8ByteLength(text) <= descriptionBytes;

  /// A single-line name field's formatters: no control characters, and at
  /// most [max] characters, an insertion cut to the whole emoji that fit.
  static List<TextInputFormatter> nameFormatters(int max) => [
    FilteringTextInputFormatter.deny(RegExp(r'[\u0000-\u001F\u007F-\u009F]')),
    MessageByteLimitFormatter(measure: chars, maxBytes: max),
  ];

  /// The description field's formatter, in UTF-8 bytes.
  static List<TextInputFormatter> descriptionFormatters() => [
    MessageByteLimitFormatter(maxBytes: descriptionBytes),
  ];
}

/// What a save says when a field holds more than the fold takes (a value
/// from before the bound, or one set without typing).
String foldTooLong(String what) =>
    '$what is too long. Some emoji count as several characters.';
