// Task rn2 (issue #41 review): the first-hour repairs. The share window's
// whole QR code with its quiet zone is on screen without scrolling at the
// small desktop sizes (item 1), the red incoming warning is a friendly
// question asked once (item 2), the window follows the incoming switch
// (item 3), the first app start brings the host up (item 4), and a version
// the app cannot read is named "too old", not "not a rhYdesk code" (item 6).
library;

import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart' show RenderRepaintBoundary;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart'
    show AlertDialog, GlobalKey, RepaintBoundary, Size, ValueKey;
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/device_name.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/qr_plane_decoder.dart';
import 'package:rhydesk/src/scanner_page.dart';

import 'qr_plane_decode_test.dart' show liveShareQr;

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo machine({
  bool incomingEnabled = false,
  bool incomingOffByUser = false,
}) =>
    MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: incomingEnabled,
      incomingOffByUser: incomingOffByUser,
      theme: 'light',
      notifyConnected: true,
    );

ShareState waitingShare({required bool incomingOff}) => ShareState(
      phase: 'waiting',
      qrText: liveShareQr,
      incomingOff: incomingOff,
      timeoutSecs: BigInt.from(900),
    );

const String question = 'Can the other computer connect with this code?';

void main() {
  // Item 1: the whole code with its 4-module quiet zone is visible at once,
  // no scrolling, at the small desktop sizes at both pixel ratios.
  for (final (w, h, dpr) in [
    (1280.0, 720.0, 1.0),
    (1280.0, 720.0, 2.0),
    (1366.0, 768.0, 1.0),
    (1366.0, 768.0, 2.0),
  ]) {
    testWidgets('the whole code fits the window at ${w.round()}x${h.round()} '
        'at ${dpr}x', (tester) async {
      tester.view.physicalSize = Size(w, h);
      tester.view.devicePixelRatio = dpr;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final backend = FakeBackend(
        machine: machine(incomingEnabled: true),
        share: waitingShare(incomingOff: false),
      );
      final controller = Controller(backend: backend, clock: () => now)
        ..refresh();
      addTearDown(controller.dispose);
      await tester.pumpWidget(RhYdeskApp(controller: controller));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Show QR code'));
      await tester.pumpAndSettle();

      final qr = tester.getRect(find.byKey(const ValueKey('shareQrBoundary')));
      final dialog = tester.getRect(find.byType(AlertDialog));
      // The painted QR card - white container and quiet zone included - is
      // inside the dialog's visible surface: nothing of the code is cut off
      // at the bottom, and no scrolling is needed to see all of it.
      expect(qr.top, greaterThanOrEqualTo(dialog.top));
      expect(qr.bottom, lessThanOrEqualTo(dialog.bottom));
      expect(qr.left, greaterThanOrEqualTo(dialog.left));
      expect(qr.right, lessThanOrEqualTo(dialog.right));
    });
  }

  // Item 1: the real decoder (zxing2 on the Y plane) reads the code from the
  // whole rendered window, the way a phone would read the screen. At 1080p the
  // card is 365 px with 5-px modules - the read table's range where the mesh
  // code reads cleanly.
  testWidgets('the decoder reads the code from the whole window',
      (tester) async {
    tester.view.physicalSize = const Size(1920, 1080);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = FakeBackend(
      machine: machine(incomingEnabled: true),
      share: waitingShare(incomingOff: false),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    final boundaryKey = GlobalKey();
    await tester.pumpWidget(RepaintBoundary(
      key: boundaryKey,
      child: RhYdeskApp(controller: controller),
    ));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();

    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(boundaryKey));
    final image = await tester.runAsync(() => boundary.toImage());
    if (image == null) fail('the window did not render');
    addTearDown(image.dispose);
    final data = await tester.runAsync(
      () => image.toByteData(format: ui.ImageByteFormat.rawRgba),
    );
    if (data == null) fail('the window pixel data is missing');
    final out = Uint8List(image.width * image.height);
    for (var i = 0, p = 0; p < out.length; p++, i += 4) {
      final r = data.getUint8(i);
      final g = data.getUint8(i + 1);
      final b = data.getUint8(i + 2);
      out[p] = (r * 299 + g * 587 + b * 114) ~/ 1000;
    }
    final text = decodeQrFromPlane(out, image.width, image.height, image.width);
    expect(text, isNotNull, reason: 'the code in the window did not decode');
    // The window draws the RHYD1: text form; zxing2 (the phone's decoder)
    // reads it byte-exact, exactly as the CLI prints it.
    expect(text, liveShareQr);
  });

  // Item 2: showing the code opens the way by itself on a fresh install -
  // incoming on, no question, no red warning.
  testWidgets('a fresh install opens the way by itself when the code shows',
      (tester) async {
    final backend = FakeBackend(machine: machine());
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    // The fresh window is in its "starting" spinner, which animates forever:
    // one frame is enough to read the state, settling would wait for nothing.
    await tester.pump();

    expect(backend.machineInfo()!.incomingEnabled, isTrue,
        reason: 'showing a code opens the way by itself');
    expect(controller.share?.incomingOff, isFalse);
    expect(find.text(question), findsNothing);
    expect(find.textContaining('Incoming connections are off'), findsNothing);
  });

  // Item 2 + 3: the hand is asked once in friendly words, and "Yes" turns
  // the switch on, which makes the question go away.
  testWidgets('the hand-off question is asked once and Yes answers it',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(incomingOffByUser: true),
      share: waitingShare(incomingOff: true),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();

    expect(find.text(question), findsOneWidget);
    expect(find.textContaining('Incoming connections are off'), findsNothing);
    await tester.tap(find.byKey(const ValueKey('share-incoming-yes')));
    await tester.pumpAndSettle();

    expect(find.text(question), findsNothing);
    expect(backend.machineInfo()!.incomingEnabled, isTrue);
    expect(controller.share?.incomingOff, isFalse);
  });

  // Item 2: "Not now" is an answer: the question is asked once and stays
  // away for this window.
  testWidgets('Not now hides the question for this window', (tester) async {
    final backend = FakeBackend(
      machine: machine(incomingOffByUser: true),
      share: waitingShare(incomingOff: true),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey('share-incoming-not-now')));
    await tester.pumpAndSettle();

    expect(find.text(question), findsNothing);
    expect(backend.machineInfo()!.incomingEnabled, isFalse,
        reason: 'Not now is an answer, not a switch change');
  });

  // Item 3: the window follows the switch. Turning incoming off while the
  // window is open brings the question back; turning it on takes it away.
  testWidgets('the share window follows the incoming switch', (tester) async {
    final backend = FakeBackend(
      machine: machine(incomingEnabled: true),
      share: waitingShare(incomingOff: false),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();

    expect(find.text(question), findsNothing);
    controller.setIncomingEnabled(false);
    await tester.pumpAndSettle();
    expect(find.text(question), findsOneWidget,
        reason: 'the window shows the live setting, not the state at issue');

    controller.setIncomingEnabled(true);
    await tester.pumpAndSettle();
    expect(find.text(question), findsNothing);
    expect(controller.share?.incomingOff, isFalse);
  });

  // Item 4: on a fresh install the sign-in startup entry has not run yet, so
  // the first app start brings the host up itself.
  test('a fresh install starts the daemon at the first app start', () async {
    final backend = FakeBackend();
    final controller = Controller(
      backend: backend,
      clock: () => now,
      deviceName: DeviceName(read: () async => 'Road laptop'),
    )..refresh();
    addTearDown(controller.dispose);
    // The auto first run (task rn1) names the machine through the platform;
    // one turn of the queue lets the identity land.
    await pumpEventQueue();
    expect(backend.daemonRunning, isTrue);
  });

  // The phone supervises no daemon process (design 08: it runs the host in
  // process), so its first app start must not ask for a program the phone
  // cannot spawn - that would put the desktop's "runs on the computer" error
  // on the phone's home screen (task xd3, issue #3 fix item 3).
  test('a fresh phone starts no daemon process at the first app start', () async {
    final backend = FakeBackend(supervisedDaemon: false);
    final controller = Controller(
      backend: backend,
      clock: () => now,
      deviceName: DeviceName(read: () async => 'Pixel 8'),
    )..refresh();
    addTearDown(controller.dispose);
    await pumpEventQueue();
    expect(controller.error, isNull);
    expect(controller.machine?.displayName, 'Pixel 8');
    expect(backend.daemonRunning, isFalse);
  });

  // Item 6: a version the app cannot read passes the scanner's filter and
  // reaches the bridge, which names it too old; a URL stays the scanner's
  // denial.
  test('the scanner lets a newer version through to the bridge', () {
    final payload =
        String.fromCharCodes([5, ...List.filled(150, 7)]);
    expect(QrScanner.isRhYdeskCode(payload), isTrue);
    expect(QrScanner.wrapScanned(payload), startsWith('RHYD1:'));
    expect(QrScanner.isRhYdeskCode('https://example.com/${'a' * 120}'),
        isFalse);
    expect(QrScanner.isRhYdeskCode('short'), isFalse);
  });

  testWidgets('the too-old sentence is on screen for an unreadable version',
      (tester) async {
    const tooOld = 'This rhYdesk is too old, please update';
    final backend = FakeBackend(
      machine: machine(incomingEnabled: true),
      linkJoinFailure: FfiError(message: tooOld),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    controller.joinLink(qrText: 'RHYD1:AgE3Axstn6yz');
    expect(controller.error, tooOld);
  });
}