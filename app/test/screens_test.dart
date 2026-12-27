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
import 'package:rhydesk/src/native/api.dart';

import 'golden_fonts.dart';

/// Screenshots of both themes at 1x and 2x (task rd14 step 4): the golden
/// images live in docs/screens and are regenerated with --update-goldens.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

Controller screenshot(String theme) {
  final backend = FakeBackend(
    machine: MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: theme,
      notifyConnected: true,
    ),
    // Issue #5: one computer per logo shape, so the store screenshot shows the
    // Spaced mark, Windows, Mint, an unknown Linux (Tux) and a phone.
    computers: [
      testRow(
        deviceId: 'studio',
        alias: 'Studio PC',
        advertisedName: 'studio.local',
        platform: 'Linux',
        system: 'linux:spaced:debian',
        pinned: true,
        status: 'Online',
        routes: ['192.168.1.20:21001'],
        lastAuthenticatedSecs: nowSecs - 10,
      ),
      testRow(
        deviceId: 'annex',
        alias: 'Road annex',
        advertisedName: 'road-annex.local',
        system: 'windows:windows:',
        status: 'Unreachable',
        statusHint: 'No direct route from here.',
        lastAuthenticatedSecs: nowSecs - 7200,
      ),
      testRow(
        deviceId: 'work',
        alias: 'Work laptop',
        advertisedName: 'work.local',
        system: 'linux:linuxmint:ubuntu,debian',
      ),
      testRow(
        deviceId: 'atelier',
        alias: 'Atelier box',
        advertisedName: 'atelier.local',
        system: 'linux:unknown:',
        status: 'Online',
      ),
      testRow(
        deviceId: 'pocket',
        alias: 'Pocket phone',
        advertisedName: 'pocket.local',
        platform: 'Android',
        system: 'android:unknown:',
        status: 'Online',
      ),
    ],
  );
  return Controller(backend: backend, clock: () => now)..refresh();
}

void main() {
  // The real fonts the goldens must show (task rd45b); without this every
  // glyph is an Ahem box.
  setUpAll(loadGoldenFonts);
  for (final theme in ['light', 'dark']) {
    for (final scale in ['1x', '2x']) {
      final dpr = scale == '2x' ? 2.0 : 1.0;
      testWidgets('rhYdesk $theme at $scale', (tester) async {
        tester.view.physicalSize = Size(1080 * dpr, 720 * dpr);
        tester.view.devicePixelRatio = dpr;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);

        await tester.pumpWidget(RhYdeskApp(controller: screenshot(theme)));
        await tester.pumpAndSettle();
        await expectLater(
          find.byType(RhYdeskApp),
          matchesGoldenFile('../../docs/screens/rhydesk-$theme-$scale.png'),
        );
      });
    }
  }
}