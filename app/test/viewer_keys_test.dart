import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/session_overlay.dart';

/// The viewer's key mapping: named keys and modifiers travel as X11 keysyms,
/// shortcut letters as keys, and text never carries control characters.
void main() {
  test('named keys map to their X11 keysyms', () {
    final cases = <LogicalKeyboardKey, int>{
      LogicalKeyboardKey.backspace: 0xff08,
      LogicalKeyboardKey.tab: 0xff09,
      LogicalKeyboardKey.enter: 0xff0d,
      LogicalKeyboardKey.escape: 0xff1b,
      LogicalKeyboardKey.delete: 0xffff,
      LogicalKeyboardKey.home: 0xff50,
      LogicalKeyboardKey.end: 0xff57,
      LogicalKeyboardKey.f5: 0xffc2,
      LogicalKeyboardKey.controlLeft: 0xffe3,
      LogicalKeyboardKey.altLeft: 0xffe9,
      LogicalKeyboardKey.metaLeft: 0xffeb,
    };
    cases.forEach((key, keysym) {
      expect(
        keysymForKey(key, shortcut: false, shift: false),
        keysym,
        reason: key.debugName,
      );
    });
  });

  test('letters travel as text unless a shortcut modifier is held', () {
    expect(
      keysymForKey(LogicalKeyboardKey.keyC, shortcut: false, shift: false),
      isNull,
    );
    expect(
      keysymForKey(LogicalKeyboardKey.keyC, shortcut: true, shift: false),
      0x63,
    );
    expect(
      keysymForKey(LogicalKeyboardKey.keyT, shortcut: true, shift: true),
      0x54,
    );
    expect(
      keysymForKey(LogicalKeyboardKey.digit1, shortcut: true, shift: false),
      0x31,
    );
    expect(
      keysymForKey(LogicalKeyboardKey.shiftLeft, shortcut: false, shift: false),
      0xffe1,
      reason: 'Shift is forwarded as a keysym so Shift+Tab, Shift+arrows and '
          'password fields work on the host',
    );
    expect(
      keysymForKey(LogicalKeyboardKey.shiftRight, shortcut: false, shift: false),
      0xffe2,
    );
  });

  test('text drops control characters', () {
    expect(printableText('\b'), '');
    expect(printableText('\r'), '');
    expect(printableText('\x1b'), '');
    expect(printableText('\x7f'), '');
    expect(printableText('a'), 'a');
    expect(printableText('é'), 'é');
    expect(printableText(null), '');
  });
}
