import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/device_name.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/lock.dart';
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

Controller phone({FakeBackend? backend, DeviceName? deviceName}) {
  final controller = Controller(
    backend: backend ?? FakeBackend(machine: phoneMachine()),
    clock: () => now,
    deviceName: deviceName ?? DeviceName(read: () async => 'Pixel 8'),
  )..refresh();
  addTearDown(controller.dispose);
  return controller;
}

void main() {
  testWidgets('a second scan goes only to the linked controller', (tester) async {
    final backend = FakeBackend(machine: phoneMachine(), link: const LinkState(
      phase: 'linked', hostName: 'Road', hostDeviceId: 'road-id', triedAddresses: [],
    ));
    // The lock is injected so the handoff gate is deterministic; the test is
    // about the second scan reaching the linked controller only.
    final controller = Controller(
      backend: backend,
      clock: () => now,
      screenLock: FakeScreenLock(),
    )..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Send a desktop to Road'));
    await tester.pumpAndSettle();
    final scan = tester.widget<QrScanner>(find.byType(QrScanner)).onScan;
    scan('test-host-qr');
    scan('test-host-qr');
    await tester.pump();
    expect(backend.spawned, [['forward-invitation', 'road-id']]);
    expect(find.byType(QrScanner), findsNothing);
  });

  testWidgets('the wallet opens straight away; the handoff asks the lock',
      (tester) async {
    final lock = FakeScreenLock();
    final backend = FakeBackend(machine: phoneMachine(), link: const LinkState(
      phase: 'linked', hostName: 'Road', hostDeviceId: 'road-id', triedAddresses: [],
    ));
    final controller = Controller(
      backend: backend,
      clock: () => now,
      screenLock: lock,
    )..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();

    // Task rn1: the wallet itself opens with no gate. The lock stands in
    // front of the handoff only, where the phone proves it is its owner's.
    expect(find.text('Road is connected'), findsOneWidget);
    expect(lock.prompts, 0);
    await tester.tap(find.text('Send a desktop to Road'));
    await tester.pumpAndSettle();

    expect(lock.prompts, 1);
    expect(find.byType(QrScanner), findsOneWidget);
  });

  testWidgets('a phone without a screen lock says passing on needs one',
      (tester) async {
    final lock = FakeScreenLock(locked: false);
    final backend = FakeBackend(machine: phoneMachine(), link: const LinkState(
      phase: 'linked', hostName: 'Road', hostDeviceId: 'road-id', triedAddresses: [],
    ));
    final controller = Controller(
      backend: backend,
      clock: () => now,
      screenLock: lock,
    )..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();

    // The wallet stays open; the handoff is refused with the one sentence
    // that names the fix. No prompt was shown.
    await tester.tap(find.text('Send a desktop to Road'));
    await tester.pumpAndSettle();

    expect(
      find.textContaining('Passing on needs a screen lock'),
      findsOneWidget,
    );
    expect(find.byType(QrScanner), findsNothing);
    expect(lock.prompts, 0);
  });

  testWidgets('first run happens by itself and opens the scan screen',
      (tester) async {
    final controller = phone(backend: FakeBackend());
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();

    // The identity was created by itself at the first refresh (task rn1);
    // the phone opens straight to the wallet. No protocol words, no device
    // ids: just the scan screen. The remembered computers live on the bottom
    // nav's Computers tab (rd45).
    expect(controller.machine, isNotNull);
    expect(find.text("Scan a computer's QR code"), findsOneWidget);
    expect(find.text('Enter 12 words'), findsOneWidget);
    expect(find.textContaining('RHYD1'), findsNothing);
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
    final backend = FakeBackend(machine: phoneMachine());
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Enter 12 words'));
    await tester.pumpAndSettle();
    expect(find.byType(AlertDialog), findsOneWidget);

    await tester.enterText(
      find.widgetWithText(TextField, 'Invitation'),
      'RHYD1:fake-link',
    );
    await tester.tap(find.text('Connect'));
    await tester.pump(); // the join runs on its own thread; do not settle.

    // As the bridge does, the run starts and the invitation goes straight to
    // "waiting" with the computer's name; the home shows that progress.
    expect(find.text('Connecting to Office PC'), findsOneWidget);

    // The computer answers on its own screen; the poll picks the finished run
    // up and the home shows the linked confirmation.
    backend.link = const LinkState(
        phase: 'linked', hostName: 'Office PC', triedAddresses: []);
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();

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
        phase: 'phrase',
        phrase: 'ABCD1234',
        hostName: 'Studio PC',
        triedAddresses: []);
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pump(); // the spinner animates; do not settle.

    expect(find.text('Compare the code with Studio PC'), findsOneWidget);
    expect(find.text('ABCD1234'), findsOneWidget);
    expect(find.text('Cancel'), findsOneWidget);
  });

  testWidgets('a failed link names the ways forward', (tester) async {
    final backend = FakeBackend(machine: phoneMachine());
    backend.link = const LinkState(
        phase: 'failed', error: 'The computer did not answer.', triedAddresses: []);
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    // Task rq1 step 7: the headline is one sentence without addresses or
    // "mesh"; the raw reason sits behind "Expert" (task rn1).
    expect(find.text('The connection did not go through'), findsOneWidget);
    expect(
        find.text('The computer is in another network and rhYdesk cannot '
            'reach it from there yet.'),
        findsOneWidget);
    expect(find.text('Scan again'), findsOneWidget);
    expect(find.text('Enter 12 words'), findsOneWidget);
    expect(find.text('Dismiss'), findsOneWidget);
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.textContaining('The computer did not answer.'), findsOneWidget);
    // A failure never wears the green success check.
    expect(find.byIcon(Icons.check_circle), findsNothing);
    expect(find.byIcon(Icons.error), findsOneWidget);
  });

  testWidgets('a failed join names the addresses tried and, off mesh, how to join',
      (tester) async {
    // rd57 (issue #26): every candidate failed, so the panel lists the routes
    // it dialled and — because this phone holds no 100.64.x.x address — says
    // plainly what is missing. rd58b reworded the advice: the app carries the
    // mesh client itself, so scanning the computer's QR is a real join. Task
    // rq1 step 7 puts the addresses and the advice behind "More".
    final backend = FakeBackend(machine: phoneMachine())..onMesh = false
      ..mesh = const MeshStatus(phase: 'not joined');
    backend.link = const LinkState(
        phase: 'failed',
        error: 'no route reached the computer',
        triedAddresses: ['192.168.88.50:53317', '100.64.0.2:53317']);
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    expect(find.text('The connection did not go through'), findsOneWidget);
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(
        find.textContaining('Tried: 192.168.88.50:53317, 100.64.0.2:53317'),
        findsOneWidget);
    expect(
        find.textContaining('This phone cannot reach the computer from outside '
            'its own network yet. On that computer, open Show QR code, turn on '
            '"Phones can reach this computer from anywhere", scan that code here, '
            'then try again.'),
        findsOneWidget);
  });

  testWidgets('embedded mesh works without an Android VPN interface', (tester) async {
    final backend = FakeBackend(machine: phoneMachine())
      ..onMesh = false
      ..mesh = const MeshStatus(phase: 'joined', address: '100.64.0.7')
      ..link = const LinkState(phase: 'failed', triedAddresses: ['100.64.0.2:53317']);
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Tried: 100.64.0.2'), findsOneWidget);
    expect(find.textContaining('cannot reach the computer from outside'), findsNothing);
  });

  testWidgets('a phone on the mesh is never told to join one', (tester) async {
    // rd57: the advice is for a phone with no mesh address at all; a phone
    // that is on the mesh still gets the tried list, never the advice.
    final backend = FakeBackend(machine: phoneMachine()); // onMesh stays true
    backend.link = const LinkState(
        phase: 'failed',
        error: 'the computer did not answer',
        triedAddresses: ['100.64.0.2:53317']);
    await tester.pumpWidget(RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.textContaining('Tried: 100.64.0.2:53317'), findsOneWidget);
    expect(find.textContaining('cannot reach the computer from outside'), findsNothing);
  });

  testWidgets('the phone home shows its network status in plain words', (tester) async {
    // rd58b (issue #26): the app carries the mesh client itself. Task rn1:
    // the home line says what that means to a person - remote reach works, is
    // on its way, or stays local - never the protocol words.
    final backend = FakeBackend(machine: phoneMachine());
    final controller = phone(backend: backend);
    backend.mesh = const MeshStatus(phase: 'joined', address: '100.64.0.7');
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    expect(find.text('Works from anywhere'), findsOneWidget);

    backend.mesh = const MeshStatus(phase: 'connecting');
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    expect(find.text('Setting up remote access'), findsOneWidget);

    backend.mesh = const MeshStatus(phase: 'not joined');
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    expect(find.text('Works on your local network only'), findsOneWidget);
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