// Task rd45 step 5e: the redesigned session top bar. One contiguous full-width
// bar carries the brand, the peer and its mode chip on the left, the segmented
// control pill in the middle and a single red disconnect at 75% of the width.
// These tests pin the bar's geometry (the red X never leaves 75% and never
// overlaps the pill, folding into a More menu on narrow widths), the one
// disconnect control ending the session, the full-screen toggle living in the
// pill and only toggling full screen, the full-screen bar's reveal/hide timing
// (top-edge dwell, 1 s hide, the pin, Ctrl+Alt+Home), the phone's pull tab and
// that the bar never wraps. The fake backend drives the session and the
// injected clock keeps every pump deterministic.
//
// The harness mounts the SessionOverlay alone at an exact size rather than the
// whole app: the bar's geometry is what is under test, and the app shell
// around it has its own narrow-width layout that would only add noise. The
// app-level flow (Connect -> Connecting -> Viewing) is covered by
// session_test.dart and rd28_session_test.dart.
import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/session_overlay.dart';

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

/// The one continuous bar and the controls inside it.
final barKey = find.byKey(const Key('session-bar'));
final pillKey = find.byKey(const Key('session-pill'));
final pullTabKey = find.byKey(const Key('session-pull-tab'));

Finder redX() => find.descendant(of: barKey, matching: find.byIcon(Icons.close));

/// The red disconnect's 44 px circle: its centre is the icon's centre, so the
/// bounds are the icon's centre plus or minus the radius.
Offset redXCenter(WidgetTester tester) => tester.getCenter(redX());
double redXLeft(WidgetTester tester) => redXCenter(tester).dx - 22;
double redXRight(WidgetTester tester) => redXCenter(tester).dx + 22;

/// Mount the session overlay at an exact pixel size, already in a live
/// session. With [frame] a first frame is on screen — the frame area the
/// full-screen top-edge dwell watches.
Future<Controller> mountBar(
  WidgetTester tester,
  Size size, {
  bool phone = false,
  bool frame = false,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);

  final backend = seededBackend();
  final controller = Controller(backend: backend, clock: () => now);
  backend.session = viewing();
  if (frame) backend.frames.add(tinyFrame());
  controller.refresh();

  await tester.pumpWidget(
    MaterialApp(
      home: ListenableBuilder(
        listenable: controller,
        builder: (context, _) =>
            SessionOverlay(controller: controller, phone: phone),
      ),
    ),
  );
  await tester.pump();
  expect(barKey, findsOneWidget, reason: 'the bar is up in a live session');
  return controller;
}

/// End the session and let the tree settle, so no controller poll timer and
/// no bar timer is left pending when the test ends.
Future<void> endSession(WidgetTester tester, Controller controller) async {
  controller.disconnectSession();
  await tester.pump();
  await tester.pumpAndSettle();
}

/// Record the window channel's full-screen calls without touching a real
/// window: the in-app bar is what these tests are about.
void mockWindowChannel(WidgetTester tester) {
  tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
    const MethodChannel('rhydesk/window'),
    (call) async => null,
  );
  addTearDown(
    () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('rhydesk/window'),
      null,
    ),
  );
}

