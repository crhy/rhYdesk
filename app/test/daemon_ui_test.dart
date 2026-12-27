import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/warning_banner.dart';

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
    // The fingerprint stays out of the consent prompt (task rn1): who asks,
    // what is requested and the countdown are all a newcomer needs.
    expect(find.textContaining('ABCD1234'), findsNothing);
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

  /// Issue #40: the refused visitor's attempt arrives as the host's red
  /// warning, naming who, where from, from what place, when and why.
  testWidgets('the red warning names who tried, from where, when and why',
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        warning: WarningInfo(
          // 2:13 p.m. in the time zone of whoever runs the test.
          time: BigInt.from(
              DateTime(2023, 11, 14, 14, 13).millisecondsSinceEpoch ~/ 1000),
          who: 'Studio PC',
          address: '203.0.113.9:51234',
          place: 'approximately Dublin, Ireland',
          reason: 'somebody is already connected',
          known: true,
          mesh: false,
          device: 'ab12cd34',
          more: 3,
        ),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    expect(find.text('Someone else is trying to connect'), findsOneWidget);
    expect(find.text('Studio PC'), findsWidgets);
    expect(find.text('203.0.113.9:51234'), findsOneWidget);
    expect(find.text('approximately Dublin, Ireland'), findsOneWidget);
    expect(find.text('Nov 14, 2023 at 2:13 p.m.'), findsOneWidget);
    expect(find.text('somebody is already connected'), findsOneWidget);
    expect(find.text('and 3 more attempts'), findsOneWidget);
    expect(find.text('Revoke this device'), findsOneWidget);
    expect(find.text('Block this stranger'), findsNothing);
  });

  /// Issue #40: a device rhYdesk knows is revoked; the warning goes with the
  /// answer.
  testWidgets('"Revoke this device" revokes the named device and clears the warning',
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        warning: WarningInfo(
          time: BigInt.from(nowSecs),
          who: 'Studio PC',
          address: '203.0.113.9:51234',
          place: '',
          reason: 'somebody is already connected',
          known: true,
          mesh: false,
          device: 'ab12cd34',
          more: 0,
        ),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    await tester.tap(find.text('Revoke this device'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-revoke', 'ab12cd34'],
    ]);
    expect(find.text('Revoke this device'), findsNothing);
    expect(controllerWarning(backend), isNull);
  });

  /// Issue #40: a stranger gets "Block this stranger", and Dismiss hides the
  /// warning without acting.
  testWidgets('a stranger is blocked by address, and Dismiss hides the warning',
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        warning: WarningInfo(
          time: BigInt.from(nowSecs),
          who: 'Unknown device',
          address: '198.51.100.7:40000',
          place: 'on your own network',
          reason: 'no grant exists for this device',
          known: false,
          mesh: false,
          more: 0,
        ),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    expect(find.text('Block this stranger'), findsOneWidget);
    expect(find.text('Revoke this device'), findsNothing);

    await tester.tap(find.text('Dismiss'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-dismiss-warning'],
    ]);
    expect(find.text('Block this stranger'), findsNothing);
  });

  /// qr4b step 1: a mesh visitor's address is the loopback sentinel every mesh
  /// device shares, so the warning offers "Block this device" for the proven
  /// device, never the address.
  testWidgets('a mesh visitor blocks by device, not by the sentinel address',
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        warning: WarningInfo(
          time: BigInt.from(nowSecs),
          who: 'Dad\'s phone',
          address: '127.0.0.1:0',
          place: '',
          reason: 'somebody is already connected',
          known: true,
          mesh: true,
          device: 'ab12cd34',
          more: 0,
        ),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    expect(find.text('Block this device'), findsOneWidget);
    expect(find.text('Block this stranger'), findsNothing);
    // The mesh visitor's place reads as plain words (task rn1), never the
    // shared loopback sentinel.
    expect(find.text('from anywhere'), findsOneWidget);
    expect(find.textContaining('127.0.0.1'), findsNothing);

    await tester.tap(find.text('Block this device'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-block-device', 'ab12cd34'],
    ]);
    expect(find.text('Block this device'), findsNothing);
  });

  /// Task qr4c step 2: one of the owner's own devices, with a live grant, is
  /// trying to connect while another session runs. The host shows a calm blue
  /// line, not the red warning: "Let it in" ends the running session and
  /// serves the newcomer.
  testWidgets("the owner's other device gets a calm line, not the red warning",
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        strip: StripInfo(name: 'Road laptop', scope: ['view']),
        replace: ReplacePrompt(
          id: BigInt.from(9),
          name: 'Office PC',
          fingerprint: 'EF567890',
          timeoutSecs: BigInt.from(30),
        ),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    expect(find.text('Office PC wants to connect too'), findsOneWidget);
    expect(find.text('Someone else is trying to connect'), findsNothing);
    expect(find.text('Let it in'), findsOneWidget);
    expect(find.text('Dismiss'), findsOneWidget);

    await tester.tap(find.text('Let it in'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-answer-replace', '9', 'let_in'],
    ]);
    expect(find.text('Office PC wants to connect too'), findsNothing);
  });

  /// Task qr4c step 2: "Dismiss" keeps the running session and turns the
  /// newcomer away; the calm line goes with the answer.
  testWidgets('dismissing the calm line keeps the running session',
      (tester) async {
    final now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);
    final backend = FakeBackend(
      machine: machine(),
      daemonUi: UiState(
        connected: true,
        replace: ReplacePrompt(
          id: BigInt.from(9),
          name: 'Office PC',
          fingerprint: 'EF567890',
          timeoutSecs: BigInt.from(30),
        ),
      ),
      clock: () => now,
    );
    await openWithConsent(tester, backend, clock: () => now);

    await tester.tap(find.text('Dismiss'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['daemon-answer-replace', '9', 'dismiss'],
    ]);
    expect(find.text('Office PC wants to connect too'), findsNothing);
  });

  /// A phone 320 px wide with an IPv6 address: nothing overflows, in the host
  /// form with its button and in the fixed-height session form.
  testWidgets('the warning fits a narrow phone', (tester) async {
    tester.view.physicalSize = const Size(320, 640);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final warning = WarningInfo(
      time: BigInt.from(nowSecs),
      who: 'says it is ${'W' * 40} (not verified)',
      address: '[2001:db8:85a3:1234:5678:8a2e:370:7334]:51234',
      place: 'approximately Llanfairpwllgwyngyll, United Kingdom',
      reason: 'this computer is not accepting connections right now',
      known: false,
      mesh: false,
      more: 14,
    );
    for (final action in [null, const Text('Block this stranger')]) {
      await tester.pumpWidget(MaterialApp(
        home: Column(children: [
          WarningBanner(warning: warning, onDismiss: () {}, action: action),
        ]),
      ));
      expect(tester.takeException(), isNull);
      expect(find.text('and 14 more attempts'), findsOneWidget);
    }
  });
}

/// The warning the fake backend still holds, for the tests that clear it.
WarningInfo? controllerWarning(FakeBackend backend) =>
    backend.daemonUiState().warning;