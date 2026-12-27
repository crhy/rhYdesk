import 'package:qr_flutter/qr_flutter.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/wallet.dart';
import 'package:rhydesk/src/wallet_tab.dart';

/// Design 08: the wallet of remote desktops — add a desktop from its QR,
/// send one, a selection or all, and the one-time link. The fake backend
/// records every call; the link's phases are driven by the test itself.
const int nowSecs = 1700000000;

/// The unix second a retrying row's code stops being good (issue #39 step 2).
const int claimDeadlineSecs = nowSecs + 305;
final DateTime now =
    DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo machine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

List<WalletRow> twoDesktops() => [
      testWalletRow(deviceId: 'desktop-a', displayName: 'Studio PC'),
      testWalletRow(deviceId: 'desktop-b', displayName: 'Laptop'),
    ];

/// Open the Wallet tab over a seeded backend.
Future<Controller> openWallet(WidgetTester tester, FakeBackend backend) async {
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  addTearDown(controller.dispose);
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Wallet'));
  await tester.pumpAndSettle();
  return controller;
}

/// The dialog's buttons and fields, scoped to the dialog so the tab behind
/// it does not produce a second match.
Finder dialogButton(String label) => find.descendant(
    of: find.byType(AlertDialog),
    matching: find.widgetWithText(FilledButton, label));

/// The link strip shows the code and the phrase as selectable text, which
/// find.text does not match; this finds them by their content.
Finder selectable(String text) => find.byWidgetPredicate(
    (widget) => widget is SelectableText && widget.data == text);

