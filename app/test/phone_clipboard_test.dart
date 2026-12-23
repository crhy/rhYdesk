import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/phone_clipboard.dart';

/// Issue #20: what leaves the phone, and what must not.
void main() {
  late String? phone;
  late bool secret;
  late List<String> sent;
  late PhoneClipboard clipboard;

  setUp(() {
    phone = 'copied before connecting';
    secret = false;
    sent = [];
    clipboard = PhoneClipboard(
      read: () async => phone,
      write: (text) async => phone = text,
      sensitive: () async => secret,
    );
  });

  Future<void> look({String? fromHost, bool inFront = true}) =>
      clipboard.exchange(fromHost: fromHost, inFront: inFront, send: sent.add);

  test('a copy made during the session is sent once', () async {
    await look();
    expect(sent, isEmpty, reason: 'it was on the phone before the session');
    phone = 'hello';
    await look();
    await look();
    expect(sent, ['hello']);
  });

  test('text from the host lands on the phone and is not sent back', () async {
    await look(fromHost: 'from the host');
    expect(phone, 'from the host');
    await look();
    expect(sent, isEmpty);
    phone = 'an answer';
    await look();
    expect(sent, ['an answer']);
  });

  test('sensitive text stays on the phone', () async {
    await look();
    phone = 'hunter2';
    secret = true;
    await look();
    secret = false;
    await look();
    expect(sent, isEmpty);
  });

  test('nothing is read while the app is behind another one', () async {
    await look();
    phone = 'copied elsewhere';
    await look(inFront: false);
    expect(sent, isEmpty);
    await look();
    expect(sent, ['copied elsewhere']);
  });

  test('what was copied while sharing was off is not sent later', () async {
    await look();
    phone = 'private';
    clipboard.reset();
    await look();
    expect(sent, isEmpty);
  });

  test('without the sensitive check nothing is sent', () async {
    final blind = PhoneClipboard(
      read: () async => phone,
      write: (_) async {},
      sensitive: () => throw MissingPluginException(),
    );
    await blind.exchange(fromHost: null, inFront: true, send: sent.add);
    phone = 'new';
    await blind.exchange(fromHost: null, inFront: true, send: sent.add);
    expect(sent, isEmpty);
  });
}
