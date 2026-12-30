import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart' show RenderRepaintBoundary;
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';

/// Design 03: the share window — QR (white card in light, inverted in dark,
/// issue #1),
/// the twelve words of a protected invitation, the expiry countdown, the host's
/// pairing prompt and "Revoke and new QR" behind an "Are you sure?".
const int nowSecs = 1700000000;

MachineInfo machine(String theme) => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: theme,
      notifyConnected: true,
    );

ShareState waiting({
  String qrText = 'rhYdesk:test-payload-for-qr',
  String? words,
  int timeoutSecs = 300,
}) =>
    ShareState(
      phase: 'waiting',
      qrText: qrText,
      words: words,
      hostDeviceId: 'host-device-id',
      hostName: 'Road laptop',
      timeoutSecs: BigInt.from(timeoutSecs),
      incomingOff: false,
    );

/// Open the share dialog from the bottom strip and settle.
Future<Controller> openShare(
  WidgetTester tester,
  FakeBackend backend, {
  DateTime Function()? clock,
}) async {
  final controller = Controller(backend: backend, clock: clock)..refresh();
  addTearDown(controller.dispose);
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Show QR code'));
  await tester.pumpAndSettle();
  return controller;
}

/// The luminance of one pixel of a rendered image, 0 (black) to 255 (white).
int luminanceAt(ui.Image image, ByteData data, int x, int y) {
  final offset = (y * image.width + x) * 4;
  final r = data.getUint8(offset);
  final g = data.getUint8(offset + 1);
  final b = data.getUint8(offset + 2);
  return (r * 299 + g * 587 + b * 114) ~/ 1000;
}

int countPixels(ui.Image image, ByteData data, bool Function(int) predicate) {
  var count = 0;
  for (var y = 0; y < image.height; y++) {
    for (var x = 0; x < image.width; x++) {
      if (predicate(luminanceAt(image, data, x, y))) count++;
    }
  }
  return count;
}

/// Render the share QR and return its corner luminance, dark-pixel count and
/// light-pixel count.
Future<(int corner, int dark, int light)> renderQr(WidgetTester tester) async {
  final boundary = tester.renderObject<RenderRepaintBoundary>(
    find.byKey(const ValueKey<String>('shareQrBoundary')),
  );
  final image = await tester.runAsync(() => boundary.toImage());
  if (image == null) fail('the QR boundary did not render');
  final data = await tester.runAsync(
    () => image.toByteData(format: ui.ImageByteFormat.rawRgba),
  );
  if (data == null) fail('the QR pixel data is missing');
  final corner = luminanceAt(image, data, 0, 0);
  return (
    corner,
    countPixels(image, data, (l) => l < 100),
    countPixels(image, data, (l) => l > 200),
  );
}

