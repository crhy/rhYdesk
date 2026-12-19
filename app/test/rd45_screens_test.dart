// Task rd45: the before/after screenshot set. Every screen rhY asked to see
// (computers list, add/pair, session view with the top bar, settings) is
// rendered at the exact pixel sizes of the target machines, in both themes,
// with the app's own widget tree and the fake backend — the same mechanism
// docs/screens uses. The harness is skipped in ordinary runs (its output
// directory is build/, which is not committed); the capture passes run it:
//
//   flutter test --dart-define=RHYDESK_SHOTS=true \
//     --dart-define=RHYDESK_SHOT_DIR=../../build/rd45/before \
//     --update-goldens test/rd45_screens_test.dart
//
// The after pass points RHYDESK_SHOT_DIR at build/rd45/after.
@Tags(['golden'])
library;

import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/mobile_root.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';

import 'golden_fonts.dart';

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

String shotDir() {
  const fallback = '../../build/rd45/before';
  return const String.fromEnvironment(
    'RHYDESK_SHOT_DIR',
    defaultValue: fallback,
  );
}

/// The capture harness only runs when the capture pass asks for it
/// (--dart-define=RHYDESK_SHOTS=true); ordinary `flutter test` runs skip it
/// because its output directory is build/, which is not committed.
const bool shotsEnabled = bool.fromEnvironment('RHYDESK_SHOTS');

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
      platform: 'Windows',
      pinned: true,
      status: 'Online',
      routes: ['192.168.1.20:21001'],
      lastAuthenticatedSecs: nowSecs - 10,
    ),
    testRow(
      deviceId: 'annex',
      alias: 'Road annex',
      advertisedName: 'road-annex.local',
      platform: 'Linux',
      status: 'Unreachable',
      statusHint: 'No direct route from here.',
      lastAuthenticatedSecs: nowSecs - 7200,
    ),
    testRow(
      deviceId: 'work',
      alias: 'Work laptop',
      advertisedName: 'work.local',
      status: 'Checking',
    ),
  ],
);

Controller controllerFor(FakeBackend backend) =>
    Controller(backend: backend, clock: () => now)..refresh();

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

/// End the live session so the controller's poll timer stops and the test
/// leaves no pending timer behind (the controller comment: "it stops the
/// moment nothing is live, so tests leave no pending timer behind").
Future<void> endSession(WidgetTester tester, Controller controller) async {
  controller.disconnectSession();
  await tester.pump();
  await tester.pumpAndSettle();
}

Future<void> setView(WidgetTester tester, Size size) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
}

Future<void> shoot(WidgetTester tester, String name) async {
  await expectLater(
    find.byType(RhYdeskApp),
    matchesGoldenFile('${shotDir()}/$name.png'),
  );
}

/// The desktop session in the viewing phase with a frame on screen.
Future<Controller> desktopSession(
  WidgetTester tester,
  FakeBackend backend,
) async {
  final controller = controllerFor(backend);
  await tester.pumpWidget(RhYdeskApp(controller: controller));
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
  backend.frames.add(solidFrame(1280, 800, 24, 42, 66));
  controller.refresh();
  await tester.pump();
  // The BMP decode runs on the engine's codec thread, outside the fake clock.
  await tester.runAsync(
    () => Future<void>.delayed(const Duration(milliseconds: 50)),
  );
  await tester.pump();
  return controller;
}

