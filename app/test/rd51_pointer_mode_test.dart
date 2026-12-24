// Task rd51 (issue #21): two review findings on the session screen's input.
//
// Finding 2 (High): mouse button events carry no coordinates, so the first
// click of a session — or any click after the viewer was resized — could land
// wherever the host pointer was last positioned. The frame area must send the
// mapped host position (the same transform hover and touch use) BEFORE the
// button goes down, and the wheel must be targeted the same way.
//
// Finding 3 (Medium): the mode chip stayed on Viewing after a mouse click, a
// touch long-press or a scroll, because only tap and keyboard called the input
// callback. Every real control input must turn the chip to Controlling — in
// the wide (Viewing/Controlling) and compact (View/Ctrl) labels — and a new
// session must start on Viewing again.
//
// The decision the task asks for: hover alone does NOT count as control input.
// A cursor merely resting over the window ("a stationary mouse after
// connecting") moves the pointer but acts on nothing, so it leaves the chip on
// Viewing; only a button press, a long-press, a scroll or a key counts.
//
// The harness mounts the SessionOverlay alone at an exact size with a
// 1280x800 frame — the same mechanism as session_bar_test.dart. The frame is
// 1280x800 so the fit and actual-size mappings differ everywhere but the
// centre, and a click's host coordinates tell the views apart. The fake
// backend logs every forwarded input; the injected clock keeps every pump
// deterministic.

import 'dart:typed_data' show Uint8List;

import 'package:flutter/gestures.dart' show PointerDeviceKind;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/backend.dart';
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

/// A solid frame packed top-down BGRA, opaque, the way the session delivers
/// it: the controller uploads it straight to the engine.
SessionFrame solidFrame(int width, int height, int r, int g, int b) {
  final bytes = Uint8List(width * height * 4);
  for (var i = 0; i < bytes.length; i += 4) {
    bytes[i] = b;
    bytes[i + 1] = g;
    bytes[i + 2] = r;
    bytes[i + 3] = 0xFF;
  }
  return SessionFrame(seq: 1, width: width, height: height, bgra: bytes);
}

/// The frame surface that takes the pointer: the one Listener in the overlay
/// that carries every pointer callback (down, move, up, hover, cancel,
/// signal) around the session image. The session bar's segments each carry a
/// Listener of their own, so the callback set is what picks this one out.
Finder frameArea() => find.byWidgetPredicate(
  (widget) =>
      widget is Listener &&
      widget.onPointerDown != null &&
      widget.onPointerMove != null &&
      widget.onPointerUp != null &&
      widget.onPointerHover != null &&
      widget.onPointerCancel != null &&
      widget.onPointerSignal != null,
);

/// Mount the session overlay at an exact pixel size, already viewing with a
/// frame on screen. The windowed bar is 48 px tall, so the frame area below it
/// is the window minus its top 48 px.
Future<Controller> mountSession(
  WidgetTester tester,
  FakeBackend backend,
  Size size, {
  bool control = true,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);

  final controller = Controller(backend: backend, clock: () => now);
  backend.session = viewing(control: control);
  backend.frames.add(solidFrame(1280, 800, 30, 60, 90));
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
  final label = !control
      ? 'View only'
      : (size.width < 480 ? 'View' : 'Viewing');
  expect(find.text(label), findsOneWidget, reason: 'the mode chip is up');
  return controller;
}

/// End the session and let the tree settle, so no controller poll timer is
/// left pending when the test ends.
Future<void> endSession(WidgetTester tester, Controller controller) async {
  controller.disconnectSession();
  await tester.pump();
  await tester.pumpAndSettle();
}

/// A mouse click with no preceding hover: the pointer appears and clicks.
Future<void> mouseClick(WidgetTester tester, Offset at) async {
  final gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
  await gesture.addPointer();
  addTearDown(gesture.removePointer);
  await gesture.down(at);
  await gesture.up();
  await tester.pump();
}

