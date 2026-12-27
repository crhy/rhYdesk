import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/backend.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';

/// Issue #32: the viewer took one frame per 16 ms wall clock while Viewing.
/// That is not the display's refresh - a 60 Hz screen refreshes every 16.67 ms,
/// so the poll drifts and can miss a refresh, and a 120 Hz screen is fetched
/// at half rate. The viewer now paces its fetch to the display, counts frames
/// by sequence number, keeps one upload in flight and drops a frame that
/// arrives after a newer one. These tests drive deterministic sources at
/// 60 and 120 Hz through [Controller.viewerPacing] and check the pace, the
/// single upload, the stale drop, rotation, pause/resume and a static desktop.
///
/// Like rd53, this measures the viewer's own cadence, not end-to-end FPS: the
/// fake backend's queue is the host's frames.

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

FakeBackend seededBackend() => FakeBackend(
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

SessionState viewing() => SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: const ['view', 'control'],
      control: true,
      clipboard: false,
    );

/// A frame of [width]x[height] opaque pixels, numbered [seq].
SessionFrame frameAt(int seq, int width, int height) => SessionFrame(
      seq: seq,
      width: width,
      height: height,
      bgra: Uint8List.fromList(List<int>.filled(width * height * 4, 0xFF)),
    );

/// Open the app on a controller whose display refreshes at [rate] Hz.
Future<Controller> openAt(
  WidgetTester tester,
  FakeBackend backend,
  double rate,
) async {
  final controller =
      Controller(backend: backend, clock: () => now, refreshRate: () => rate)
        ..refresh();
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Connect').first);
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pump();
  return controller;
}

/// Put the session into Viewing and let the display-paced fetch start: the
/// slow poll picks the phase up on its once-a-second tick, and a timer created
/// during that elapse only fires on the next one.
Future<void> startViewing(WidgetTester tester) async {
  await tester.pump(const Duration(seconds: 1));
  await tester.pump(const Duration(milliseconds: 20));
}

/// Leave Viewing through the toolbar and let the tree settle, so no timer is
/// left pending when the test ends.
Future<void> endSession(WidgetTester tester) async {
  await tester.tap(find.byTooltip('Disconnect'));
  await tester.pump();
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('a 120 Hz display is fetched once per refresh, not every 16 ms',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 120);

    backend.session = viewing();
    backend.frames.addAll(List.generate(400, (i) => tinyFrame(seq: i + 1)));
    await startViewing(tester);
    final before = controller.viewerPacing.fetched;

    await tester.pump(const Duration(seconds: 1));
    final taken = controller.viewerPacing.fetched - before;

    // A 16 ms clock takes about 62 in this second; 120 Hz takes about 120.
    expect(taken, greaterThanOrEqualTo(100));
    await endSession(tester);
  });

  testWidgets('a 60 Hz display is fetched about sixty times a second',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 60);

    backend.session = viewing();
    backend.frames.addAll(List.generate(400, (i) => tinyFrame(seq: i + 1)));
    await startViewing(tester);
    final before = controller.viewerPacing.fetched;

    await tester.pump(const Duration(seconds: 1));
    final taken = controller.viewerPacing.fetched - before;

    // Sixty refreshes, and not the hundred and twenty a faster screen gives.
    expect(taken, greaterThanOrEqualTo(55));
    expect(taken, lessThan(75));
    await endSession(tester);
  });

  testWidgets('only one upload is in flight while the engine cannot keep up',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 60);

    backend.session = viewing();
    backend.frames.addAll(List.generate(200, (i) => tinyFrame(seq: i + 1)));
    // No runAsync: the first upload never completes, so the viewer must not
    // stack a second one behind it.
    await startViewing(tester);
    final pacing = controller.viewerPacing;

    expect(pacing.fetched, greaterThan(1));
    expect(pacing.uploadsStarted, 1);
    await endSession(tester);
  });

  testWidgets('a frame that arrives after a newer one is dropped, not shown',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 60);

    backend.session = viewing();
    backend.frames.add(frameAt(5, 1, 1));
    await startViewing(tester);
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 50)),
    );
    await tester.pump();
    expect(controller.viewerPacing.presented, 1);
    expect(controller.sessionPicture, isNotNull);

    // An older sequence number lands after the newer one: the screen keeps the
    // newer picture and the stale upload is released without being shown.
    backend.frames.add(frameAt(3, 1, 1));
    await tester.pump(const Duration(milliseconds: 50));
    expect(controller.viewerPacing.staleCallbacks, 1);
    expect(controller.viewerPacing.presented, 1);
    await endSession(tester);
  });

  testWidgets('a rotated frame replaces the picture at its new size',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 60);

    backend.session = viewing();
    backend.frames.add(frameAt(1, 2, 1));
    await startViewing(tester);
    // The first picture lands, so the next frame is free to be uploaded.
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 50)),
    );
    await tester.pump();
    expect(
      controller.sessionFrame,
      const FrameInfo(width: 2, height: 1),
    );

    backend.frames.add(frameAt(2, 1, 2));
    await tester.pump(const Duration(milliseconds: 50));
    expect(
      controller.sessionFrame,
      const FrameInfo(width: 1, height: 2),
      reason: 'the host rotated: the screen lays out on the new size',
    );
    await endSession(tester);
  });

  testWidgets('pausing stops the pace and resuming starts it again',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 60);

    backend.session = viewing();
    backend.frames.add(frameAt(1, 1, 1));
    await startViewing(tester);
    final refreshes = controller.viewerPacing.refreshes;
    expect(refreshes, greaterThan(0));

    // Leaving Viewing releases the picture and stops the fetch.
    controller.disconnectSession();
    await tester.pump();
    expect(controller.sessionPicture, isNull);
    await tester.pump(const Duration(seconds: 1));
    expect(
      controller.viewerPacing.refreshes,
      refreshes,
      reason: 'the pace stops with the session',
    );

    // Resuming on the same computer fetches and presents again.
    backend.session = viewing();
    backend.frames.add(frameAt(2, 1, 1));
    controller.refresh();
    await tester.pump(const Duration(seconds: 1));
    await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 50)),
    );
    await tester.pump();
    expect(controller.viewerPacing.presented, greaterThan(0));
    expect(controller.sessionPicture, isNotNull);
    await endSession(tester);
  });

  testWidgets('a static desktop uploads nothing and wakes only the slow poll',
      (tester) async {
    final backend = seededBackend();
    final controller = await openAt(tester, backend, 60);

    backend.session = viewing();
    // No frames: the host sends nothing because the screen is unchanged.
    await startViewing(tester);
    final pacing = controller.viewerPacing;

    expect(pacing.refreshes, greaterThan(0));
    expect(pacing.fetched, 0);
    expect(pacing.uploadsStarted, 0);
    expect(pacing.idleRefreshes, greaterThan(0));
    await endSession(tester);
  });
}