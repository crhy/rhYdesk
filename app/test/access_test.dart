import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart' show FilledButton, AlertDialog;
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';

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
}