/// One wheel notch at [at], dispatched the way the engine sends it: a pointer
/// signal event at the pointer's position.
Future<void> wheelAt(WidgetTester tester, Offset at, double dy) async {
  final wheel = TestPointer(1, PointerDeviceKind.mouse);
  wheel.hover(at); // positions the wheel; the hover event itself is dropped
  await tester.sendEventToBinding(wheel.scroll(Offset(0, dy)));
  await tester.pump();
}

void main() {
  group('the first click lands where the pointer is (issue #21, finding 2)', () {
    testWidgets(
      'a mouse click sends the mapped position before the button',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );
        // The windowed frame area: full width under the 48 px bar.
        final rect = tester.getRect(frameArea());
        expect(rect.left, 0.0);
        expect(rect.top, 48.0);
        expect(rect.width, 1366.0);
        expect(rect.height, 720.0);

        // Fit view: the 1280x800 frame scales by 0.9 and centres, so the
        // click at (197, 138) is host pixel (100, 100) — deliberately off
        // centre, where the fit and actual-size mappings disagree.
        backend.spawned.clear();
        await mouseClick(tester, const Offset(197, 138));
        expect(backend.spawned, <List<String>>[
          ['pointer-move', '100', '100'],
          ['button', 'left', 'true'],
          ['button', 'left', 'false'],
        ]);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'the actual-size view maps the click one host pixel per screen pixel',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );

        // Actual size: the frame is drawn 1:1 and centred, so the click at
        // (197, 138) is host pixel (154, 130) — a different point than the
        // fit view maps the same click to.
        await tester.tap(find.byIcon(Icons.aspect_ratio));
        await tester.pump();

        backend.spawned.clear();
        await mouseClick(tester, const Offset(197, 138));
        expect(backend.spawned, <List<String>>[
          ['pointer-move', '154', '130'],
          ['button', 'left', 'true'],
          ['button', 'left', 'false'],
        ]);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'actual size on a 2x screen maps a click to one host pixel per '
      'physical pixel (issue #38)',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );

        // A 2x screen: the same 1366x768 logical window at devicePixelRatio 2,
        // so the frame area is still 1366x720 logical. Actual size paints the
        // 1280x800 frame at 640x400 logical (1280x800 physical) pixels,
        // centred: its top-left corner is at (363, 160) logical.
        tester.view.physicalSize = const Size(2732, 1536);
        tester.view.devicePixelRatio = 2.0;
        await tester.pump();

        await tester.tap(find.byIcon(Icons.aspect_ratio));
        await tester.pump();

        // The click at logical (463, 258) is (463, 210) in the frame area, so
        // it is host pixel ((463-363)*2, (210-160)*2) = (200, 100) — one host
        // pixel per physical pixel, not upscaled by the ratio.
        backend.spawned.clear();
        await mouseClick(tester, const Offset(463, 258));
        expect(backend.spawned, <List<String>>[
          ['pointer-move', '200', '100'],
          ['button', 'left', 'true'],
          ['button', 'left', 'false'],
        ]);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'a click after a resize maps to the resized view',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );

        // Resize the window: the frame area shrinks to 1024x720 and the fit
        // scale drops to 0.8, so the click at (200, 200) is host pixel
        // (250, 140) — a stale pointer position would miss it.
        tester.view.physicalSize = const Size(1024, 768);
        await tester.pump();
        final rect = tester.getRect(frameArea());
        expect(rect.left, 0.0);
        expect(rect.top, 48.0);
        expect(rect.width, 1024.0);
        expect(rect.height, 720.0);

        backend.spawned.clear();
        await mouseClick(tester, const Offset(200, 200));
        expect(backend.spawned, <List<String>>[
          ['pointer-move', '250', '140'],
          ['button', 'left', 'true'],
          ['button', 'left', 'false'],
        ]);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'the wheel targets the pointer position before it scrolls',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );

        // One wheel notch up at the fit-view point (197, 138): the mapped
        // position is sent first, then the scroll — the wire carries no
        // coordinates, so the host scrolls where its pointer already is.
        backend.spawned.clear();
        await wheelAt(tester, const Offset(197, 138), -100);
        expect(backend.spawned, <List<String>>[
          ['pointer-move', '100', '100'],
          ['scroll', '-1'],
        ]);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'a view-only session drops clicks and scrolls',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
          control: false,
        );

        backend.spawned.clear();
        await mouseClick(tester, const Offset(197, 138));
        await wheelAt(tester, const Offset(197, 138), -100);
        expect(backend.spawned, isEmpty,
            reason: 'the host granted no control, so nothing is forwarded');
        expect(find.text('View only'), findsOneWidget);
        await endSession(tester, controller);
      },
    );
  });

  group('the mode chip shows Controlling after real input (issue #21, finding 3)', () {
    testWidgets(
      'a mouse click turns the wide chip to Controlling',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );
        expect(find.text('Viewing'), findsOneWidget);

        await mouseClick(tester, const Offset(683, 400));
        expect(find.text('Controlling'), findsOneWidget);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'a touch long-press turns the wide chip to Controlling',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );
        expect(find.text('Viewing'), findsOneWidget);

        // The held press right-clicks once the delay passes; it is real
        // control input, so the chip turns with it.
        final hold = await tester.startGesture(const Offset(683, 400));
        await tester.pump(const Duration(milliseconds: 600));
        expect(find.text('Controlling'), findsOneWidget);
        await hold.up();
        await tester.pump();
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'a scroll turns the wide chip to Controlling',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );
        expect(find.text('Viewing'), findsOneWidget);

        await wheelAt(tester, const Offset(683, 400), -100);
        expect(find.text('Controlling'), findsOneWidget);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'the compact chip turns from View to Ctrl',
      (tester) async {
        final backend = seededBackend();
        // Below 480 px the chip shortens: View, then Ctrl.
        final controller = await mountSession(
          tester,
          backend,
          const Size(400, 800),
        );
        expect(find.text('View'), findsOneWidget);
        expect(find.text('Ctrl'), findsNothing);

        await mouseClick(tester, const Offset(200, 400));
        expect(find.text('Ctrl'), findsOneWidget);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'a hover alone leaves the chip on Viewing',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );

        // A stationary mouse after connecting: the hover moves the host
        // pointer (rd28's behaviour) but is not control input, so the chip
        // stays on Viewing — the decision the task asks for, pinned here.
        final gesture = await tester.createGesture(
          kind: PointerDeviceKind.mouse,
        );
        await gesture.addPointer();
        addTearDown(gesture.removePointer);
        backend.spawned.clear();
        await gesture.moveTo(const Offset(197, 138));
        await tester.pump();
        expect(
          backend.spawned,
          containsAllInOrder(<List<String>>[
            ['pointer-move', '100', '100'],
          ]),
        );
        expect(find.text('Viewing'), findsOneWidget);
        expect(find.text('Controlling'), findsNothing);
        await endSession(tester, controller);
      },
    );

    testWidgets(
      'the chip resets between sessions',
      (tester) async {
        final backend = seededBackend();
        final controller = await mountSession(
          tester,
          backend,
          const Size(1366, 768),
        );

        await mouseClick(tester, const Offset(683, 400));
        expect(find.text('Controlling'), findsOneWidget);

        // End this session and start a new one on the same computer: the
        // chip is back on Viewing, never carried over.
        controller.disconnectSession();
        await tester.pump();
        await tester.pumpAndSettle();
        controller.connectComputer('Studio PC');
        backend.session = viewing();
        backend.frames.add(solidFrame(1280, 800, 30, 60, 90));
        controller.refresh();
        await tester.pump();
        expect(find.text('Viewing'), findsOneWidget);
        expect(find.text('Controlling'), findsNothing);

        await endSession(tester, controller);
      },
    );
  });
}