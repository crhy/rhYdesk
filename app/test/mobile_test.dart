import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/wallet.dart';
import 'package:rhydesk/src/scanner_page.dart';

/// The phone app (task rd27, issue #3, rd45's bottom nav): the Wallet and
/// Computers tabs, the link flow, the manual import, the camera denial
/// recovery and the in-app session. The live camera is not pumped here (no
/// device in a widget test); the scanner's recovery card and the flows
/// around it are.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo phoneMachine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Pixel',
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

Controller phone({FakeBackend? backend}) {
  final controller = Controller(
    backend: backend ?? FakeBackend(machine: phoneMachine()),
    clock: () => now,
  )..refresh();
  addTearDown(controller.dispose);
  return controller;
}

class _DelayedLink extends FakeBackend {
  _DelayedLink() : super(machine: phoneMachine());

  @override
  LinkState walletLinkJoin({required String qrText, String? words}) {
    return link = const LinkState(phase: LinkPhase.waiting, hostName: 'Office PC');
  }

  @override
  List<ComputerRow> listComputers() => link.phase == LinkPhase.linked
      ? [testRow(deviceId: 'office', alias: 'Office PC')]
      : [];
}

void main() {
  testWidgets('Computers shows pending approval and refreshes after linking',
      (tester) async {
    final backend = _DelayedLink();
    final controller = phone(backend: backend);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    await tester.tap(find.text("Scan a computer's QR code"));
    await tester.pumpAndSettle();
    tester.widget<QrScanner>(find.byType(QrScanner)).onScan('RHYD1:fake-link');
    await tester.pump();
    expect(find.text('Connecting to Office PC'), findsOneWidget);
    backend.link = const LinkState(
      phase: LinkPhase.phrase, hostName: 'Office PC', phrase: 'blue cloud',
    );
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('Compare the code with Office PC'), findsOneWidget);
    backend.link = const LinkState(phase: LinkPhase.linked, hostName: 'Office PC');
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('Office PC is connected'), findsOneWidget);
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    expect(find.text('Office PC'), findsOneWidget);
  });

  for (final manual in [false, true]) {
    testWidgets('Computers shows link confirmation after ${manual ? "manual entry" : "scan"}', (tester) async {
      final controller = phone();
      await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Computers'));
      await tester.pumpAndSettle();
      await tester.tap(find.text("Scan a computer's QR code"));
      await tester.pumpAndSettle();
      final scanner = tester.widget<QrScanner>(find.byType(QrScanner));
      if (manual) {
        scanner.onManual();
        await tester.pumpAndSettle();
        await tester.enterText(find.widgetWithText(TextField, 'Invitation'), 'RHYD1:fake-link');
        await tester.tap(find.text('Connect'));
      } else {
        scanner.onScan('RHYD1:fake-link');
      }
      await tester.pumpAndSettle();
      expect(find.text('Office PC is connected'), findsOneWidget);
      expect(find.byType(QrScanner), findsNothing);
    });
  }

  testWidgets('first run names the phone and creates the identity',
      (tester) async {
    final controller = phone(backend: FakeBackend());
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();

    // No protocol words, no device ids: just the name and the promise.
    expect(find.textContaining('identity is created here'), findsOneWidget);
    expect(find.textContaining('RHYD1'), findsNothing);
    expect(find.text('Continue'), findsOneWidget);

    await tester.enterText(find.byType(TextField), 'Pixel');
    await tester.tap(find.text('Continue'));
    await tester.pumpAndSettle();

    // The home replaces the first run: scan and words. The remembered
    // computers live on the bottom nav's Computers tab (rd45).
    expect(find.text("Scan a computer's QR code"), findsOneWidget);
    expect(find.text('Enter 12 words'), findsOneWidget);
    expect(find.text('Recent computers'), findsNothing);

    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    expect(find.text('Recent computers'), findsOneWidget);
  });

  testWidgets('the home lists recent computers by name and never a device id',
      (tester) async {
    final backend = FakeBackend(
      machine: phoneMachine(),
      computers: [
        ComputerRow(
          deviceId: 'SECRET-DEVICE-ID',
          fingerprint: 'SECRETFP',
          alias: 'Studio PC',
          advertisedName: 'studio.local',
          platform: 'Linux',
          pinned: false,
          routes: ['192.168.1.20:21001'],
          lastAuthenticatedSecs: nowSecs - 10,
          identityChanged: false,
          status: 'Online',
        ),
      ],
    );
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();

    expect(find.text('Studio PC'), findsOneWidget);
    expect(find.text('Connect'), findsOneWidget);
    // The raw device id, fingerprint and protocol words stay off the screen.
    expect(find.text('SECRET-DEVICE-ID'), findsNothing);
    expect(find.text('SECRETFP'), findsNothing);
    expect(find.textContaining('RHYD1'), findsNothing);
  });

  testWidgets('an identity-changed computer names the next action, not Connect',
      (tester) async {
    final backend = FakeBackend(
      machine: phoneMachine(),
      computers: [
        testRow(deviceId: 'annex', alias: 'Road annex', identityChanged: true),
      ],
    );
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();

    expect(find.text('Road annex'), findsOneWidget);
    expect(find.text('Connect'), findsNothing);
    expect(
      find.textContaining('Remove it here and scan its QR code again'),
      findsOneWidget,
    );
  });

  testWidgets('Connect opens the in-app session for the computer',
      (tester) async {
    final backend = FakeBackend(
      machine: phoneMachine(),
      computers: [testRow(deviceId: 'studio', alias: 'Studio PC', status: 'Online')],
    );
    final controller = phone(backend: backend);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Connect'));
    await tester.pump(); // the connecting spinner animates; do not settle.

    expect(backend.spawned.last, ['connect', 'Studio PC']);
    expect(find.text('Connecting to Studio PC'), findsOneWidget);
    expect(find.text('Disconnect'), findsOneWidget);
  });

  testWidgets('the manual import links a pasted invitation', (tester) async {
    final controller = phone();
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Enter 12 words'));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsOneWidget);

    await tester.enterText(
      find.widgetWithText(TextField, 'Invitation'),
      'RHYD1:fake-link',
    );
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();

    // The fake bridge links at once; the home shows the linked confirmation.
    expect(find.text('Office PC is connected'), findsOneWidget);
    expect(find.text('View and control Office PC'), findsOneWidget);
  });

  testWidgets('the manual import needs text before it links', (tester) async {
    final controller = phone();
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Enter 12 words'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Connect')); // empty invitation
    await tester.pumpAndSettle();

    expect(find.text('Paste the invitation from the computer first.'),
        findsOneWidget);
    // Still in the dialog: nothing was linked.
    expect(find.text('Office PC is connected'), findsNothing);
  });

  testWidgets('the link flow shows the code to compare and Cancel',
      (tester) async {
    final backend = FakeBackend(machine: phoneMachine());
    backend.link = const LinkState(
        phase: 'phrase', phrase: 'ABCD1234', hostName: 'Studio PC');
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pump(); // the spinner animates; do not settle.

    expect(find.text('Compare the code with Studio PC'), findsOneWidget);
    expect(find.text('ABCD1234'), findsOneWidget);
    expect(find.text('Cancel'), findsOneWidget);
  });

  testWidgets('a failed link names the ways forward', (tester) async {
    final backend = FakeBackend(machine: phoneMachine());
    backend.link = const LinkState(
        phase: 'failed', error: 'The computer did not answer.');
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    expect(find.text('The connection did not go through'), findsOneWidget);
    expect(find.text('The computer did not answer.'), findsOneWidget);
    expect(find.text('Scan again'), findsOneWidget);
    expect(find.text('Enter 12 words'), findsOneWidget);
    expect(find.text('Dismiss'), findsOneWidget);
    // A failure never wears the green success check.
    expect(find.byIcon(Icons.check_circle), findsNothing);
    expect(find.byIcon(Icons.error), findsOneWidget);
  });

  testWidgets('the camera denial explains how to enable it and offers manual',
      (tester) async {
    var retried = 0;
    var manual = 0;
    var settings = 0;
    var closed = 0;
    await tester.pumpWidget(MaterialApp(
      home: ScannerDeniedCard(
        onRetry: () => retried++,
        onManual: () => manual++,
        onOpenSettings: () => settings++,
        onClose: () => closed++,
      ),
    ));
    await tester.pumpAndSettle();

    expect(find.text('The camera is turned off'), findsOneWidget);
    expect(find.textContaining('Nothing is recorded, stored or sent'),
        findsOneWidget);
    expect(find.text('Try again'), findsOneWidget);
    expect(find.text('Enter 12 words'), findsOneWidget);
    expect(find.text('Open settings'), findsOneWidget);
    expect(find.text('Back'), findsOneWidget);

    await tester.tap(find.text('Try again'));
    await tester.tap(find.text('Enter 12 words'));
    await tester.tap(find.text('Open settings'));
    await tester.tap(find.text('Back'));
    await tester.pumpAndSettle();

    expect(retried, 1);
    expect(manual, 1);
    expect(settings, 1);
    expect(closed, 1);
  });

  testWidgets('the no-camera recovery hides the settings route', (tester) async {
    await tester.pumpWidget(MaterialApp(
      home: ScannerDeniedCard(
        denied: false,
        onRetry: () {},
        onManual: () {},
        onOpenSettings: () {},
        onClose: () {},
      ),
    ));
    await tester.pumpAndSettle();

    expect(find.text('No camera is available'), findsOneWidget);
    expect(find.text('Open settings'), findsNothing);
    expect(find.text('Enter 12 words'), findsOneWidget);
  });
}