void main() {
  group('the bar geometry', () {
    testWidgets('the red disconnect centre sits within 2 px of 75% width', (
      tester,
    ) async {
      for (final size in const [Size(1920, 1080), Size(1366, 768)]) {
        final controller = await mountBar(tester, size);
        final barWidth = tester.getSize(barKey).width;
        expect(barWidth, closeTo(size.width, 1.0),
            reason: 'the bar is the full window width');
        expect(redXCenter(tester).dx, closeTo(0.75 * barWidth, 2.0));
        await endSession(tester, controller);
      }
    });

    testWidgets('the red disconnect never overlaps the pill at 390 px', (
      tester,
    ) async {
      final controller = await mountBar(tester, const Size(390, 844));
      // Folded below 700 px: the pill is a More menu plus the full-screen
      // toggle, which stays visible longest.
      expect(
        find.descendant(of: pillKey, matching: find.byIcon(Icons.more_horiz)),
        findsOneWidget,
      );
      final pillRight = tester.getRect(pillKey).right;
      // The 75% point is clear of the centred pill here, so the button stays
      // at 75% and still clears the pill by a gap.
      expect(redXCenter(tester).dx, closeTo(0.75 * 390, 2.0));
      expect(redXLeft(tester) - pillRight, greaterThanOrEqualTo(8.0));
      expect(redXRight(tester), lessThanOrEqualTo(390.0));
      await endSession(tester, controller);
    });

    testWidgets(
      'the red disconnect is nudged right of the pill when 75% collides',
      (tester) async {
        // Below ~280 px the folded pill would reach past the 75% point; the
        // button is nudged to the nearest free slot so the two never overlap.
        final controller = await mountBar(tester, const Size(260, 600));
        final pillRight = tester.getRect(pillKey).right;
        expect(redXCenter(tester).dx, greaterThan(0.75 * 260));
        expect(redXLeft(tester), greaterThanOrEqualTo(pillRight + 8.0));
        expect(redXRight(tester), lessThanOrEqualTo(260.0));
        await endSession(tester, controller);
      },
    );

    testWidgets('the bar never wraps to a second row at 390 px', (tester) async {
      final controller = await mountBar(tester, const Size(390, 844));
      // One 48 px row. A wrap would have to grow the bar past its fixed
      // height, and any RenderFlex that could not fit would already have
      // failed the test during the pump.
      expect(tester.getSize(barKey).height, 48.0);
      expect(tester.getSize(pillKey).height, lessThanOrEqualTo(48.0));
      await endSession(tester, controller);
    });
  });

  group('the one disconnect control', () {
    testWidgets('the red X is the only disconnect and it ends the session', (
      tester,
    ) async {
      final controller = await mountBar(tester, const Size(1366, 768));
      // One disconnect: the red circle (tooltip + semantics), and no text
      // button anywhere on the bar.
      expect(find.byTooltip('Disconnect'), findsOneWidget);
      expect(
        find.descendant(of: barKey, matching: find.text('Disconnect')),
        findsNothing,
      );
      expect(find.text('Disconnect'), findsNothing);

      await tester.tap(find.byTooltip('Disconnect'));
      await tester.pump();
      await tester.pumpAndSettle();
      expect(controller.session!.phase, 'idle');
      expect(barKey, findsNothing);
    });

    testWidgets('the red X is a red circle outside the pill', (tester) async {
      final controller = await mountBar(tester, const Size(1366, 768));
      final circle = tester.widget<Container>(
        find
            .ancestor(
              of: redX(),
              matching: find.byWidgetPredicate(
                (w) =>
                    w is Container &&
                    w.decoration is BoxDecoration &&
                    (w.decoration as BoxDecoration).shape == BoxShape.circle,
              ),
            )
            .first,
      );
      // One red disconnect, clearly not a neutral glass segment of the pill.
      expect((circle.decoration! as BoxDecoration).color, const Color(0xFFE53935));
      final pill = tester.getRect(pillKey);
      final x = tester.getRect(redX());
      expect(x.left, greaterThan(pill.right));
      await endSession(tester, controller);
    });
  });

  group('the full-screen toggle', () {
    testWidgets('lives in the pill and only toggles full screen', (tester) async {
      final calls = <String>[];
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
      final controller = Controller(backend: backend, clock: () => now);
      backend.session = viewing();
      controller.refresh();
      await tester.pumpWidget(
        MaterialApp(
          home: ListenableBuilder(
            listenable: controller,
            builder: (context, _) => SessionOverlay(controller: controller),
          ),
        ),
      );
      await tester.pump();

      // The toggle is a segment of the pill, not a floating control.
      expect(
        find.descendant(of: pillKey, matching: find.byIcon(Icons.fullscreen)),
        findsOneWidget,
      );

      final before = backend.spawned.length;
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump();
      expect(calls, ['setFullscreen:true']);
      // Only full screen changed: the session is still live and no input went
      // to the host.
      expect(controller.session!.phase, 'viewing');
      expect(backend.spawned.length, before);
      expect(find.byIcon(Icons.fullscreen_exit), findsOneWidget);

      await tester.tap(find.byIcon(Icons.fullscreen_exit));
      await tester.pump();
      expect(calls, ['setFullscreen:true', 'setFullscreen:false']);
      expect(controller.session!.phase, 'viewing');
      expect(find.byIcon(Icons.fullscreen), findsOneWidget);

      await endSession(tester, controller);
    });
  });

  group('the full-screen bar reveal and hide', () {
    testWidgets('shows for the 3 s intro then draws nothing over the desktop', (
      tester,
    ) async {
      mockWindowChannel(tester);
      final controller = await mountBar(tester, const Size(1366, 768));
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump();
      // The intro toast is up with the bar.
      expect(find.textContaining('F11 leaves full screen'), findsOneWidget);
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));

      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();
      // After the intro the bar and its toast have slid away: nothing of
      // rhYdesk is drawn over the remote desktop.
      expect(find.textContaining('F11 leaves full screen'), findsNothing);
      expect(tester.getTopLeft(barKey).dy, lessThan(0));
      await endSession(tester, controller);
    });

    testWidgets('the top edge reveals it after a 300 ms dwell', (tester) async {
      mockWindowChannel(tester);
      final controller = await mountBar(
        tester,
        const Size(1366, 768),
        frame: true,
      );
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, lessThan(0));

      final gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await gesture.addPointer();
      addTearDown(gesture.removePointer);
      await gesture.moveTo(const Offset(200, 1));
      await tester.pump(const Duration(milliseconds: 200));
      // A dwell shorter than 300 ms has not revealed it yet.
      expect(tester.getTopLeft(barKey).dy, lessThan(0));
      await tester.pump(const Duration(milliseconds: 200));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));
      await endSession(tester, controller);
    });

    testWidgets('a quick pass through the top edge does not reveal it', (
      tester,
    ) async {
      mockWindowChannel(tester);
      final controller = await mountBar(
        tester,
        const Size(1366, 768),
        frame: true,
      );
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();

      final gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await gesture.addPointer();
      addTearDown(gesture.removePointer);
      // Rest on the edge, then leave it before the 300 ms dwell elapses: the
      // dwell drops the moment the pointer leaves and the bar stays away.
      await gesture.moveTo(const Offset(200, 1));
      await tester.pump();
      await gesture.moveTo(const Offset(200, 300));
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, lessThan(0));
      await endSession(tester, controller);
    });

    testWidgets('leaving the bar hides it 1 s later', (tester) async {
      mockWindowChannel(tester);
      final controller = await mountBar(tester, const Size(1366, 768));
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump();
      // Pin it so the 3 s intro does not interfere, then unpin with the
      // pointer away: that arms the 1 s hide.
      await tester.tap(find.byIcon(Icons.push_pin));
      await tester.pump();
      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));

      await tester.tap(find.byIcon(Icons.push_pin));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 900));
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));
      await tester.pump(const Duration(milliseconds: 300));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, lessThan(0));
      await endSession(tester, controller);
    });

    testWidgets('the pin keeps the bar shown past the intro', (tester) async {
      mockWindowChannel(tester);
      final controller = await mountBar(tester, const Size(1366, 768));
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump();
      await tester.tap(find.byIcon(Icons.push_pin));
      await tester.pump();
      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();
      // Pinned: the bar is still down after the intro would have hidden it.
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));
      await endSession(tester, controller);
    });

    testWidgets('Ctrl+Alt+Home reveals the bar without the mouse', (
      tester,
    ) async {
      mockWindowChannel(tester);
      final controller = await mountBar(
        tester,
        const Size(1366, 768),
        frame: true,
      );
      await tester.tap(find.byIcon(Icons.fullscreen));
      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, lessThan(0));

      await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyDownEvent(LogicalKeyboardKey.home);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.home);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
      await tester.pump();
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));
      await endSession(tester, controller);
    });
  });

  group('the phone bar', () {
    testWidgets('hides after 3 s idle and the pull tab reveals it', (
      tester,
    ) async {
      final controller = await mountBar(
        tester,
        const Size(390, 844),
        phone: true,
      );
      // The phone shows the bar on arrival, then hides it behind the pull tab.
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));
      await tester.pump(const Duration(seconds: 1));
      await tester.pump(const Duration(seconds: 3));
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, lessThan(0));
      expect(pullTabKey, findsOneWidget);

      // The pull tab is the frontmost target even though the hidden bar's
      // own MouseRegion still covers the top 48 px.
      await tester.tap(pullTabKey);
      await tester.pump();
      await tester.pumpAndSettle();
      expect(tester.getTopLeft(barKey).dy, closeTo(0, 0.5));
      expect(pullTabKey, findsNothing);

      await endSession(tester, controller);
    });
  });

  // qr3c: a session whose grant has no clipboard cannot paste, and the chip
  // must not change the inbound grant on the viewer's own computer - the
  // wrong machine. A tap shows the short message: turning clipboard on is a
  // setting on the host computer itself.
  testWidgets('the clipboard chip on a grant without it changes no permission and says where to turn it on',
      (tester) async {
    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = FakeBackend(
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
      access: [
        AccessRow(
          subject: 'studio',
          subjectName: 'Studio PC',
          fingerprint: 'FAKE01',
          scopes: ['view', 'control'],
          expiresAtSecs: null,
          revoked: false,
          unattendedUntilSecs: null,
        ),
      ],
    );
    final controller = Controller(backend: backend, clock: () => now);
    // A session with view and control but no clipboard.
    backend.session = viewing();
    controller.refresh();

    await tester.pumpWidget(
      MaterialApp(
        home: ListenableBuilder(
          listenable: controller,
          builder: (context, _) =>
              SessionOverlay(controller: controller, phone: false),
        ),
      ),
    );
    await tester.pump();
    expect(barKey, findsOneWidget, reason: 'the bar is up in a live session');

    await tester.tap(find.byIcon(Icons.content_paste_go));
    await tester.pumpAndSettle();

    // qr3b step 8: the chip shows a message instead of changing the inbound
    // grant on the viewer's own computer.
    expect(
      backend.listAccess().single.scopes,
      ['view', 'control'],
      reason: 'the tap changes no permission on any computer',
    );
    expect(
      find.text(
        'Copy and paste is off for this computer. Turn it on on Studio PC: rhYdesk, Access, Clipboard.',
      ),
      findsOneWidget,
      reason: 'the tap shows the short message',
    );

    await endSession(tester, controller);
  });

  // Task rk9 step 3: a .deb upgrade swaps the file under the running app,
  // which keeps the old code. The bar shows one line asking for a restart.
  group('the replaced-binary line', () {
    testWidgets('a replaced binary shows one restart line in the bar', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final backend = seededBackend();
      final controller = Controller(
        backend: backend,
        clock: () => now,
        binaryReplaced: true,
      );
      backend.session = viewing();
      controller.refresh();

      await tester.pumpWidget(
        MaterialApp(
          home: ListenableBuilder(
            listenable: controller,
            builder: (context, _) =>
                SessionOverlay(controller: controller, phone: false),
          ),
        ),
      );
      await tester.pump();
      expect(barKey, findsOneWidget, reason: 'the bar is up in a live session');
      expect(
        find.text('App updated - restart it to run the new version'),
        findsOneWidget,
        reason: 'the one line asks for a restart',
      );

      await endSession(tester, controller);
    });

    testWidgets('a current binary shows no line', (tester) async {
      final controller = await mountBar(tester, const Size(1200, 800));
      expect(
        find.text('App updated - restart it to run the new version'),
        findsNothing,
        reason: 'the line appears only when the binary was replaced',
      );
      await endSession(tester, controller);
    });
  });
}