import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';

/// Design 06: the daemon drives the consent prompt and the host strip over the
/// whole window. Deny / View only / Allow control; no answer within the 30 s
/// window denies; "Stop sharing" closes the session at once.
const int nowSecs = 1700000000;

MachineInfo machine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

ConsentPrompt prompt() => ConsentPrompt(
      id: BigInt.from(7),
      name: 'Studio PC',
      fingerprint: 'ABCD1234',
      requested: ['View', 'Control'],
      timeoutSecs: BigInt.from(30),
    );

Future<Controller> openWithConsent(
  WidgetTester tester,
  FakeBackend backend, {
  DateTime Function()? clock,
}) async {
  final controller = Controller(backend: backend, clock: clock)..refresh();
  addTearDown(controller.dispose);
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  return controller;
}

void main() {
  testWidgets('the consent prompt shows who asks, the phrase window and the countdown',
      (tester) async {
    var now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(connected: true, consent: prompt()),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    expect(find.text('Allow Studio PC to connect?'), findsOneWidget);
    expect(find.text('Fingerprint ABCD1234'), findsOneWidget);
    expect(find.text('Requested: View, Control'), findsOneWidget);
    expect(find.text('Denies in 30 s'), findsOneWidget);
    expect(find.textContaining('No answer within the window denies'),
        findsOneWidget);
    expect(find.textContaining('Being viewed by'), findsNothing);
  });

  testWidgets('Allow control grants view and control and shows the strip',
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(connected: true, consent: prompt()),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    await tester.tap(find.text('Allow control'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-answer', '7', 'control'],
    ]);
    expect(find.text('Allow Studio PC to connect?'), findsNothing);
    expect(find.text('Being viewed by Studio PC (view, control)'),
        findsOneWidget);
  });

  testWidgets('View only grants view and shows the strip', (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(connected: true, consent: prompt()),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    await tester.tap(find.text('View only'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-answer', '7', 'view'],
    ]);
    expect(find.text('Being viewed by Studio PC (view)'), findsOneWidget);
  });

  testWidgets('Deny closes the prompt and brings no strip', (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(connected: true, consent: prompt()),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    await tester.tap(find.text('Deny'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-answer', '7', 'deny'],
    ]);
    expect(find.text('Allow Studio PC to connect?'), findsNothing);
    expect(find.textContaining('Being viewed by'), findsNothing);
  });

  testWidgets('no answer within the window denies', (tester) async {
    var now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(connected: true, consent: prompt()),
      clock: () => now,
    );
    final controller = await openWithConsent(tester, backend, clock: () => now);

    // The injected clock moves past the daemon's 30-second window.
    now = now.add(const Duration(seconds: 31));
    controller.refresh();
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['consent-timeout'],
    ]);
    expect(find.text('Allow Studio PC to connect?'), findsNothing);
    expect(controller.daemonUi?.consent, isNull);
  });

  testWidgets('"Stop sharing" closes the session at once', (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        strip: StripInfo(name: 'Studio PC', scope: ['view', 'control']),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    expect(find.text('Being viewed by Studio PC (view, control)'),
        findsOneWidget);
    await tester.tap(find.text('Stop sharing'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-stop-sharing'],
    ]);
    expect(find.textContaining('Being viewed by'), findsNothing);
  });
}