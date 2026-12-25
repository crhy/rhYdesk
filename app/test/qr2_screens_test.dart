// Golden screenshots are rendered on Linux (release.yml checks them);
// other platforms draw text a few pixels differently, so the Windows
// workflow excludes this tag.
@Tags(['golden'])
library;

import 'package:material_ui/material_ui.dart' show Size;
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/lock.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/wallet.dart';
import 'package:rhydesk/src/scanner_page.dart';

import 'golden_fonts.dart';

/// Screenshots of the wallet passing on (issue #39 step 6): the wallet tab
/// with its paired rows and the ready count of the last bundle, the phone's
/// screen-lock gate and the card a phone without a lock sees, in both themes.
/// The golden images live in docs/screens/qr2 and are regenerated with
/// --update-goldens.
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

void main() {
  // The real fonts the goldens must show (task rd45b); without this every
  // glyph is an Ahem box.
  setUpAll(loadGoldenFonts);

  for (final theme in ['light', 'dark']) {
    testWidgets('qr2 wallet tab with paired rows and the ready count ($theme)',
        (tester) async {
      tester.view.physicalSize = const Size(1080, 720);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final backend = FakeBackend(
        machine: machine(theme),
        wallet: [
          testWalletRow(
            deviceId: 'desktop-a',
            displayName: 'Studio PC',
            paired: true,
            claim: WalletClaim(state: WalletClaimState.ready, deadlineSecs: BigInt.zero),
          ),
          testWalletRow(deviceId: 'desktop-b', displayName: 'Laptop'),
        ],
        link: LinkState(
          phase: 'linked',
          peerName: 'Pixel',
          triedAddresses: [],
          lastDelivery: ImportInfo(
            added: BigInt.one,
            alreadyPresent: BigInt.zero,
            ready: BigInt.one,
            identityChanged: [],
          ),
        ),
      );
      final controller = Controller(backend: backend, clock: () => now)..refresh();
      addTearDown(controller.dispose);
      await tester.pumpWidget(RhYdeskApp(controller: controller));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Wallet'));
      await tester.pumpAndSettle();

      expect(find.textContaining('· Ready'), findsOneWidget);
      expect(find.textContaining('· Pairing...'), findsOneWidget);
      expect(find.textContaining('last bundle: 1 added, 1 ready'), findsOneWidget);

      await expectLater(
        find.byType(RhYdeskApp),
        matchesGoldenFile('../../docs/screens/qr2/qr2-wallet-$theme.png'),
      );
    });

    testWidgets('qr2 phone screen-lock gate ($theme)', (tester) async {
      tester.view.physicalSize = const Size(480, 860);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      // Task rn1: the wallet opens straight away; the phone's lock stands in
      // front of the handoff only, where the phone proves it is its owner's.
      final lock = FakeScreenLock();
      final controller = Controller(
        backend: FakeBackend(
          machine: machine(theme),
          link: const LinkState(
            phase: 'linked',
            hostName: 'Road',
            hostDeviceId: 'road-id',
            triedAddresses: [],
          ),
        ),
        clock: () => now,
        screenLock: lock,
      )..refresh();
      addTearDown(controller.dispose);
      await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
      await tester.pumpAndSettle();

      expect(find.text('Road is connected'), findsOneWidget);
      await tester.tap(find.text('Send a desktop to Road'));
      await tester.pumpAndSettle();

      // The lock accepted, so the handoff scan is open.
      expect(find.byType(QrScanner), findsOneWidget);
      expect(lock.prompts, 1);

      await expectLater(
        find.byType(RhYdeskApp),
        matchesGoldenFile('../../docs/screens/qr2/qr2-lock-$theme.png'),
      );
    });

    testWidgets('qr2 phone without a screen lock ($theme)', (tester) async {
      tester.view.physicalSize = const Size(480, 860);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final lock = FakeScreenLock(locked: false);
      final controller = Controller(
        backend: FakeBackend(
          machine: machine(theme),
          link: const LinkState(
            phase: 'linked',
            hostName: 'Road',
            hostDeviceId: 'road-id',
            triedAddresses: [],
          ),
        ),
        clock: () => now,
        screenLock: lock,
      )..refresh();
      addTearDown(controller.dispose);
      await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
      await tester.pumpAndSettle();

      expect(find.text('Road is connected'), findsOneWidget);
      await tester.tap(find.text('Send a desktop to Road'));
      await tester.pumpAndSettle();

      // The wallet stays open; the handoff is refused with the one sentence
      // that names the fix. No prompt was shown.
      expect(
        find.textContaining('Passing on needs a screen lock'),
        findsOneWidget,
      );
      expect(find.byType(QrScanner), findsNothing);
      expect(lock.prompts, 0);

      await expectLater(
        find.byType(RhYdeskApp),
        matchesGoldenFile('../../docs/screens/qr2/qr2-no-lock-$theme.png'),
      );
    });
  }
}