void main() {
  // The real fonts the capture harness must show (task rd45b); without this
  // every glyph is an Ahem box and every icon an empty square.
  setUpAll(loadGoldenFonts);
  for (final size in [const Size(1366, 768), const Size(1920, 1080)]) {
    final tag = '${size.width.toInt()}x${size.height.toInt()}';
    for (final theme in ['light', 'dark']) {
      testWidgets('rd45 computers $theme $tag', skip: !shotsEnabled, (
        tester,
      ) async {
        await setView(tester, size);
        await tester.pumpWidget(
          RhYdeskApp(controller: controllerFor(seeded(theme: theme))),
        );
        await tester.pumpAndSettle();
        await shoot(tester, 'computers-$theme-$tag');
      });

      testWidgets('rd45 pair $theme $tag', skip: !shotsEnabled, (tester) async {
        await setView(tester, size);
        final controller = controllerFor(seeded(theme: theme));
        await tester.pumpWidget(RhYdeskApp(controller: controller));
        await tester.pumpAndSettle();
        // Ctrl+N is the app's Add computer shortcut (design 01).
        await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
        await tester.sendKeyDownEvent(LogicalKeyboardKey.keyN);
        await tester.sendKeyUpEvent(LogicalKeyboardKey.keyN);
        await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
        await tester.pumpAndSettle();
        expect(find.text('Add computer'), findsWidgets);
        await shoot(tester, 'pair-$theme-$tag');
      });

      testWidgets('rd45 session $theme $tag', skip: !shotsEnabled, (
        tester,
      ) async {
        await setView(tester, size);
        final controller = await desktopSession(tester, seeded(theme: theme));
        await shoot(tester, 'session-$theme-$tag');
        await endSession(tester, controller);
      });

      testWidgets('rd45 settings $theme $tag', skip: !shotsEnabled, (
        tester,
      ) async {
        await setView(tester, size);
        await tester.pumpWidget(
          RhYdeskApp(controller: controllerFor(seeded(theme: theme))),
        );
        await tester.pumpAndSettle();
        // The settings surfaces: the details column (this machine's startup
        // and notification switches) and the bottom strip (theme, incoming,
        // Show QR code).
        await shoot(tester, 'settings-$theme-$tag');
      });
    }
  }

  for (final theme in ['light', 'dark']) {
    testWidgets('rd45 phone computers $theme', skip: !shotsEnabled, (
      tester,
    ) async {
      await setView(tester, const Size(412, 915));
      await tester.pumpWidget(
        RhYdeskApp(
          controller: controllerFor(seeded(theme: theme)),
          mobile: true,
        ),
      );
      await tester.pumpAndSettle();
      // The remembered computers live on the bottom nav's Computers tab.
      await tester.tap(find.text('Computers'));
      await tester.pumpAndSettle();
      await shoot(tester, 'phone-computers-$theme');
    });

    testWidgets('rd45 phone pair $theme', skip: !shotsEnabled, (tester) async {
      await setView(tester, const Size(412, 915));
      final controller = controllerFor(seeded(theme: theme));
      await tester.pumpWidget(RhYdeskApp(controller: controller, mobile: true));
      await tester.pumpAndSettle();
      // The phone's add path: the manual invitation dialog over the home.
      showDialog<void>(
        context: tester.element(find.byType(MobileRoot)),
        builder: (_) => ManualImportDialog(controller: controller),
      );
      await tester.pumpAndSettle();
      expect(find.text('Enter 12 words'), findsWidgets);
      await shoot(tester, 'phone-pair-$theme');
    });

    testWidgets('rd45 phone session $theme', skip: !shotsEnabled, (
      tester,
    ) async {
      await setView(tester, const Size(412, 915));
      final backend = seeded(theme: theme);
      final controller = controllerFor(backend);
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
      backend.frames.add(solidFrame(1280, 800, 24, 42, 66));
      controller.refresh();
      await tester.pump();
      await tester.runAsync(
        () => Future<void>.delayed(const Duration(milliseconds: 50)),
      );
      await tester.pump();
      // The phone's bar hides again after 3 s of idle: reveal it for the shot
      // so the screenshot always shows the bar, whichever way the clock ran.
      final pullTab = find.byKey(const Key('session-pull-tab'));
      if (pullTab.evaluate().isNotEmpty) {
        await tester.tap(pullTab);
        await tester.pump();
      }
      await shoot(tester, 'phone-session-$theme');
      await endSession(tester, controller);
    });
  }
}