void main() {
  testWidgets('a phone handoff waits for a click before pairing', (tester) async {
    final backend = FakeBackend(machine: machine(), link: const LinkState(
      phase: 'linked', peerName: 'Pixel', pendingHost: 'Studio',
      pendingInvitation: 'test-qr', triedAddresses: [],
    ));
    await openWallet(tester, backend);
    expect(find.textContaining('Pixel sent an invitation to Studio'), findsOneWidget);
    expect(backend.spawned, isEmpty);
    await tester.tap(find.text('Review invitation'));
    await tester.pump();
    expect(backend.spawned.last, ['pair', 'test-qr']);
  });

  testWidgets('Add desktop keeps the public card the QR carried',
      (tester) async {
    final backend = FakeBackend(machine: machine());
    final controller = await openWallet(tester, backend);

    expect(find.textContaining('No desktops yet'), findsOneWidget);
    await tester.tap(find.widgetWithText(OutlinedButton, 'Add desktop'));
    await tester.pumpAndSettle();

    final qrField = find
        .descendant(of: find.byType(AlertDialog), matching: find.byType(TextField))
        .first;
    await tester.enterText(qrField, 'rhYdesk:test-invitation');
    await tester.pump();
    await tester.tap(dialogButton('Add'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['wallet-add-qr', 'rhYdesk:test-invitation'],
    ]);
    expect(controller.wallet.single.displayName, 'Desktop 1');
    expect(find.text('Desktop 1'), findsOneWidget);
  });

  testWidgets('Send sends the ticked desktop only', (tester) async {
    final backend = FakeBackend(machine: machine(), wallet: twoDesktops());
    final controller = await openWallet(tester, backend);

    // Tick the first row (Studio PC), then open the send dialog.
    await tester.tap(find.byType(Checkbox).first);
    await tester.pumpAndSettle();
    expect(controller.walletSelection, {'desktop-a'});

    await tester.tap(find.widgetWithText(FilledButton, 'Send'));
    await tester.pumpAndSettle();
    expect(find.text('Send 1 desktop'), findsOneWidget);
    await tester.tap(dialogButton('Send'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['wallet-send', 'qr', 'desktop-a'],
    ]);
    expect(find.text('1 desktop sent, valid for 300s.'), findsOneWidget);
  });

  testWidgets('Send with nothing ticked sends every desktop', (tester) async {
    final backend = FakeBackend(machine: machine(), wallet: twoDesktops());
    await openWallet(tester, backend);

    await tester.tap(find.widgetWithText(FilledButton, 'Send'));
    await tester.pumpAndSettle();
    expect(find.text('Send all desktops'), findsOneWidget);
    await tester.tap(dialogButton('Send'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['wallet-send', 'qr', 'all'],
    ]);
    expect(find.text('2 desktops sent, valid for 300s.'), findsOneWidget);
  });

  testWidgets('the send dialog says works on the same network only when the '
      'ticket carries no mesh block', (tester) async {
    final backend = FakeBackend(machine: machine(), wallet: twoDesktops());
    await openWallet(tester, backend);

    // A QR send: the ticket carries no known client, so no mesh block.
    await tester.tap(find.widgetWithText(FilledButton, 'Send'));
    await tester.pumpAndSettle();
    await tester.tap(dialogButton('Send'));
    await tester.pumpAndSettle();
    expect(find.text('Works on the same network only.'), findsOneWidget);

    // The linked computer delivery: the host answered the mesh request, so
    // the ticket carries the mesh block and the phone stays quiet.
    await tester.tap(dialogButton('Done'));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Send'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Linked computer'));
    await tester.pumpAndSettle();
    await tester.tap(dialogButton('Send'));
    await tester.pumpAndSettle();
    expect(find.text('Works on the same network only.'), findsNothing);
  });

  testWidgets('wallet rows say where the background claim stands',
      (tester) async {
    final backend = FakeBackend(machine: machine(), wallet: [
      testWalletRow(
        deviceId: 'desktop-a',
        displayName: 'Studio PC',
        paired: true,
        claim: WalletClaim(state: WalletClaimState.ready, deadlineSecs: BigInt.zero),
      ),
      testWalletRow(
        deviceId: 'desktop-b',
        displayName: 'Laptop',
        claim: WalletClaim(state: WalletClaimState.pairing, deadlineSecs: BigInt.zero),
      ),
      testWalletRow(
        deviceId: 'desktop-c',
        displayName: 'Office PC',
        claim: WalletClaim(
          state: WalletClaimState.retrying,
          deadlineSecs: BigInt.from(claimDeadlineSecs),
        ),
      ),
      testWalletRow(
        deviceId: 'desktop-d',
        displayName: 'Tablet',
        claim: WalletClaim(state: WalletClaimState.expired, deadlineSecs: BigInt.zero),
      ),
    ]);
    await openWallet(tester, backend);

    // Issue #39 step 2: the add never waits, so every row shows what its
    // claim is doing until the host answers or the code's window ends.
    expect(find.textContaining('· Ready'), findsOneWidget);
    expect(find.textContaining('· Pairing...'), findsOneWidget);
    expect(
      find.textContaining('Not reachable yet. Trying again until '
          '${claimDeadlineText(BigInt.from(claimDeadlineSecs))}'),
      findsOneWidget,
    );
    expect(find.textContaining('· Scan the code again'), findsOneWidget);
  });

  test('the claim deadline reads as a 12-hour clock, never military time', () {
    final afternoon = DateTime(2023, 1, 1, 17, 5);
    expect(
      claimDeadlineText(BigInt.from(afternoon.millisecondsSinceEpoch ~/ 1000)),
      '5:05 p.m.',
    );
    final morning = DateTime(2023, 1, 1, 9, 5);
    expect(
      claimDeadlineText(BigInt.from(morning.millisecondsSinceEpoch ~/ 1000)),
      '9:05 a.m.',
    );
  });

  testWidgets('the linked strip counts the ready desktops of the last bundle',
      (tester) async {
    final backend = FakeBackend(machine: machine(), link: LinkState(
      phase: 'linked', peerName: 'Pixel', triedAddresses: [],
      lastDelivery: ImportInfo(
        added: BigInt.one,
        alreadyPresent: BigInt.zero,
        ready: BigInt.one,
        identityChanged: const [],
      ),
    ));
    await openWallet(tester, backend);

    expect(find.textContaining('last bundle: 1 added, 1 ready'), findsOneWidget);
  });

  testWidgets('The link shows the code and phrase, and links on approval',
      (tester) async {
    final backend = FakeBackend(machine: machine());
    final controller = await openWallet(tester, backend);

    // The computer side starts: it listens and shows the temporary code.
    // One pump, not settle: the waiting spinner animates forever.
    await tester.tap(find.widgetWithText(FilledButton, 'Link this computer'));
    await tester.pump();
    expect(backend.spawned, [
      ['wallet-link-start'],
    ]);
    expect(selectable('FAKE01'), findsOneWidget);
    expect(find.byType(QrImageView), findsOneWidget);
    expect(find.text('Waiting for the phone to scan the link code.'),
        findsOneWidget);

    // The phone claims: both devices show the same phrase and the computer
    // knows the phone's name.
    backend.link = const LinkState(
        phase: 'phrase',
        phrase: 'alpha bravo',
        peerName: 'Pixel',
        triedAddresses: []);
    controller.refresh();
    await tester.pumpAndSettle();
    expect(selectable('alpha bravo'), findsOneWidget);
    expect(find.textContaining('claimed by Pixel'), findsOneWidget);

    // Approval links the phone; anything else denies.
    await tester.tap(find.widgetWithText(FilledButton, 'Allow'));
    await tester.pumpAndSettle();
    expect(backend.spawned.last, ['wallet-link-approve', 'yes']);
    expect(find.textContaining('Linked with Pixel'), findsOneWidget);
  });
}