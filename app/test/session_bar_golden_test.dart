// Task rd45 step 5e: golden images of the redesigned session top bar, at the
// three widths rhY named (1920, 1366 and 390 px), in both themes, windowed and
// full screen. The bar is one continuous frosted-navy surface with the brand,
// the peer and its mode chip on the left, the segmented control pill in the
// middle and the single red disconnect at 75% of the width; below 700 px the
// pill folds into a More menu. These images are what rhY judges the bar by, so
// they are captured from the bar itself and committed under docs/screens/rd45
// (the same mechanism docs/screens/rd28 uses), regenerated with --update-goldens.
//
//   flutter test --update-goldens test/session_bar_golden_test.dart
//
// Two things these images say that the code does not: `captureImage` walks up
// to the nearest repaint boundary, so each golden is the whole window with the
// bar at the top of it (the bar alone is 48-52 px and would be a sliver); and
// the light and dark full-screen goldens are byte-identical, because the bar's
// glass, pill, chip and disconnect are all fixed dark colours over the remote
// desktop — the theme only reaches the windowed hairline. The close-up crops
// rhY judges the bar by are cut from the session screenshots in
// build/rd45/before-after.png.
@Tags(['golden'])
library;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/session_overlay.dart';
import 'package:rhydesk/src/theme.dart';

import 'golden_fonts.dart';

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

/// The committed bar goldens, relative to this test (app/test/).
const String goldenDir = '../../docs/screens/rd45';

FakeBackend seeded() => FakeBackend(
  machine: MachineInfo(
    deviceId: 'fake-machine-device-id',
    fingerprint: 'FAKE01',
    displayName: 'Road laptop',
    incomingEnabled: false,
    theme: 'system',
    notifyConnected: true,
  ),
  computers: [
    testRow(
      deviceId: 'studio',
      alias: 'Studio PC',
      advertisedName: 'studio.local',
      platform: 'Linux',
      status: 'Online',
      routes: ['192.168.1.20:21001'],
    ),
  ],
);

SessionState viewing() => const SessionState(
  phase: 'viewing',
  alias: 'Studio PC',
  deviceId: 'studio',
  route: '192.168.1.20:21001',
  granted: ['view', 'control'],
  control: true,
  clipboard: false,
  // Issue #5: the peer runs Spaced, so the bar draws its mark on the screen.
  system: 'linux:spaced:debian',
  // Task dp1 step 6: the session runs over QUIC, so the bar shows its way.
  way: 'Direct (UDP)',
);

/// Mount the session overlay alone at an exact size in the given theme, already
/// in a live session, and return the controller so the test can end it.
Future<Controller> mountBar(
  WidgetTester tester, {
  required Size size,
  required Brightness brightness,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);

  // The bar asks the desktop runner for real OS full screen; in a test there
  // is no window, so the channel is mocked and the in-app bar is what is
  // captured.
  tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
    const MethodChannel('rhydesk/window'),
    (call) async => null,
  );
  addTearDown(
    () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('rhydesk/window'),
      null,
    ),
  );

  final backend = seeded();
  final controller = Controller(backend: backend, clock: () => now);
  backend.session = viewing();
  controller.refresh();
  await tester.pumpWidget(
    MaterialApp(
      theme: rhYdeskTheme(brightness),
      home: ListenableBuilder(
        listenable: controller,
        builder: (context, _) => SessionOverlay(controller: controller),
      ),
    ),
  );
  await tester.pump();
  // Issue #5: the peer's logo is an asset, which loads on a future; settle so
  // the golden shows the mark and not the empty screen.
  await tester.pumpAndSettle();
  return controller;
}

void main() {
  // The real fonts the goldens must show (task rd45b); without this every
  // glyph is an Ahem box and every icon an empty square.
  setUpAll(loadGoldenFonts);
  for (final size in const [Size(1920, 1080), Size(1366, 768), Size(390, 844)]) {
    final tag = '${size.width.toInt()}px';
    for (final theme in ['light', 'dark']) {
      final brightness = theme == 'light' ? Brightness.light : Brightness.dark;

      testWidgets('rd45 bar $theme $tag windowed', (tester) async {
        final controller = await mountBar(
          tester,
          size: size,
          brightness: brightness,
        );
        await expectLater(
          find.byKey(const Key('session-bar')),
          matchesGoldenFile('$goldenDir/rd45-bar-$theme-$tag-windowed.png'),
        );
        controller.disconnectSession();
        await tester.pump();
        await tester.pumpAndSettle();
      });

      testWidgets('rd45 bar $theme $tag fullscreen', (tester) async {
        final controller = await mountBar(
          tester,
          size: size,
          brightness: brightness,
        );
        await tester.tap(find.byIcon(Icons.fullscreen));
        await tester.pump();
        // The bar is down with its intro toast; the golden is the bar itself.
        expect(find.textContaining('F11 leaves full screen'), findsOneWidget);
        await expectLater(
          find.byKey(const Key('session-bar')),
          matchesGoldenFile('$goldenDir/rd45-bar-$theme-$tag-fullscreen.png'),
        );
        controller.disconnectSession();
        await tester.pump();
        await tester.pumpAndSettle();
      });
    }
  }
}