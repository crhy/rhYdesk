import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart'
    show FilledButton, AlertDialog, Switch, ValueKey;
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart' show UiState;

/// Design 06: the Access tab — who can connect here, fingerprints,
/// permissions, expiry and instant revoke; the host daemon card.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo machine() => MachineInfo(
  deviceId: 'fake-machine-device-id',
  fingerprint: 'FAKE01',
  displayName: 'Road laptop',
  incomingEnabled: false,
  theme: 'system',
  notifyConnected: true,
);

Future<Controller> openAccess(
  FakeBackend backend,
  WidgetTester tester,
) async {
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Access'));
  await tester.pumpAndSettle();
  return controller;
}

/// Design 08 asks "Are you sure?" before every revoke; confirm presses the
/// dialog's own action button, not the row behind it.
Future<void> confirm(WidgetTester tester, String action) async {
  await tester.tap(find.descendant(
    of: find.byType(AlertDialog),
    matching: find.widgetWithText(FilledButton, action),
  ));
  await tester.pumpAndSettle();
}

void main() {
  test('enabling incoming starts a fresh host without waiting for sign-in', () {
    final backend = FakeBackend(machine: machine());
    final controller = Controller(backend: backend)..refresh();
    addTearDown(controller.dispose);
    controller.setIncomingEnabled(false);
    expect(backend.daemonRunning, isFalse);
    controller.setIncomingEnabled(true);
    expect(backend.daemonRunning, isTrue);
  });

  testWidgets('a sign-in host is recognized without spawning a second host',
      (tester) async {
    final backend = FakeBackend(machine: machine(),
        daemonUi: const UiState(connected: true));
    final controller = await openAccess(backend, tester);
    controller.setIncomingEnabled(true);
    await tester.pump();
    expect(backend.daemonRunning, isFalse);
    expect(find.text('Started outside the app'), findsOneWidget);
    controller.dispose();
  });

  testWidgets('access lists scopes and expiry; revoke closes the grant',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      access: [
        testGrant(
          subject: 'studio',
          subjectName: 'Studio PC',
          scopes: ['View', 'Control'],
          expiresAtSecs: nowSecs + 1800,
        ),
        testGrant(
          subject: 'phone',
          subjectName: 'rhY phone',
          scopes: ['View'],
          expiresAtSecs: nowSecs - 10,
        ),
      ],
    );
    final controller = await openAccess(backend, tester);

    expect(find.text('Studio PC'), findsOneWidget);
    expect(find.text('rhY phone'), findsOneWidget);
    expect(find.textContaining('View, Control'), findsOneWidget);
    expect(find.textContaining('Expires in 30 min'), findsOneWidget);
    expect(find.textContaining('Expired'), findsOneWidget);

    await tester.tap(find.text('Revoke').first);
    await tester.pumpAndSettle();
    // Design 08: revoke asks first, naming exactly what changes.
    expect(find.text('Are you sure?'), findsOneWidget);
    expect(
      find.text('Studio PC will be disconnected and can no longer connect.'),
      findsOneWidget,
    );
    await confirm(tester, 'Revoke');
    expect(controller.access.first.revoked, isTrue);
    expect(find.textContaining('Revoked'), findsOneWidget);
    // The revoked row's button is disabled.
    expect(
      tester.widget<FilledButton>(find.widgetWithText(FilledButton, 'Revoke').first)
          .onPressed,
      isNull,
    );
  });

  testWidgets('revoking asks first; Cancel changes nothing', (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      access: [testGrant(subject: 'studio', subjectName: 'Studio PC')],
    );
    final controller = await openAccess(backend, tester);

    await tester.tap(find.text('Revoke'));
    await tester.pumpAndSettle();
    expect(find.text('Are you sure?'), findsOneWidget);

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(controller.access.first.revoked, isFalse);
    expect(find.text('Are you sure?'), findsNothing);
  });

  testWidgets('Revoke all closes every open grant', (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      access: [
        testGrant(subject: 'studio', subjectName: 'Studio PC'),
        testGrant(subject: 'phone', subjectName: 'rhY phone', scopes: ['View']),
      ],
    );
    final controller = await openAccess(backend, tester);

    await tester.tap(find.text('Revoke all'));
    await tester.pumpAndSettle();
    expect(find.text('Are you sure?'), findsOneWidget);
    await confirm(tester, 'Revoke all');
    expect(controller.access.every((row) => row.revoked), isTrue);
    expect(find.text('Revoke all'), findsNothing);
  });

  testWidgets('a phone-passed grant names the phone\'s wallet and revoking the phone cuts everything it passed on',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      computers: [
        ComputerRow(
          deviceId: 'phone',
          fingerprint: 'PHONEFP',
          alias: 'rhY phone',
          advertisedName: 'phone.local',
          platform: 'Android',
          pinned: false,
          routes: [],
          identityChanged: false,
          status: 'Online',
        ),
      ],
      access: [
        testGrant(
          subject: 'phone',
          subjectName: 'rhY phone',
          scopes: ['View'],
        ),
        testGrant(
          subject: 'laptop',
          subjectName: 'Studio PC',
          via: 'phone',
        ),
      ],
    );
    final controller = await openAccess(backend, tester);

    expect(
      find.textContaining("from rhY phone's wallet"),
      findsOneWidget,
    );

    // Issue #39 step 5: one tap on the passed row opens the choice.
    await tester.tap(find.byKey(const ValueKey('revoke-laptop')));
    await tester.pumpAndSettle();
    expect(
      find.text("Revoke rhY phone's wallet access?"),
      findsOneWidget,
    );
    expect(
      find.text(
        'rhY phone, Studio PC will be disconnected and can no longer connect.',
      ),
      findsOneWidget,
    );
    await confirm(tester, "Revoke rhY phone's wallet access");
    expect(
      controller.access.every((row) => row.revoked),
      isTrue,
    );
  });

  testWidgets('the passed grant\'s dialog can cut only that client',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      computers: [
        ComputerRow(
          deviceId: 'phone',
          fingerprint: 'PHONEFP',
          alias: 'rhY phone',
          advertisedName: 'phone.local',
          platform: 'Android',
          pinned: false,
          routes: [],
          identityChanged: false,
          status: 'Online',
        ),
      ],
      access: [
        testGrant(
          subject: 'phone',
          subjectName: 'rhY phone',
          scopes: ['View'],
        ),
        testGrant(
          subject: 'laptop',
          subjectName: 'Studio PC',
          via: 'phone',
        ),
      ],
    );
    final controller = await openAccess(backend, tester);

    await tester.tap(find.byKey(const ValueKey('revoke-laptop')));
    await tester.pumpAndSettle();
    await tester.tap(find.descendant(
      of: find.byType(AlertDialog),
      matching: find.text('Only Studio PC'),
    ));
    await tester.pumpAndSettle();

    expect(controller.access[1].revoked, isTrue);
    expect(controller.access[0].revoked, isFalse);
  });

  testWidgets('the host daemon starts and stops from the Access tab',
      (tester) async {
    final backend = FakeBackend(machine: machine(), daemonRunning: false);
    await openAccess(backend, tester);

    expect(
      find.text('Stopped — start it to serve incoming connections.'),
      findsOneWidget,
    );
    await tester.tap(find.text('Start'));
    await tester.pumpAndSettle();
    expect(
      find.text('Running — incoming connections are served here.'),
      findsOneWidget,
    );
    await tester.tap(find.text('Stop'));
    await tester.pumpAndSettle();
    expect(
      find.text('Stopped — start it to serve incoming connections.'),
      findsOneWidget,
    );
  });

  // Issue #16: the unattended toggle exists in the app, not only the CLI.
  testWidgets('the unattended toggle approves a bounded window and shows it',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      clock: () => now,
      access: [
        testGrant(subject: 'studio', subjectName: 'Studio PC'),
      ],
    );
    final controller = await openAccess(backend, tester);

    // No window yet: the switch is off and no unattended text is shown.
    expect(find.textContaining('unattended for'), findsNothing);
    expect(tester.widget<Switch>(find.byKey(const ValueKey('unattended-toggle-studio'))).value, isFalse);

    await tester.tap(find.byKey(const ValueKey('unattended-toggle-studio')));
    await tester.pumpAndSettle();
    // Design 06: an explicit expiry choice with a day picker, default 90.
    expect(
      find.text('Allow Studio PC to connect without asking?'),
      findsOneWidget,
    );
    expect(find.text('90'), findsOneWidget);
    await confirm(tester, 'Allow unattended');

    expect(
      controller.access.first.unattendedUntilSecs,
      nowSecs + 90 * 86_400,
    );
    expect(find.textContaining('unattended for 90 more days'), findsOneWidget);
    expect(tester.widget<Switch>(find.byKey(const ValueKey('unattended-toggle-studio'))).value, isTrue);
  });

  testWidgets('the unattended toggle withdraws an open window after confirming',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      clock: () => now,
      access: [
        testGrant(
          subject: 'studio',
          subjectName: 'Studio PC',
          unattendedUntilSecs: nowSecs + 90 * 86_400,
        ),
      ],
    );
    final controller = await openAccess(backend, tester);

    expect(find.textContaining('unattended for 90 more days'), findsOneWidget);
    expect(tester.widget<Switch>(find.byKey(const ValueKey('unattended-toggle-studio'))).value, isTrue);

    await tester.tap(find.byKey(const ValueKey('unattended-toggle-studio')));
    await tester.pumpAndSettle();
    expect(find.text('Are you sure?'), findsOneWidget);
    expect(
      find.text('Studio PC will be asked for every session again.'),
      findsOneWidget,
    );
    await confirm(tester, 'Turn off');

    expect(controller.access.first.unattendedUntilSecs, isNull);
    expect(find.textContaining('unattended for'), findsNothing);
    expect(tester.widget<Switch>(find.byKey(const ValueKey('unattended-toggle-studio'))).value, isFalse);
  });

  testWidgets('the unattended text counts the window down and revoked grants show none',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      clock: () => now,
      access: [
        testGrant(
          subject: 'studio',
          subjectName: 'Studio PC',
          unattendedUntilSecs: nowSecs + 3 * 86_400,
        ),
        testGrant(
          subject: 'phone',
          subjectName: 'rhY phone',
          scopes: ['View'],
          revoked: true,
          unattendedUntilSecs: nowSecs + 3 * 86_400,
        ),
      ],
    );
    await openAccess(backend, tester);

    // Only the live grant carries the countdown.
    expect(find.textContaining('unattended for 3 more days'), findsOneWidget);
  });

  testWidgets('the unattended dialog carries the live-session guard; Cancel changes nothing',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      clock: () => now,
      access: [
        testGrant(subject: 'studio', subjectName: 'Studio PC'),
      ],
    );
    final controller = await openAccess(backend, tester);

    await tester.tap(find.byKey(const ValueKey('unattended-toggle-studio')));
    await tester.pumpAndSettle();
    // Issue #16: the guard is spelled out — a window written during a live
    // session from this device is withdrawn by the daemon.
    expect(
      find.textContaining(
        'A window set during a live session from this device is withdrawn',
      ),
      findsOneWidget,
    );

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(controller.access.first.unattendedUntilSecs, isNull);
    expect(find.textContaining('unattended for'), findsNothing);
  });
}