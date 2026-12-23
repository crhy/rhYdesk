import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState, FocusManager;
import 'package:material_ui/material_ui.dart' show Key;
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/session_overlay.dart';

/// Issue #37: a key or a mouse button sent down must never stay pressed on the
/// host. Every way control can end - the frame losing focus, the app going
/// inactive, the frame being disposed, a viewer shortcut taking the keys, the
/// session ending - releases everything held, exactly one release per key sent
/// down, and a late KeyUp adds nothing.
///
/// The fake backend records every program call, so the held state is read
/// straight off what reached the host. The injected clock keeps every pump
/// deterministic (never sleep in tests).

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

FakeBackend seededBackend() => FakeBackend(
  machine: MachineInfo(
    deviceId: 'fake-machine-device-id',
    fingerprint: 'FAKE01',
    displayName: 'Road laptop',
    incomingEnabled: false,
    theme: 'system',
    notifyConnected: true,
  ),
  computers: [
    testRow(
      deviceId: 'studio',
      alias: 'Studio PC',
      advertisedName: 'studio.local',
      platform: 'Linux',
      status: 'Online',
      routes: ['192.168.1.20:21001'],
    ),
  ],
);

SessionState viewing({bool control = true}) => SessionState(
  phase: 'viewing',
  alias: 'Studio PC',
  deviceId: 'studio',
  route: '192.168.1.20:21001',
  granted: control ? ['view', 'control'] : ['view'],
  control: control,
);

/// Open the app, connect and land on the Viewing screen with a frame, so the
/// frame area owns the keyboard. The setup's own pointer and key traffic is
/// cleared: only what the test does next counts.
Future<Controller> openViewing(WidgetTester tester, FakeBackend backend) async {
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Connect').first);
  await tester.pump(const Duration(milliseconds: 300));
  backend.session = viewing();
  backend.frames.add(tinyFrame());
  controller.refresh();
  await tester.pump();
  await tester.runAsync(
    () => Future<void>.delayed(const Duration(milliseconds: 50)),
  );
  await tester.pump();
  backend.spawned.clear();
  return controller;
}

/// End the live session so the controller's poll timer stops and the test
/// leaves no pending timer behind.
Future<void> endSession(WidgetTester tester, Controller controller) async {
  controller.disconnectSession();
  await tester.pump();
  await tester.pumpAndSettle();
}

List<List<String>> keyCalls(FakeBackend backend) => backend.spawned
    .where((call) => call.first == 'key')
    .toList();

List<List<String>> buttonCalls(FakeBackend backend) => backend.spawned
    .where((call) => call.first == 'button')
    .toList();

/// Hold Ctrl and Alt on the host: two keys down, nothing released.
Future<void> holdCtrlAlt(WidgetTester tester) async {
  await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
  await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
  await tester.pump();
}

void main() {
  testWidgets('holding Ctrl+Alt and moving focus away releases both', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await holdCtrlAlt(tester);
    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65513', 'true'],
    ]);

    // A Ctrl+Alt shortcut on the viewer's own desktop takes the focus before
    // the keys are released (issue #37).
    FocusManager.instance.primaryFocus?.unfocus();
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65513', 'true'],
      ['key', '65513', 'false'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('holding Ctrl+Alt while the app goes inactive releases both', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await holdCtrlAlt(tester);
    tester.binding.handleAppLifecycleStateChanged(
      AppLifecycleState.inactive,
    );
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65513', 'true'],
      ['key', '65513', 'false'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('disposing the frame releases every held key', (tester) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await holdCtrlAlt(tester);
    // The session leaves Viewing: the frame area is taken out of the tree and
    // disposed with Ctrl and Alt still down.
    backend.session = const SessionState(
      phase: 'reconnecting',
      granted: ['view'],
      control: false,
    );
    await tester.pump(const Duration(seconds: 1));

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65513', 'true'],
      ['key', '65513', 'false'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('Ctrl+Alt+Home with keys held releases them first', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await holdCtrlAlt(tester);
    // The viewer's own shortcut: the keys bubble past the frame, which must
    // release what it sent before the bar takes over.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.home);
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65513', 'true'],
      ['key', '65513', 'false'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('F11 with a key held releases it', (tester) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.f11);
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('a held mouse button is released when control ends', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    // A real mouse press: the button stays down until it is lifted.
    final gesture = await tester.startGesture(
      tester.getRect(find.byKey(const Key('session-frame'))).center,
      kind: PointerDeviceKind.mouse,
    );
    await tester.pump();
    expect(buttonCalls(backend), [
      ['button', 'left', 'true'],
    ]);

    FocusManager.instance.primaryFocus?.unfocus();
    await tester.pump();
    expect(buttonCalls(backend), [
      ['button', 'left', 'true'],
      ['button', 'left', 'false'],
    ]);

    await gesture.up();
    await tester.pump();
    // The late release of the button adds nothing.
    expect(buttonCalls(backend), [
      ['button', 'left', 'true'],
      ['button', 'left', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('a late KeyUp after the release sends nothing again', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();
    // F11 releases Ctrl while the user still holds it.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.f11);
    await tester.pump();
    // The user lets go of Ctrl: the real KeyUp must not release it twice.
    await tester.sendKeyUpEvent(LogicalKeyboardKey.f11);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('a key released by the release-all works again when pressed anew', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.f11);
    await tester.pump();
    // Pressed anew after the release: it travels again, and its own KeyUp
    // releases it once.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65507', 'true'],
      ['key', '65507', 'false'],
      ['key', '65507', 'true'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });

  testWidgets('key repeat and normal typing still work', (tester) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    // Typing: a letter travels as text, a capital as its character.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'A');
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
    await tester.pump();
    expect(backend.spawned, [
      ['text', 'a'],
      ['text', 'A'],
    ]);

    // A held key repeats: every repeat is a press, and one release ends it.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.arrowUp);
    await tester.sendKeyRepeatEvent(LogicalKeyboardKey.arrowUp);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.arrowUp);
    await tester.pump();
    expect(keyCalls(backend), [
      ['key', '65362', 'true'],
      ['key', '65362', 'true'],
      ['key', '65362', 'false'],
    ]);

    // Ctrl+C is the C key under Control, not text.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyC);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyC);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pump();
    expect(keyCalls(backend), [
      ['key', '65362', 'true'],
      ['key', '65362', 'true'],
      ['key', '65362', 'false'],
      ['key', '65507', 'true'],
      ['key', '99', 'true'],
      ['key', '99', 'false'],
      ['key', '65507', 'false'],
    ]);

    await endSession(tester, controller);
  });
}