void main() {
  testWidgets('the share window shows the QR, host and countdown',
      (tester) async {
    // A fixed clock: the deadline is tracked at refresh time, so a real clock
    // would have drifted by render time and shown "4 m 59 s".
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(machine: machine('light'), share: waiting());
    await openShare(tester, backend, clock: () => now);

    expect(find.text('Host: Road laptop'), findsOneWidget);
    expect(find.text('Expires in 5 m 0 s'), findsOneWidget);
    // The device id sits under the collapsed Expert tile (task rn1): the plain
    // screen is the QR, the host and the countdown.
    expect(find.text('Device ID: host-device-id'), findsNothing);
    await tester.ensureVisible(find.text('Expert'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.text('Device ID: host-device-id'), findsOneWidget);
    // Opening an already-open window does not spawn a second program.
    expect(backend.spawned, isEmpty);
  });

  testWidgets('a host with no mesh address is warned while the QR is up',
      (tester) async {
    // rd57 (issue #26): a host off the tailnet only advertises LAN routes,
    // so a phone away from home can never dial it. The window says so while
    // the QR is on screen, not after a failed join.
    final backend = FakeBackend(machine: machine('light'), share: waiting())
      ..onMesh = false;
    await openShare(tester, backend);

    // The warning sits under the Expert tile (task rn1), in plain words.
    await tester.ensureVisible(find.text('Expert'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(
      find.textContaining('This computer works from its own network only'),
      findsOneWidget,
    );
  });

  testWidgets('the QR is dark modules on white in the light theme',
      (tester) async {
    final backend = FakeBackend(machine: machine('light'), share: waiting());
    await openShare(tester, backend);

    final (corner, dark, light) = await renderQr(tester);
    // The padded corner is the white background; the modules are dark.
    expect(corner, greaterThan(200));
    expect(dark, greaterThan(100));
  });

  testWidgets('the QR is inverted in the dark theme', (tester) async {
    // Issue #1 (rhY): "the QR code should be inverted in dark mode obviously" -
    // light modules (#eef5ff) on the dark surface (#060c18), the pair theme.dart
    // already names for the inverted share QR. Task rq1's read table measured
    // light-on-dark reading worse; rhY's spec wins over that measurement.
    final backend = FakeBackend(machine: machine('dark'), share: waiting());
    await openShare(tester, backend);

    final (corner, dark, light) = await renderQr(tester);
    // The corner is the dark surface (#060c18); the modules are light (#eef5ff).
    expect(corner, lessThan(100));
    expect(light, greaterThan(200));
  });

  testWidgets('a protected invitation shows the twelve words',
      (tester) async {
    const words = 'alpha bravo charlie delta echo foxtrot golf hotel india '
        'juliet kilo';
    final backend = FakeBackend(
      machine: machine('light'),
      share: waiting(words: words),
    );
    await openShare(tester, backend);

    // The words sit under the Expert tile (task rn1).
    await tester.ensureVisible(find.text('Expert'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.text('Twelve words (protected):'), findsOneWidget);
    expect(find.textContaining('alpha bravo charlie'), findsOneWidget);
  });

  testWidgets('the countdown expires', (tester) async {
    var now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(machine: machine('light'), share: waiting());
    final controller = await openShare(tester, backend, clock: () => now);

    expect(find.text('Expires in 5 m 0 s'), findsOneWidget);
    now = now.add(const Duration(seconds: 301));
    // The injected clock moved past the deadline; the window is expired.
    controller.refresh();
    await tester.pumpAndSettle();
    expect(find.text('Expired'), findsOneWidget);
  });

  testWidgets('Allow control approves and spends the invitation',
      (tester) async {
    final backend = FakeBackend(
      machine: machine('light'),
      share: ShareState(
        phase: 'consent',
        qrText: 'rhYdesk:test-payload-for-qr',
        hostDeviceId: 'host-device-id',
        hostName: 'Road laptop',
        timeoutSecs: BigInt.from(300),
        incomingOff: false,
        claim: const ClaimInfo(name: 'Studio PC', phrase: '1234-5678'),
      ),
    );
    final controller = await openShare(tester, backend);

    expect(find.text('Allow Studio PC to connect?'), findsOneWidget);
    expect(find.text('1234-5678'), findsOneWidget);
    await tester.tap(find.text('Allow control'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['answer', 'y'],
    ]);
    expect(controller.share?.phase, 'approved');
    expect(find.text('Approved Studio PC.'), findsOneWidget);
  });

  testWidgets('Deny returns the window to waiting', (tester) async {
    final backend = FakeBackend(
      machine: machine('light'),
      share: ShareState(
        phase: 'consent',
        qrText: 'rhYdesk:test-payload-for-qr',
        hostDeviceId: 'host-device-id',
        hostName: 'Road laptop',
        timeoutSecs: BigInt.from(300),
        incomingOff: false,
        claim: const ClaimInfo(name: 'Studio PC', phrase: '1234-5678'),
      ),
    );
    final controller = await openShare(tester, backend);

    await tester.tap(find.text('Deny'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['answer', 'n'],
    ]);
    expect(controller.share?.phase, 'waiting');
    expect(find.text('the request was denied'), findsOneWidget);
  });

  testWidgets('"Revoke and new QR" asks first; Cancel changes nothing',
      (tester) async {
    final backend = FakeBackend(machine: machine('light'), share: waiting());
    await openShare(tester, backend);

    await tester.tap(find.text('Revoke and new QR'));
    await tester.pumpAndSettle();
    expect(find.text('Are you sure?'), findsOneWidget);
    expect(
      find.text('Every outstanding QR code and 12-word invitation stops working.'),
      findsOneWidget,
    );

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(backend.spawned, isEmpty);
    expect(find.text('Are you sure?'), findsNothing);
  });

  testWidgets('"Revoke and new QR" re-issues a fresh window on Yes',
      (tester) async {
    final backend = FakeBackend(machine: machine('light'), share: waiting());
    final controller = await openShare(tester, backend);

    await tester.tap(find.text('Revoke and new QR'));
    await tester.pumpAndSettle();
    await tester.tap(
      find.widgetWithText(FilledButton, 'Revoke and new QR'),
    );
    // Re-issuing lands on the "starting" phase, whose spinner animates forever,
    // so pump one frame instead of settling; the state is set by the tap.
    await tester.pump();

    expect(backend.spawned, [
      ['share', 'quick'],
    ]);
    expect(controller.share?.phase, 'starting');
  });

  testWidgets('Done closes the dialog but the window keeps running',
      (tester) async {
    final backend = FakeBackend(machine: machine('light'), share: waiting());
    final controller = await openShare(tester, backend);

    await tester.tap(find.text('Done'));
    await tester.pumpAndSettle();

    // Closing does not stop the window: nothing was killed, it expires itself.
    expect(backend.spawned, isEmpty);
    expect(controller.share?.phase, 'waiting');
    expect(find.text('Done'), findsNothing);
  });

  testWidgets('a_share_start_failure_shows_the_error_not_a_spinner',
      (tester) async {
    // Issue #4: on the installed Windows app the CLI was not found, and the
    // failure flashed by while the dialog spun forever. The failed start
    // must stay on screen as the error, with a way to try again.
    const failure =
        'rhydesk not found: set RHYDESK_BIN_DIR to the directory with '
        'the rhYdesk binaries';
    final backend = FakeBackend(
      machine: machine('light'),
      shareStartFailure: FfiError(message: failure),
    );
    final controller = Controller(backend: backend)..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    // One pump: with the fix the dialog shows the failed state at once,
    // with no spinner left to animate forever.
    await tester.pump();

    expect(find.text('The share window failed.'), findsOneWidget);
    expect(find.text(failure), findsOneWidget);
    expect(find.text('Try again'), findsOneWidget);
    expect(find.byType(CircularProgressIndicator), findsNothing);
  });

  testWidgets('opening the window from scratch spawns rhydesk share',
      (tester) async {
    final backend = FakeBackend(machine: machine('light'));
    final controller = Controller(backend: backend)..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    // openShareWindow ran in the tap handler; the dialog now shows the
    // "starting" spinner, so pump one frame instead of settling.
    await tester.pump();

    expect(backend.spawned, [
      ['share', 'quick'],
    ]);
    expect(controller.share?.phase, 'starting');
  });

  // Issue #39 / qr2 step 0a: the switch decides before the code is read, so
  // the window says so above the QR and offers the way to turn it on.
  ShareState waitingIncomingOff() => ShareState(
        phase: 'waiting',
        qrText: 'rhYdesk:test-payload-for-qr',
        hostDeviceId: 'host-device-id',
        hostName: 'Road laptop',
        timeoutSecs: BigInt.from(300),
        incomingOff: true,
      );

  testWidgets('the share window asks whether the other computer can connect',
      (tester) async {
    final backend =
        FakeBackend(machine: machine('light'), share: waitingIncomingOff());
    await openShare(tester, backend);

    // Item 2: a friendly question, not a red warning, above the code.
    expect(
      find.text('Can the other computer connect with this code?'),
      findsOneWidget,
    );
    // "Yes" turns the incoming switch on through the controller.
    await tester.tap(find.text('Yes'));
    await tester.pumpAndSettle();
    expect(backend.machine?.incomingEnabled, isTrue);
  });

  testWidgets('the connect question is absent when incoming is on',
      (tester) async {
    // The window follows the incoming switch (item 3): with it on, the
    // question is not asked.
    final backend = FakeBackend(
      machine: MachineInfo(
        deviceId: 'fake-machine-device-id',
        fingerprint: 'FAKE01',
        displayName: 'Road laptop',
        incomingEnabled: true,
        theme: 'light',
        notifyConnected: true,
      ),
      share: waiting(),
    );
    await openShare(tester, backend);

    expect(find.textContaining('Can the other computer connect'), findsNothing);
    expect(find.text('Yes'), findsNothing);
  });

  // Issue #39 step 4: copy and paste is in the new QR by default, and the
  // switch in the share window decides whether it is, like the mesh consent.
  testWidgets('the clipboard switch re-issues the window with --no-clipboard',
      (tester) async {
    final backend = FakeBackend(machine: machine('system'), share: waiting());
    await openShare(tester, backend);

    // The switches sit under the Expert tile (task rn1).
    await tester.ensureVisible(find.text('Expert'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.text('Copy and paste (clipboard)'), findsOneWidget);
    final row = find.ancestor(
      of: find.text('Copy and paste (clipboard)'),
      matching: find.byType(Row),
    );
    // On by default: the first QR carries clipboard.
    expect(tester.widget<Switch>(find.descendant(of: row, matching: find.byType(Switch))).value,
        isTrue);

    // The 420 px QR pushes the switch rows below the fold of the 600 px test
    // surface; scroll them into view before tapping (task rq1 step 3).
    final switchFinder = find.descendant(of: row, matching: find.byType(Switch));
    await tester.ensureVisible(switchFinder);
    await tester.pumpAndSettle();
    await tester.tap(switchFinder);
    await tester.pump();

    expect(backend.spawned.last, ['share', 'quick', '--no-clipboard']);
  });
}