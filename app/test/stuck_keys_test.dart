import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter/widgets.dart'
    show
        AppLifecycleState,
        DefaultTextStyle,
        FocusManager,
        ListenableBuilder,
        Text,
        TextDecoration,
        TextStyle;
import 'package:material_ui/material_ui.dart' show Key, MaterialApp;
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
  clipboard: false,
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
      clipboard: false,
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

  testWidgets('Shift down, a key, Shift up sends the Shift keysym around the text', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    // Shift is forwarded as keysym 0xffe1 (65505).
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();
    // 'a' with Shift held: Flutter's character is 'A', sent as text.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyA, character: 'A');
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyA);
    await tester.pump();
    // Shift released.
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();

    expect(backend.spawned, [
      ['key', '65505', 'true'],   // Shift down
      ['text', 'A'],              // 'A' as text
      ['key', '65505', 'false'],  // Shift up
    ]);

    await endSession(tester, controller);
  });

  testWidgets('Shift+Tab reaches the host as Shift held plus Tab', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.tab);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.tab);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();

    expect(backend.spawned, [
      ['key', '65505', 'true'],   // Shift down (0xffe1)
      ['key', '65289', 'true'],   // Tab down (0xff09)
      ['key', '65289', 'false'],  // Tab up
      ['key', '65505', 'false'],  // Shift up
    ]);

    await endSession(tester, controller);
  });

  testWidgets('holding Shift and moving focus away releases it', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openViewing(tester, backend);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();
    expect(keyCalls(backend), [
      ['key', '65505', 'true'],
    ]);

    // Focus loss releases everything held, including Shift.
    FocusManager.instance.primaryFocus?.unfocus();
    await tester.pump();

    expect(keyCalls(backend), [
      ['key', '65505', 'true'],
      ['key', '65505', 'false'],
    ]);

    await endSession(tester, controller);
  });

/// Every state of the session screen carries its own text style: the phases
/// rhY sees (connecting, waiting, the first frame, view only, reconnecting,
/// ended) each render every text with the theme's style, never the fallback.
  testWidgets('the session screen styles every text in every state', (
    tester,
  ) async {
    final connecting = await mountState(
      tester,
      const SessionState(
        phase: 'connecting',
        granted: ['view', 'control'],
        control: true,
        clipboard: false,
      ),
    );
    expect(find.textContaining('Connecting to'), findsOneWidget);
    expectNoUnstyledText(tester);
    await endSession(tester, connecting);

    final waiting = await mountState(
      tester,
      const SessionState(
        phase: 'waiting_for_approval',
        alias: 'Studio PC',
        granted: ['view', 'control'],
        control: true,
        clipboard: false,
      ),
    );
    expect(find.textContaining('Waiting for host approval'), findsOneWidget);
    expectNoUnstyledText(tester);
    await endSession(tester, waiting);

    final firstFrame = await mountState(tester, viewing(), frame: true);
    expect(find.byKey(const Key('session-bar')), findsOneWidget);
    expectNoUnstyledText(tester);
    await endSession(tester, firstFrame);

    // View only, still waiting for the first frame: the centred message is the
    // text the bar golden showed huge and underlined.
    final viewOnly = await mountState(tester, viewing(control: false));
    expect(find.text('Waiting for the first frame…'), findsOneWidget);
    expectNoUnstyledText(tester);
    await endSession(tester, viewOnly);

    final reconnecting = await mountState(
      tester,
      const SessionState(
        phase: 'reconnecting',
        alias: 'Studio PC',
        granted: ['view', 'control'],
        control: true,
        clipboard: false,
      ),
    );
    expect(find.textContaining('Reconnecting to'), findsOneWidget);
    expectNoUnstyledText(tester);
    await endSession(tester, reconnecting);

    final ended = await mountState(
      tester,
      const SessionState(
        phase: 'failed',
        alias: 'Studio PC',
        granted: ['view', 'control'],
        control: true,
        clipboard: false,
        error: 'The host closed the session.',
      ),
    );
    expect(find.textContaining('The host closed the session.'), findsWidgets);
    expectNoUnstyledText(tester);
    await endSession(tester, ended);
  });

}
/// Mount the session screen the way the app does - outside the app's Scaffold,
/// with no Material ancestor of its own - in the given state, and return the
/// controller so the test can end the session.
Future<Controller> mountState(
  WidgetTester tester,
  SessionState state, {
  bool frame = false,
}) async {
  final backend = seededBackend();
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  backend.session = state;
  controller.refresh();
  if (frame) backend.frames.add(tinyFrame());
  await tester.pumpWidget(
    MaterialApp(
      home: ListenableBuilder(
        listenable: controller,
        builder: (context, _) => SessionOverlay(controller: controller),
      ),
    ),
  );
  await tester.pump();
  if (frame) {
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 50)),
    );
    await tester.pump();
  }
  return controller;
}

/// Issue #37's second bug: no text on the session screen may lack a style. The
/// screen covers the window outside the app's Scaffold, so a text with no
/// Material ancestor falls back to Flutter's 48 px monospace fallback - huge,
/// red and double underlined. Every text is checked against the style it really
/// renders with.
void expectNoUnstyledText(WidgetTester tester) {
  final elements = tester.elementList(find.byType(Text));
  for (final element in elements) {
    final text = element.widget as Text;
    DefaultTextStyle? inherited;
    element.visitAncestorElements((node) {
      if (node.widget is DefaultTextStyle) {
        inherited = node.widget as DefaultTextStyle;
        return false;
      }
      return true;
    });
    final style = (inherited?.style ?? const TextStyle()).merge(text.style);
    // The fallback is Flutter's 48 px monospace, red and double underlined.
    expect(
      style.fontSize,
      lessThan(40),
      reason: '"${text.data}" renders huge',
    );
    expect(
      style.fontFamily,
      isNot('monospace'),
      reason: '"${text.data}" renders with the fallback style',
    );
    final decoration = style.decoration ?? TextDecoration.none;
    expect(
      decoration.contains(TextDecoration.underline),
      isFalse,
      reason: '"${text.data}" renders underlined',
    );
  }
}
