import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';

/// Task rd58c (issue #26): the owner's "Let a phone join my mesh" consent —
/// only with it does the share QR carry the owner's login server and a
/// single-use preauth key, and the share window cancels the pending invite
/// and revokes the phones that already joined the owner's mesh.
MachineInfo meshMachine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: 'light',
      notifyConnected: true,
    );

ShareState waiting() => ShareState(
      phase: 'waiting',
      qrText: 'rhYdesk:test-payload-for-qr',
      hostDeviceId: 'host-device-id',
      hostName: 'Road laptop',
      timeoutSecs: BigInt.from(300),
      incomingOff: false,
    );

ShareState waitingWithInvite() => ShareState(
      phase: 'waiting',
      qrText: 'rhYdesk:test-payload-for-qr',
      hostDeviceId: 'host-device-id',
      hostName: 'Road laptop',
      timeoutSecs: BigInt.from(300),
      incomingOff: false,
      meshUsername: 'phone-abc123',
      meshKeyId: BigInt.from(7),
    );

/// Open the share dialog from the bottom strip and settle.
Future<Controller> openShare(
  WidgetTester tester,
  FakeBackend backend,
) async {
  final controller = Controller(backend: backend)..refresh();
  addTearDown(controller.dispose);
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Show QR code'));
  await tester.pumpAndSettle();
  return controller;
}

/// The mesh consent switch: the one beside its label, not the protection's.
Finder meshConsentSwitch() => find.descendant(
      of: find.ancestor(
        of: find.text('Let a phone join my mesh'),
        matching: find.byType(Row),
      ),
      matching: find.byType(Switch),
    );

void main() {
  testWidgets('the mesh consent is offered as an explicit switch',
      (tester) async {
    final backend = FakeBackend(machine: meshMachine(), share: waiting());
    await openShare(tester, backend);

    expect(find.text('Let a phone join my mesh'), findsOneWidget);
    expect(meshConsentSwitch(), findsOneWidget);
    // The QR alone never carries the invite: the consent starts it off.
    expect(tester.widget<Switch>(meshConsentSwitch()).value, isFalse);
  });

  testWidgets('turning on the mesh consent re-issues the window with --mesh-invite',
      (tester) async {
    final backend = FakeBackend(machine: meshMachine(), share: waiting());
    await openShare(tester, backend);

    // The 420 px QR (task rq1) makes the window taller still, so the consent
    // row sits below the scroll viewport until it is scrolled into view.
    await tester.ensureVisible(meshConsentSwitch());
    await tester.pumpAndSettle();
    await tester.tap(meshConsentSwitch());
    // Re-issuing lands on the "starting" phase, whose spinner animates
    // forever, so pump one frame; the state is set by the tap.
    await tester.pump();

    expect(backend.spawned, [
      ['share', 'quick', '--mesh-invite'],
    ]);
  });

  testWidgets('the pending phone invite shows with a Cancel that spends its key',
      (tester) async {
    final backend =
        FakeBackend(machine: meshMachine(), share: waitingWithInvite());
    final controller = await openShare(tester, backend);

    expect(
      find.textContaining('Phone invite pending: phone-abc123'),
      findsOneWidget,
    );
    // The clipboard switch (issue #39) made the window taller, so the mesh row
    // sits below the scroll viewport until it is scrolled into view.
    await tester.ensureVisible(find.text('Cancel'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['cancel-mesh-invite', '7'],
    ]);
    // The spent invite leaves the share state, so the row does not come back.
    expect(controller.share?.meshUsername, isNull);
    expect(controller.share?.meshKeyId, isNull);
    expect(find.textContaining('Phone invite pending'), findsNothing);
  });

  testWidgets('a joined phone is listed with a Revoke that expires its node',
      (tester) async {
    final backend = FakeBackend(machine: meshMachine(), share: waiting())
      ..meshPhones = [
        MeshPhoneRow(
            username: 'phone-abc123',
            nodeId: BigInt.from(3),
            hostname: 'pixel'),
      ];
    await openShare(tester, backend);

    expect(find.text('phone-abc123 (pixel)'), findsOneWidget);
    // As above: the clipboard switch pushed the phone row below the viewport.
    await tester.ensureVisible(find.text('Revoke'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Revoke'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['revoke-mesh-phone', '3'],
    ]);
    expect(find.text('phone-abc123 (pixel)'), findsNothing);
  });
}