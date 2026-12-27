import 'dart:math' as math;

import 'package:flutter/services.dart';

/// The host pixel under a local point (task rd28): pure, so the transform is
/// unit-tested for portrait and landscape boxes. Fit scales the frame to the
/// box and centres it (the contain fit); actual size shows one host pixel per
/// physical screen pixel (issue #38): a host pixel is 1/devicePixelRatio
/// logical pixels wide, so the frame is painted at frameWidth/devicePixelRatio
/// logical and the pointer maps through the same scale. Points outside the
/// frame clamp to its edges.
Offset hostPoint({
  required bool actualSize,
  required double devicePixelRatio,
  required int frameWidth,
  required int frameHeight,
  required double boxWidth,
  required double boxHeight,
  required Offset local,
}) {
  final scale = actualSize
      ? 1.0 / devicePixelRatio
      : math.min(boxWidth / frameWidth, boxHeight / frameHeight);
  if (scale <= 0) return Offset.zero;
  final offsetX = (boxWidth - frameWidth * scale) / 2;
  final offsetY = (boxHeight - frameHeight * scale) / 2;
  double clampAxis(double value, double max) =>
      value < 0 ? 0 : (value > max ? max : value);
  return Offset(
    clampAxis((local.dx - offsetX) / scale, (frameWidth - 1).toDouble()),
    clampAxis((local.dy - offsetY) / scale, (frameHeight - 1).toDouble()),
  );
}

// X11 keysym codes for the keys the wire carries beyond printable text
// (XK_* values); text itself travels through the Text event instead.
final Map<LogicalKeyboardKey, int> _keysyms = <LogicalKeyboardKey, int>{
  LogicalKeyboardKey.enter: 0xff0d,
  LogicalKeyboardKey.numpadEnter: 0xff8d,
  LogicalKeyboardKey.escape: 0xff1b,
  LogicalKeyboardKey.backspace: 0xff08,
  LogicalKeyboardKey.tab: 0xff09,
  LogicalKeyboardKey.delete: 0xffff,
  LogicalKeyboardKey.insert: 0xff63,
  LogicalKeyboardKey.home: 0xff50,
  LogicalKeyboardKey.end: 0xff57,
  LogicalKeyboardKey.pageUp: 0xff55,
  LogicalKeyboardKey.pageDown: 0xff56,
  LogicalKeyboardKey.arrowLeft: 0xff51,
  LogicalKeyboardKey.arrowUp: 0xff52,
  LogicalKeyboardKey.arrowRight: 0xff53,
  LogicalKeyboardKey.arrowDown: 0xff54,
  LogicalKeyboardKey.f1: 0xffbe,
  LogicalKeyboardKey.f2: 0xffbf,
  LogicalKeyboardKey.f3: 0xffc0,
  LogicalKeyboardKey.f4: 0xffc1,
  LogicalKeyboardKey.f5: 0xffc2,
  LogicalKeyboardKey.f6: 0xffc3,
  LogicalKeyboardKey.f7: 0xffc4,
  LogicalKeyboardKey.f8: 0xffc5,
  LogicalKeyboardKey.f9: 0xffc6,
  LogicalKeyboardKey.f10: 0xffc7,
  LogicalKeyboardKey.f11: 0xffc8,
  LogicalKeyboardKey.f12: 0xffc9,
  // Ctrl, Alt, Super and Shift are forwarded so shortcuts and held-State
  // keys (Shift+Tab, Shift+arrows, password fields, terminals) work on the
  // host. Printable text still carries its case through the Text event.
  LogicalKeyboardKey.shiftLeft: 0xffe1,
  LogicalKeyboardKey.shiftRight: 0xffe2,
  LogicalKeyboardKey.controlLeft: 0xffe3,
  LogicalKeyboardKey.controlRight: 0xffe4,
  LogicalKeyboardKey.altLeft: 0xffe9,
  LogicalKeyboardKey.altRight: 0xffea,
  LogicalKeyboardKey.metaLeft: 0xffeb,
  LogicalKeyboardKey.metaRight: 0xffec,
};

/// The keysym to send for [key], or null when the key travels as text. Named
/// keys and every modifier (including Shift) always map; while Ctrl, Alt or
/// Super is held ([shortcut]), a letter or digit is sent as its key too
/// (Ctrl+C is the C key under Control, not text), upper case when Shift is
/// also held.
int? keysymForKey(
  LogicalKeyboardKey key, {
  required bool shortcut,
  required bool shift,
}) {
  final named = _keysyms[key];
  if (named != null) return named;
  if (!shortcut) return null;
  final label = key.keyLabel;
  if (label.length != 1) return null;
  final unit = label.toLowerCase().codeUnitAt(0);
  final isLetter = unit >= 0x61 && unit <= 0x7a;
  final isDigit = unit >= 0x30 && unit <= 0x39;
  if (!isLetter && !isDigit) return null;
  return isLetter && shift ? unit - 0x20 : unit;
}

/// [character] with every control character removed: those are keys, not
/// text, and the host has no keysym for them.
String printableText(String? character) {
  if (character == null || character.isEmpty) return '';
  return String.fromCharCodes(
    character.runes.where((rune) => rune >= 0x20 && rune != 0x7f),
  );
}