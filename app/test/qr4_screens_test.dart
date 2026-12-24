// Golden screenshots are rendered on Linux (release.yml checks them);
// other platforms draw text a few pixels differently, so the Windows
// workflow excludes this tag.
@Tags(['golden'])
library;

import 'dart:typed_data';

import 'package:material_ui/material_ui.dart' show Size;
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/backend.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/warning_banner.dart';

import 'golden_fonts.dart';

/// Screenshots of the red warning (issue #40): the host window with the
/// warning above the host strip, and the session window while it runs, in both
/// themes. The golden images live in docs/screens/qr4 and are regenerated with
/// --update-goldens.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

FakeBackend seeded({required String theme}) => FakeBackend(
  machine: MachineInfo(
    deviceId: 'fake-machine-device-id',
    fingerprint: 'FAKE01',
    displayName: 'Road laptop',
    incomingEnabled: false,
    theme: theme,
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

/// The stranger the warning names: a refused visitor from outside the network.
WarningInfo stranger() => WarningInfo(
  // 2:13 p.m. in the time zone of whoever runs the test, so the picture is the
  // same everywhere.
  time: BigInt.from(
      DateTime(2023, 11, 14, 14, 13, 20).millisecondsSinceEpoch ~/ 1000),
  who: 'Unknown device',
  address: '203.0.113.9:51234',
  place: 'approximately Dublin, Ireland',
  reason: 'somebody is already connected',
  known: false,
  mesh: false,
  more: 2,
);

/// A solid-colour frame, large enough to read in a screenshot, packed as
/// the session delivers it: top-down BGRA, opaque.
SessionFrame solidFrame(int width, int height, int r, int g, int b) {
  final bytes = Uint8List(width * height * 4);
  for (var i = 0; i < bytes.length; i += 4) {
    bytes[i] = b;
    bytes[i + 1] = g;
    bytes[i + 2] = r;
    bytes[i + 3] = 0xFF;
  }
  return SessionFrame(seq: 1, width: width, height: height, bgra: bytes);
}

void main() {
  // The real fonts the goldens must show (task rd45b); without this every
  // glyph is an Ahem box.
  setUpAll(loadGoldenFonts);

  for (final theme in ['light', 'dark']) {
    testWidgets('qr4 host window with the red warning ($theme)', (tester) async {
      tester.view.physicalSize = const Size(1080, 720);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final backend = seeded(theme: theme);
      backend.daemonUi = UiState(
        connected: true,
        strip: StripInfo(name: 'Studio PC', scope: ['view', 'control']),
        warning: stranger(),
      );
      final controller = Controller(backend: backend, clock: () => now)..refresh();
      await tester.pumpWidget(RhYdeskApp(controller: controller));
      await tester.pumpAndSettle();

      expect(find.text('Someone else is trying to connect'), findsOneWidget);
      expect(find.text('203.0.113.9:51234'), findsOneWidget);
      expect(tester.getTopLeft(find.byType(WarningBanner)), Offset.zero,
          reason: 'the warning is at the top of the window');
      expect(find.text('Being viewed by Studio PC (view, control)'), findsOneWidget);

      await expectLater(
        find.byType(RhYdeskApp),
        matchesGoldenFile('../../docs/screens/qr4/qr4-host-$theme.png'),
      );
    });

    testWidgets('qr4 session window with the warning raised ($theme)',
        (tester) async {
      tester.view.physicalSize = const Size(1080, 720);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final backend = seeded(theme: theme);
      final controller = Controller(backend: backend, clock: () => now)..refresh();
      await tester.pumpWidget(RhYdeskApp(controller: controller));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Connect').first);
      await tester.pump(const Duration(milliseconds: 300));
      await tester.pump();

      backend.session = SessionState(
        phase: 'viewing',
        alias: 'Studio PC',
        deviceId: 'studio',
        route: '192.168.1.20:21001',
        granted: ['view', 'control'],
        control: true,
        clipboard: false,
        warning: stranger(),
      );
      backend.frames.add(solidFrame(1280, 800, 70, 130, 180));
      // The warning arrives inside the running session (issue #40 step 5), on
      // the session's own state; the host's own banner stays quiet here.
      backend.daemonUi = UiState(connected: true);
      controller.refresh();
      await tester.pump();

      // The red banner is on top of the session window (qr4b step 7): the bold
      // title, the separate lines and the folded count are all there.
      expect(find.text('Someone else is trying to connect'), findsOneWidget);
      expect(find.text('Unknown device'), findsOneWidget);
      expect(find.text('203.0.113.9:51234'), findsOneWidget);
      expect(find.text('approximately Dublin, Ireland'), findsOneWidget);
      expect(find.text('somebody is already connected'), findsOneWidget);
      expect(find.text('and 2 more attempts'), findsOneWidget);
      expect(find.text('Dismiss'), findsOneWidget);

      // The pixel upload runs on the engine's IO thread, outside the fake
      // clock: give the real event loop a turn so the frame paints.
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 50)));
      await tester.pump();

      await expectLater(
        find.byType(RhYdeskApp),
        matchesGoldenFile('../../docs/screens/qr4/qr4-session-$theme.png'),
      );

      await tester.tap(find.byTooltip('Disconnect'));
      await tester.pump();
      await tester.pumpAndSettle();
    });
  }
}