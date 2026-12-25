import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart'
    show BoxFit, FocusManager, Icons, Key, Offset, RawImage, TextField;
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/scanner_page.dart';
import 'package:rhydesk/src/session_overlay.dart';

/// Task rd28: the shared session screen's visible states — Connecting,
/// Waiting for host approval, Viewing, View only, Reconnecting,
/// `Ended: <reason>` — the toolbar (fit, actual size, full screen, keyboard,
/// Disconnect), the touch gestures (drag moves, tap clicks, long-press
/// right-clicks), the on-screen keyboard panel, the coordinate transform and
/// the "Update address" / "Exchange fresh QR" actions. The fake backend drives
/// the phases; the injected clock keeps every pump deterministic.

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

/// The session bar's peer name, scoped to the overlay: the page behind it
/// carries the same name in its own computer card.
Finder barName(String name) =>
    find.descendant(of: find.byType(SessionOverlay), matching: find.text(name));

SessionState viewing({bool control = true}) => SessionState(
  phase: 'viewing',
  alias: 'Studio PC',
  deviceId: 'studio',
  route: '192.168.1.20:21001',
  granted: control ? ['view', 'control'] : ['view'],
  control: control,
  clipboard: false,
);

/// Open the app, press Connect and land on the Connecting card.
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
  group('the coordinate transform', () {
    test('fit letterboxes a landscape frame in a portrait box', () {
      // A 1920x1080 host frame in a 1080x1920 phone box: the contain fit
      // scales by 0.5625 and centres it; the box centre lands on the frame
      // centre and the frame's top-left corner on the host origin.
      final centre = hostPoint(
        actualSize: false,
        devicePixelRatio: 1.0,
        frameWidth: 1920,
        frameHeight: 1080,
        boxWidth: 1080,
        boxHeight: 1920,
        local: const Offset(540, 960),
      );
      expect(centre.dx, closeTo(960, 0.001));
      expect(centre.dy, closeTo(540, 0.001));

      // The letterbox band above the frame is 656.25 px tall; its bottom edge
      // is the frame's top edge.
      final corner = hostPoint(
        actualSize: false,
        devicePixelRatio: 1.0,
        frameWidth: 1920,
        frameHeight: 1080,
        boxWidth: 1080,
        boxHeight: 1920,
        local: const Offset(0, 656.25),
      );
      expect(corner.dx, closeTo(0, 0.001));
      expect(corner.dy, closeTo(0, 0.001));
    });

    test('fit maps a same-shape box one to one', () {
      final point = hostPoint(
        actualSize: false,
        devicePixelRatio: 1.0,
        frameWidth: 800,
        frameHeight: 600,
        boxWidth: 800,
        boxHeight: 600,
        local: const Offset(400, 300),
      );
      expect(point.dx, closeTo(400, 0.001));
      expect(point.dy, closeTo(300, 0.001));
    });

    test('actual size shows one host pixel per screen pixel', () {
      // Centred in the box: the frame's top-left corner sits at (112, 84).
      final corner = hostPoint(
        actualSize: true,
        devicePixelRatio: 1.0,
        frameWidth: 800,
        frameHeight: 600,
        boxWidth: 1024,
        boxHeight: 768,
        local: const Offset(112, 84),
      );
      expect(corner.dx, 0);
      expect(corner.dy, 0);

      final middle = hostPoint(
        actualSize: true,
        devicePixelRatio: 1.0,
        frameWidth: 800,
        frameHeight: 600,
        boxWidth: 1024,
        boxHeight: 768,
        local: const Offset(512, 384),
      );
      expect(middle.dx, 400);
      expect(middle.dy, 300);
    });

    test('actual size on a 2x screen is one host pixel per physical pixel', () {
      // Issue #38: a 800x600 frame on a devicePixelRatio 2 screen is painted
      // at 400x300 logical pixels, centred in the 1024x768 box, so its
      // top-left corner sits at (312, 234) logical.
      final corner = hostPoint(
        actualSize: true,
        devicePixelRatio: 2.0,
        frameWidth: 800,
        frameHeight: 600,
        boxWidth: 1024,
        boxHeight: 768,
        local: const Offset(312, 234),
      );
      expect(corner.dx, 0);
      expect(corner.dy, 0);

      // Two logical pixels are two physical pixels, so a point 200 logical
      // right and 100 logical below the corner is host pixel (400, 200): the
      // frame is not upscaled by the ratio.
      final middle = hostPoint(
        actualSize: true,
        devicePixelRatio: 2.0,
        frameWidth: 800,
        frameHeight: 600,
        boxWidth: 1024,
        boxHeight: 768,
        local: const Offset(512, 334),
      );
      expect(middle.dx, 400);
      expect(middle.dy, 200);
    });

    test('points outside the frame clamp to its edges', () {
      final point = hostPoint(
        actualSize: false,
        devicePixelRatio: 1.0,
        frameWidth: 800,
        frameHeight: 600,
        boxWidth: 800,
        boxHeight: 600,
        local: const Offset(-50, 700),
      );
      expect(point.dx, 0);
      expect(point.dy, 599);
    });
  });

  group('friendly reasons', () {
    test('the bridge errors map to plain language without protocol words', () {
      expect(friendlySessionReason(null), 'The session ended.');
      expect(friendlySessionReason(''), 'The session ended.');
      expect(
        friendlySessionReason('protocol error: host denied: access revoked'),
        'The computer declined the request.',
      );
      expect(
        friendlySessionReason(
          'invalid input: no route for Studio PC: pair it first',
        ),
        'No direct route from here.',
      );
      expect(
        friendlySessionReason('I/O error: Connection refused (os error 111)'),
        'The computer could not be reached.',
      );
      expect(
        friendlySessionReason(
          'transport failed: noise error: unexpected message',
        ),
        'The computers could not secure the connection. Pair again to refresh it.',
      );
      expect(
        friendlySessionReason('the host ended the session'),
        'The computer closed the session.',
      );
      expect(
        friendlySessionReason(
          'transport failed: peer identity is not the pinned key',
        ),
        "This computer's key changed. Remove it here and pair it again.",
      );
      // An unmapped message that carries protocol words still never surfaces.
      expect(
        friendlySessionReason('the grant was refused by FFI'),
        'The session ended.',
      );
    });

    test('route loss is what offers the route actions', () {
      expect(
        sessionRouteLost(
          'invalid input: no route for Studio PC: pair it first',
        ),
        isTrue,
      );
      expect(sessionRouteLost('I/O error: Connection refused'), isTrue);
      expect(
        sessionRouteLost('transport failed: stream error: connection reset'),
        isTrue,
      );
      expect(
        sessionRouteLost('protocol error: host denied: access revoked'),
        isFalse,
      );
      expect(sessionRouteLost(null), isFalse);
    });
  });

  testWidgets('the reconnecting state is visible with one Disconnect', (
    tester,
  ) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = const SessionState(
      phase: 'reconnecting',
      granted: [],
      control: false,
      clipboard: false,
    );
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('Reconnecting to Studio PC'), findsOneWidget);
    expect(
      find.text('The computer closed the session; trying again.'),
      findsOneWidget,
    );
    expect(find.text('Disconnect'), findsOneWidget);

    await tester.tap(find.text('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets(
    'full screen asks the window for OS full screen, hints how to leave, and F11 stays local',
    (tester) async {
      final calls = <Object?>[];
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('rhydesk/window'),
        (call) async {
          calls.add('${call.method}:${call.arguments}');
          return null;
        },
      );
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          const MethodChannel('rhydesk/window'),
          null,
        ),
      );

      final backend = seededBackend();
      await openConnected(tester, backend);
      backend.session = viewing();
      backend.frames.add(tinyFrame());
      await tester.pump(const Duration(seconds: 1));

      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump();
      expect(calls, ['setFullscreen:true']);
      expect(find.textContaining('F11 leaves full screen'), findsOneWidget);
      // The bar and its toast slide away together after the intro, unless the
      // bar is pinned.
      await tester.pump(fullscreenHintDuration);
      await tester.pump();
      expect(find.textContaining('F11 leaves full screen'), findsNothing);

      // F11 leaves full screen and is never sent to the host. Tap the real
      // input surface — the frame's Listener, not the painted image — and
      // assert it holds the focus the keystroke needs (issue #21).
      await tester.tap(find.byKey(const Key('session-input')));
      await tester.pump();
      expect(FocusManager.instance.primaryFocus?.debugLabel, 'session-frame');
      final before = backend.spawned.length;
      await tester.sendKeyEvent(LogicalKeyboardKey.f11);
      await tester.pump();
      expect(calls, ['setFullscreen:true', 'setFullscreen:false']);
      expect(
        backend.spawned.sublist(before).where((call) => call.first == 'key'),
        isEmpty,
      );
      expect(find.byIcon(Icons.fullscreen), findsOneWidget);

      await tester.tap(find.byTooltip('Disconnect'));
      await tester.pump();
      await tester.pumpAndSettle();
    },
  );

  testWidgets(
    'the viewing toolbar carries fit, actual size, full screen and keyboard',
    (tester) async {
      final backend = seededBackend();
      await openConnected(tester, backend);

      backend.session = viewing();
      backend.frames.add(tinyFrame());
      await tester.pump(const Duration(seconds: 1));
      // One continuous bar: the pill's five controls and the one red
      // disconnect, and nothing else floating on its own.
      expect(find.byIcon(Icons.fit_screen), findsOneWidget);
      expect(find.byIcon(Icons.aspect_ratio), findsOneWidget);
      expect(find.byIcon(Icons.keyboard), findsOneWidget);
      expect(find.byIcon(Icons.delete_outline), findsOneWidget);
      expect(find.byIcon(Icons.fullscreen), findsOneWidget);
      expect(find.byTooltip('Disconnect'), findsOneWidget);

      // Actual size is a control of the pill: it changes how the frame paints.
      // Actual size fills the frame's devicePixelRatio-scaled box, so one host
      // pixel lands on one physical screen pixel (issue #38).
      final frameFinder = find.byKey(const Key('session-frame'));
      expect(tester.widget<RawImage>(frameFinder).fit, BoxFit.contain);
      await tester.tap(find.byIcon(Icons.aspect_ratio));
      await tester.pump();
      expect(tester.widget<RawImage>(frameFinder).fit, BoxFit.fill);

      // Full screen keeps the bar — it slides down with the intro — and the
      // pill's own exit control gives the window back.
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump();
      expect(find.byIcon(Icons.fullscreen_exit), findsOneWidget);
      expect(find.byIcon(Icons.keyboard), findsOneWidget);
      await tester.tap(find.byIcon(Icons.fullscreen_exit));
      await tester.pump();
      expect(find.byIcon(Icons.fullscreen), findsOneWidget);

      // The keyboard panel opens with the letter, shift, space and key rows.
      await tester.tap(find.byIcon(Icons.keyboard));
      await tester.pump();
      expect(find.text('Shift'), findsOneWidget);
      expect(find.text('Space'), findsOneWidget);
      expect(find.text('Backspace'), findsOneWidget);
      expect(find.text('Enter'), findsOneWidget);
      expect(find.text('a'), findsOneWidget);
      expect(find.text('z'), findsOneWidget);

      await tester.tap(find.byTooltip('Disconnect'));
      await tester.pump();
      await tester.pumpAndSettle();
    },
  );

  testWidgets(
    'the session warning is a red banner with one Dismiss, and the tap clears it',
    (tester) async {
      final backend = seededBackend();
      await openConnected(tester, backend);

      final nowSecsNow = DateTime.now().millisecondsSinceEpoch ~/ 1000;
      backend.session = SessionState(
        phase: 'viewing',
        alias: 'Studio PC',
        deviceId: 'studio',
        route: '192.168.1.20:21001',
        granted: ['view', 'control'],
        control: true,
        clipboard: false,
        warning: WarningInfo(
          time: BigInt.from(nowSecsNow),
          who: 'Unknown device',
          address: '192.168.1.77',
          place: '',
          reason: 'Somebody is already connected',
          known: false,
          mesh: false,
          more: 2,
        ),
      );
      backend.frames.add(tinyFrame());
      await tester.pump(const Duration(seconds: 1));

      // qr4b step 7: big and on top - a bold title of at least 20 px, then
      // separate lines for who, where, when and why, the folded attempts
      // counted as "and 2 more attempts", in local time.
      final title = tester.widget<Text>(find.text('Someone else is trying to connect'));
      final titleStyle = title.style!;
      expect(titleStyle.fontSize, greaterThanOrEqualTo(20));
      expect(titleStyle.fontWeight, FontWeight.bold);
      expect(find.text('Unknown device'), findsOneWidget);
      expect(find.text('192.168.1.77'), findsOneWidget);
      expect(find.text('Somebody is already connected'), findsOneWidget);
      expect(find.textContaining('today at'), findsOneWidget);
      expect(find.text('and 2 more attempts'), findsOneWidget);
      expect(find.text('Dismiss'), findsOneWidget);

      await tester.tap(find.text('Dismiss'));
      await tester.pump(const Duration(seconds: 1));
      expect(find.text('Dismiss'), findsNothing);
      expect(find.text('Someone else is trying to connect'), findsNothing);

      await tester.tap(find.byTooltip('Disconnect'));
      await tester.pump();
      await tester.pumpAndSettle();
    },
  );

  testWidgets('the view-only mode chip shows and input stays dropped', (
    tester,
  ) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = viewing(control: false);
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));
    // The mode chip replaces the old view-only banner: the bar says what the
    // session is, and the host granted no control.
    expect(barName('Studio PC'), findsOneWidget);
    expect(find.text('View only'), findsOneWidget);
    expect(
      find.text('View only — the host did not grant control.'),
      findsNothing,
    );

    // A tap and a key forward nothing without control (design 06).
    final before = backend.spawned.length;
    final gesture = await tester.startGesture(
      tester.getRect(find.byType(SessionOverlay)).center,
    );
    await gesture.up();
    await tester.pump();
    await tester.sendKeyDownEvent(LogicalKeyboardKey.arrowUp);
    await tester.pump();
    expect(backend.spawned.length, before);

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('a tap clicks and a long-press right-clicks', (tester) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = viewing();
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));

    // A tap (press and release without travel) clicks at the tapped pixel.
    final tap = await tester.startGesture(
      tester.getRect(find.byType(SessionOverlay)).center,
    );
    await tap.up();
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['button', 'left', 'true'],
        ['button', 'left', 'false'],
      ]),
    );

    // A held press right-clicks once, and the release adds nothing.
    final hold = await tester.startGesture(
      tester.getRect(find.byType(SessionOverlay)).center,
    );
    await tester.pump(const Duration(milliseconds: 600));
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['button', 'right', 'true'],
        ['button', 'right', 'false'],
      ]),
    );
    await hold.up();
    await tester.pump();

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('the keyboard panel sends text and the special keys', (
    tester,
  ) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = viewing();
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));
    await tester.tap(find.byIcon(Icons.keyboard));
    await tester.pump();

    // Shift is sticky: the next letter is upper case, then it drops.
    await tester.tap(find.text('Shift'));
    await tester.pump();
    await tester.tap(find.text('a'));
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['text', 'A'],
      ]),
    );
    await tester.tap(find.text('b'));
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['text', 'A'],
        ['text', 'b'],
      ]),
    );

    await tester.tap(find.text('Space'));
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['text', ' '],
      ]),
    );

    // Backspace and enter are X11 keysyms 0xff08 and 0xff0d, pressed and
    // released through the same authenticated path.
    await tester.tap(find.text('Backspace'));
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['key', '65288', 'true'],
        ['key', '65288', 'false'],
      ]),
    );
    await tester.tap(find.text('Enter'));
    await tester.pump();
    expect(
      backend.spawned,
      containsAllInOrder(<List<String>>[
        ['key', '65293', 'true'],
        ['key', '65293', 'false'],
      ]),
    );

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets(
    'the lost-route ended card offers Use a new way in and Exchange fresh QR',
    (tester) async {
      final backend = seededBackend();
      final controller = await openConnected(tester, backend);

      backend.session = const SessionState(
        phase: 'failed',
        error: 'invalid input: no route for Studio PC: pair it first',
        granted: [],
        control: false,
        clipboard: false,
      );
      await tester.pump(const Duration(seconds: 1));
      expect(find.text('Ended: No direct route from here.'), findsOneWidget);
      expect(find.text('Use a new way in'), findsOneWidget);
      expect(find.text('Exchange fresh QR'), findsOneWidget);
      expect(find.text('Close'), findsOneWidget);

      // Use a new way in stores the manual route and dials again on it; the
      // device id is resolved from the list because the session never connected.
      await tester.tap(find.text('Use a new way in'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.widgetWithText(TextField, 'Way in'),
        '192.168.1.30:21001',
      );
      await tester.tap(find.text('Save'));
      await tester.pump();
      expect(
        backend.spawned,
        containsAllInOrder(<List<String>>[
          ['update-route', 'studio', '192.168.1.30:21001'],
          ['connect', 'Studio PC'],
        ]),
      );
      expect(controller.session!.phase, 'connecting');

      await tester.tap(find.text('Disconnect'));
      await tester.pump();
      await tester.pumpAndSettle();
    },
  );

  testWidgets(
    'Exchange fresh QR ends the run and opens the camera on the phone',
    (tester) async {
      final backend = FakeBackend(
        machine: MachineInfo(
          deviceId: 'fake-machine-device-id',
          fingerprint: 'FAKE01',
          displayName: 'Pixel',
          incomingEnabled: false,
          theme: 'system',
          notifyConnected: true,
        ),
        computers: [
          testRow(
            deviceId: 'studio',
            alias: 'Studio PC',
            advertisedName: 'studio.local',
            status: 'Online',
            routes: ['192.168.1.20:21001'],
          ),
        ],
      );
      final controller = Controller(backend: backend, clock: () => now)
        ..refresh();
      await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Computers'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Connect').first);
      await tester.pump(const Duration(milliseconds: 300));
      await tester.pump();

      backend.session = const SessionState(
        phase: 'failed',
        error: 'I/O error: Connection refused (os error 111)',
        granted: [],
        control: false,
        clipboard: false,
      );
      await tester.pump(const Duration(seconds: 1));
      expect(
        find.text('Ended: The computer could not be reached.'),
        findsOneWidget,
      );

      await tester.tap(find.text('Exchange fresh QR'));
      await tester.pump();
      expect(controller.session!.phase, 'idle');
      expect(find.byType(QrScanner), findsOneWidget);
    },
  );

  testWidgets('a declined session offers only Close', (tester) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = const SessionState(
      phase: 'failed',
      error: 'protocol error: host denied: access revoked',
      granted: [],
      control: false,
      clipboard: false,
    );
    await tester.pump(const Duration(seconds: 1));
    expect(
      find.text('Ended: The computer declined the request.'),
      findsOneWidget,
    );
    expect(find.text('Use a new way in'), findsNothing);
    expect(find.text('Exchange fresh QR'), findsNothing);
    expect(find.text('Close'), findsOneWidget);

    await tester.tap(find.text('Close'));
    await tester.pump();
    await tester.pumpAndSettle();
  });
}
