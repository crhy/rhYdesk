// Golden screenshots of the screens task rq1 changed (step 6 and 7): the first
// run with the name filled in and the "Start" button, the share dialog's Expert
// mesh switch on the owner only, and the phone's one-sentence link failure with
// its details behind "More". Rendered on Linux; other platforms draw text a few
// pixels differently, so the Windows workflow excludes this tag.
@Tags(['golden'])
library;

import 'dart:io';

import 'package:material_ui/material_ui.dart' show Size, TextField;
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/first_run_page.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/native/wallet.dart';

import 'golden_fonts.dart';

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo machine(String theme) => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: theme,
      notifyConnected: true,
    );

MachineInfo phoneMachine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Pixel',
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

Controller desktop(FakeBackend backend) =>
    Controller(backend: backend, clock: () => now)..refresh();

void main() {
  setUpAll(loadGoldenFonts);

  testWidgets('rq1 first run: the name is filled in and the button is Start',
      (tester) async {
    tester.view.physicalSize = const Size(1080, 720);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    // A fixed name, so the picture does not depend on the host's hostname.
    FirstRunPage.computerName = 'Road laptop';
    addTearDown(() => FirstRunPage.computerName = null);

    final controller = Controller(backend: FakeBackend(), clock: () => now);
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rq1/rq1-first-run-light.png'),
    );
  });

  testWidgets('rq1 first run: the real host name is offered when no test name is set',
      (tester) async {
    FirstRunPage.computerName = null;
    final controller = Controller(backend: FakeBackend(), clock: () => now);
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller!.text,
      Platform.localHostname,
      reason: 'the first run offers the computer\'s own name',
    );
  });

  testWidgets('rq1 share dialog: the Expert mesh switch on the owner',
      (tester) async {
    tester.view.physicalSize = const Size(1080, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = FakeBackend(machine: machine('light'))
      ..share = waiting();
    final controller = desktop(backend);
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Expert'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.text('Phones can reach this computer from anywhere'), findsOneWidget);
    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rq1/rq1-share-owner-light.png'),
    );
  });

  testWidgets('rq1 share dialog: a non-owner has no mesh switch',
      (tester) async {
    tester.view.physicalSize = const Size(1080, 900);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = FakeBackend(machine: machine('light'))
      ..share = waiting()
      ..meshOwner = false;
    final controller = desktop(backend);
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();
    expect(find.text('Phones can reach this computer from anywhere'), findsNothing);
    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rq1/rq1-share-nonowner-light.png'),
    );
  });

  testWidgets('rq1 phone link failure: one sentence, details behind Expert',
      (tester) async {
    tester.view.physicalSize = const Size(420, 820);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = FakeBackend(machine: phoneMachine())
      ..link = const LinkState(
          phase: 'failed',
          error: 'cannot reach 10.7.44.13:21000',
          triedAddresses: ['10.7.44.13:21000']);
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rq1/rq1-link-failed-light.png'),
    );
  });
}

ShareState waiting() => ShareState(
      phase: 'waiting',
      qrText: 'rhYdesk:test-payload-for-qr',
      hostDeviceId: 'host-device-id',
      hostName: 'Road laptop',
      timeoutSecs: BigInt.from(300),
      incomingOff: false,
    );