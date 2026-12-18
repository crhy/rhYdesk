import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' show Image, Offset;
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/session_overlay.dart';

/// Task rd26: the in-app session screen — the Tailremote-style single flow:
/// Connecting -> Waiting for host approval -> Viewing, one clear Disconnect,
/// plain-language errors, and input only while the host granted control
/// (design 06). The fake backend drives the phases; the injected clock keeps
/// every pump deterministic (never sleep in tests).

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

/// The remote frame's image, and only that one (rd45): the session bar carries
/// a brand-mark image beside it, so the frame is found by the gapless playback
/// the viewer sets and the brand art does not.
final frameImage = find.byWidgetPredicate(
  (widget) => widget is Image && widget.gaplessPlayback,
);

/// The session bar's peer name, scoped to the overlay: the page behind it
/// carries the same name in its own computer card.
Finder barName(String name) => find.descendant(
  of: find.byType(SessionOverlay),
  matching: find.text(name),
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
      platform: 'Windows',
      status: 'Online',
      routes: ['192.168.1.20:21001'],
    ),
  ],
);

/// Open the app, press Connect and land on the Connecting card. The session
/// is live from here, so tests pump explicitly and only settle after the
/// session ends, leaving no pending timer behind.
Future<Controller> openConnected(
  WidgetTester tester,
  FakeBackend backend,
) async {
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Connect').first);
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pump();
  return controller;
}

void main() {
  testWidgets('Connecting, Waiting for host approval, Viewing, Disconnect', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openConnected(tester, backend);

    // Connecting: the card names the target and offers one Disconnect.
    expect(find.text('Connecting to Studio PC'), findsOneWidget);
    expect(
      find.text('Dialling the computer over its direct route.'),
      findsOneWidget,
    );
    expect(find.text('Disconnect'), findsOneWidget);

    // The host received the request and waits for its answer.
    backend.session = const SessionState(
      phase: 'waiting_for_approval',
      granted: [],
      control: false,
    );
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('Waiting for host approval on Studio PC'), findsOneWidget);
    expect(
      find.text('Accept the request on the host computer.'),
      findsOneWidget,
    );

    // Approved with control: frames flow and the screen shows them.
    backend.session = const SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: ['view', 'control'],
      control: true,
    );
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));
    expect(barName('Studio PC'), findsOneWidget);
    expect(find.text('Viewing'), findsOneWidget);
    expect(frameImage, findsOneWidget);
    // The previous frame stays painted while the next decodes: without
    // gapless playback every frame blanked the view (the flicker rhY saw).
    expect(tester.widget<Image>(frameImage).gaplessPlayback, isTrue);

    // Backspace travels as its key only: never also as its character (0x08),
    // which the host cannot type ("no keycode for keysym 0x8").
    final beforeKeys = backend.spawned.length;
    await tester.sendKeyEvent(LogicalKeyboardKey.backspace);
    final sent = backend.spawned.sublist(beforeKeys);
    expect(sent, [
      ['key', '${0xff08}', 'true'],
      ['key', '${0xff08}', 'false'],
    ]);

    // The one red disconnect ends the run: the screen closes and nothing
    // polls, so the test settles without a pending timer.
    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    expect(backend.spawned.last, ['disconnect']);
    expect(controller.session!.phase, 'idle');
    expect(barName('Studio PC'), findsNothing);
    await tester.pumpAndSettle();
  });

  testWidgets('a view-only session shows the note and forwards no input', (
    tester,
  ) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = const SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: ['view'],
      control: false,
    );
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));
    expect(barName('Studio PC'), findsOneWidget);
    // The mode chip replaces the old view-only banner.
    expect(find.text('View only'), findsOneWidget);
    expect(frameImage, findsOneWidget);

    // Design 06: without control the screen forwards nothing, so the wire
    // never sees a refusal. The gesture presses the frame surface itself.
    final before = backend.spawned.length;
    final gesture = await tester.startGesture(
      tester.getRect(find.byType(SessionOverlay)).center,
    );
    await gesture.up();
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.arrowUp);
    await tester.pump();
    expect(backend.spawned.length, before);
    expect(backend.spawned.where((call) => call[0] == 'button'), isEmpty);
    expect(backend.spawned.where((call) => call[0] == 'key'), isEmpty);

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('pointer moves and keys flow while viewing with control', (
    tester,
  ) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = const SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: ['view', 'control'],
      control: true,
    );
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));

    // A touch drag moves the pointer and never clicks (task rd28: drag moves,
    // tap clicks); the exact host pixel depends on the fit, so the test pins
    // that moves were forwarded and no button fired.
    final gesture = await tester.startGesture(
      tester.getRect(find.byType(SessionOverlay)).center,
    );
    await gesture.moveBy(const Offset(24, 24));
    await gesture.up();
    await tester.pump();
    expect(
      backend.spawned.where((call) => call[0] == 'pointer-move'),
      isNotEmpty,
    );
    expect(backend.spawned.where((call) => call[0] == 'button'), isEmpty);

    // A mapped key sends its X11 keysym on press and release.
    await tester.sendKeyDownEvent(LogicalKeyboardKey.arrowUp);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.arrowUp);
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['key', '65362', 'true'],
        ['key', '65362', 'false'],
      ]),
    );

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('a failed session shows the friendly reason and closes', (
    tester,
  ) async {
    final backend = seededBackend();
    final controller = await openConnected(tester, backend);

    // The bridge's error is mapped to friendly language once (task rd28:
    // "Ended: <reason>", never a code or a protocol word), with one Close.
    backend.session = const SessionState(
      phase: 'failed',
      error: 'host denied: not today',
      granted: [],
      control: false,
    );
    await tester.pump(const Duration(seconds: 1));
    expect(
      find.text('Ended: The computer declined the request.'),
      findsOneWidget,
    );
    expect(find.textContaining('host denied'), findsNothing);
    expect(find.text('Close'), findsOneWidget);
    expect(find.text('Disconnect'), findsNothing);

    await tester.tap(find.text('Close'));
    await tester.pump();
    expect(controller.session!.phase, 'idle');
    expect(
      find.text('Ended: The computer declined the request.'),
      findsNothing,
    );
    await tester.pumpAndSettle();
  });
}
