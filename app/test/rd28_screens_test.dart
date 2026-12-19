// Golden screenshots are rendered on Linux (release.yml checks them);
// other platforms draw text a few pixels differently, so the Windows
// workflow excludes this tag.
@Tags(['golden'])
library;

import 'dart:typed_data';

import 'package:material_ui/material_ui.dart' show Size;
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/session_overlay.dart';

import 'golden_fonts.dart';

/// The session bar's peer name, scoped to the overlay: the page behind it
/// carries the same name in its own computer card.
Finder barName(String name) => find.descendant(
  of: find.byType(SessionOverlay),
  matching: find.text(name),
);

/// Screenshots of the rd28 session screen on both platforms (task rd28):
/// the viewing screen with its toolbar on the desktop and the phone, and the
/// lost-route ended card with its actions on the phone. The golden images
/// live in docs/screens/rd28 and are regenerated with --update-goldens.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

FakeBackend seeded({required String displayName}) => FakeBackend(
  machine: MachineInfo(
    deviceId: 'fake-machine-device-id',
    fingerprint: 'FAKE01',
    displayName: displayName,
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

/// A solid-colour 24-bit bottom-up BMP frame, large enough to read in a
/// screenshot: the wire carries BMP, and `Image.memory` decodes it.
FrameImage solidFrame(int width, int height, int r, int g, int b) {
  final rowBytes = ((width * 3 + 3) ~/ 4) * 4;
  final size = 54 + rowBytes * height;
  final bytes = Uint8List(size);
  bytes[0] = 0x42; // 'B'
  bytes[1] = 0x4D; // 'M'
  void putU32(int offset, int value) {
    bytes[offset] = value & 0xff;
    bytes[offset + 1] = (value >> 8) & 0xff;
    bytes[offset + 2] = (value >> 16) & 0xff;
    bytes[offset + 3] = (value >> 24) & 0xff;
  }
  putU32(2, size); // file size
  putU32(10, 54); // pixel data offset
  putU32(14, 40); // DIB header size
  putU32(18, width);
  putU32(22, height);
  bytes[26] = 1; // planes
  bytes[28] = 24; // bits per pixel
  for (var i = 0; i < rowBytes * height; i += 3) {
    bytes[54 + i] = b; // bottom-up, BGR order
    bytes[54 + i + 1] = g;
    bytes[54 + i + 2] = r;
  }
  return FrameImage(seq: BigInt.one, width: width, height: height, bmp: bytes);
}

void main() {
  // The real fonts the goldens must show (task rd45b); without this every
  // glyph is an Ahem box.
  setUpAll(loadGoldenFonts);
  testWidgets('rd28 linux viewing screen', (tester) async {
    tester.view.physicalSize = const Size(1080, 720);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = seeded(displayName: 'Road laptop');
    final controller = Controller(backend: backend, clock: () => now)..refresh();
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Connect').first);
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pump();

    // Approved with control: the frame, the toolbar and the scopes are on.
    backend.session = const SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: ['view', 'control'],
      control: true,
    );
    backend.frames.add(solidFrame(1280, 800, 70, 130, 180));
    controller.refresh();
    await tester.pump();
    expect(barName('Studio PC'), findsOneWidget);

    // The BMP decode runs on the engine's codec thread, outside the fake
    // clock: give the real event loop a turn so the frame paints.
    await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 50)));
    await tester.pump();

    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rd28/rd28-linux-viewing.png'),
    );

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('rd28 android viewing screen', (tester) async {
    tester.view.physicalSize = const Size(412, 915);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = seeded(displayName: 'Pixel');
    final controller = Controller(backend: backend, clock: () => now)..refresh();
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Connect').first);
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pump();

    backend.session = const SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: ['view', 'control'],
      control: true,
    );
    backend.frames.add(solidFrame(1280, 800, 70, 130, 180));
    controller.refresh();
    await tester.pump();
    expect(barName('Studio PC'), findsOneWidget);

    // The BMP decode runs on the engine's codec thread, outside the fake
    // clock: give the real event loop a turn so the frame paints.
    await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 50)));
    await tester.pump();

    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rd28/rd28-android-viewing.png'),
    );

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('rd28 android ended card with the route actions', (tester) async {
    tester.view.physicalSize = const Size(412, 915);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = seeded(displayName: 'Pixel');
    final controller = Controller(backend: backend, clock: () => now)..refresh();
    await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Connect').first);
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pump();

    // The route died: the card names the reason and the ways forward.
    backend.session = const SessionState(
        phase: 'failed',
        error: 'invalid input: no route for Studio PC: pair it first',
        granted: [],
        control: false);
    controller.refresh();
    await tester.pump();
    expect(find.text('Ended: No direct route from here.'), findsOneWidget);
    expect(find.text('Update address'), findsOneWidget);
    expect(find.text('Exchange fresh QR'), findsOneWidget);

    await expectLater(
      find.byType(RhYdeskApp),
      matchesGoldenFile('../../docs/screens/rd28/rd28-android-ended.png'),
    );
  });
}