// Task rn1: the normal screens speak plain words. The banned set is
// address, port, mesh, grant, daemon, identity, owner (plural allowed); the
// Expert pages keep them, so this test renders only the normal screens — the
// collapsed Expert tiles are not expanded here, and their content is not on
// screen to be scanned.
import 'package:material_ui/material_ui.dart' show Text;
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/native/wallet.dart';

const int nowSecs = 1700000000;
final DateTime now =
    DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

final RegExp banned = RegExp(
  r'\b(address|port|mesh|grant|daemon|identity|owner)s?\b',
  caseSensitive: false,
);

MachineInfo machine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: 'light',
      notifyConnected: true,
    );

/// The plain words on every Text of the rendered screen, with the screen's
/// name in the failure message.
void expectPlainWords(String screen, WidgetTester tester) {
  final texts = tester
      .widgetList<Text>(find.byType(Text))
      .map((text) => text.data ?? '')
      .toList();
  final offenders = texts
      .where((text) => banned.hasMatch(text))
      .toList();
  expect(offenders, isEmpty, reason: '$screen shows banned words: $offenders');
}

void main() {
  testWidgets('the desktop first run speaks plain words', (tester) async {
    final controller = Controller(backend: FakeBackend(), clock: () => now);
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    expectPlainWords('desktop first run', tester);
  });

  testWidgets('the desktop tabs speak plain words', (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      computers: [
        testRow(
          deviceId: 'studio',
          alias: 'Studio PC',
          advertisedName: 'studio.local',
          status: 'Online',
          routes: ['192.168.1.20:21001'],
          lastAuthenticatedSecs: nowSecs - 10,
        ),
      ],
      wallet: [
        testWalletRow(
          deviceId: 'desktop-a',
          displayName: 'Studio PC',
          paired: true,
          claim: WalletClaim(
              state: WalletClaimState.ready, deadlineSecs: BigInt.zero),
        ),
      ],
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();

    expectPlainWords('desktop computers', tester);
    await tester.tap(find.text('Access'));
    await tester.pumpAndSettle();
    expectPlainWords('desktop access', tester);
    await tester.tap(find.text('Wallet'));
    await tester.pumpAndSettle();
    expectPlainWords('desktop wallet', tester);
  });

  testWidgets('the share dialog speaks plain words', (tester) async {
    final backend = FakeBackend(machine: machine())
      ..share = ShareState(
        phase: 'waiting',
        qrText: 'rhYdesk:test-payload-for-qr',
        hostDeviceId: 'host-device-id',
        hostName: 'Road laptop',
        timeoutSecs: BigInt.from(300),
        incomingOff: false,
      );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Show QR code'));
    await tester.pumpAndSettle();
    expectPlainWords('share dialog', tester);
  });

  testWidgets('the host warning and consent prompt speak plain words',
      (tester) async {
    final backend = FakeBackend(machine: machine(), daemonUi: UiState(
      connected: true,
      consent: ConsentPrompt(
        id: BigInt.from(7),
        name: 'Studio PC',
        fingerprint: 'ABCD1234',
        requested: ['View', 'Control'],
        timeoutSecs: BigInt.from(30),
      ),
      warning: WarningInfo(
        time: BigInt.from(nowSecs),
        who: 'Unknown device',
        address: '203.0.113.9:51234',
        place: '',
        reason: 'somebody is already connected',
        known: false,
        mesh: false,
        more: 0,
      ),
    ));
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    expectPlainWords('host warning and consent', tester);
  });

  testWidgets('the phone home speaks plain words', (tester) async {
    final controller = Controller(backend: FakeBackend(machine: machine()),
        clock: () => now)..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    expectPlainWords('phone home', tester);

    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    expectPlainWords('phone computers', tester);
  });

  testWidgets('the phone link flow speaks plain words', (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      link: const LinkState(
        phase: 'linked',
        hostName: 'Road',
        hostDeviceId: 'road-id',
        triedAddresses: [],
      ),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    expectPlainWords('phone linked home', tester);

    backend.link = const LinkState(
      phase: 'failed',
      error: 'cannot reach 10.7.44.13:21000',
      hostName: 'Road',
      triedAddresses: ['10.7.44.13:21000'],
    );
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expectPlainWords('phone link failure', tester);
  });
}