import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/native/wallet.dart';

/// Task rd53 (issue #21, finding 7): the release viewer sampled the host
/// frame at most ten times a second - a 100 ms poll against a host that
/// captures at 30 fps - so the screen showed at most 10 fps and every frame
/// waited up to a tenth of a second to be picked up. The viewing poll is now
/// one display frame (16 ms), so a frame that arrives every 16 ms is shown
/// within one frame. The share, pairing, daemon and link status keep their
/// one-second cadence even while the frame poll runs fast, and the fast poll
/// stops the moment the session leaves Viewing (hidden or disconnected).
///
/// Like the review, this counts the frames the viewer takes from the
/// backend's queue: it measures the polling cadence, not end-to-end FPS.

const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

/// The fake backend plus call counters, so the test can tell the fast frame
/// poll from the slow status poll: [sessionStatusCalls] counts every poll
/// tick, [statusPollCalls] counts only the once-a-second share, pairing,
/// daemon and link reads.
class CountingBackend extends FakeBackend {
  CountingBackend({required super.machine, required super.computers});

  int sessionStatusCalls = 0;
  int statusPollCalls = 0;

  @override
  SessionState sessionStatus() {
    sessionStatusCalls++;
    return super.sessionStatus();
  }

  @override
  ShareState shareStatus() {
    statusPollCalls++;
    return super.shareStatus();
  }

  @override
  PairState pairStatus() {
    statusPollCalls++;
    return super.pairStatus();
  }

  @override
  UiState daemonUiState() {
    statusPollCalls++;
    return super.daemonUiState();
  }

  @override
  LinkState walletLinkStatus() {
    statusPollCalls++;
    return super.walletLinkStatus();
  }
}

CountingBackend seededBackend() => CountingBackend(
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

/// Open the app, press Connect and land on the Connecting card.
Future<Controller> openConnected(
  WidgetTester tester,
  CountingBackend backend,
) async {
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.tap(find.text('Connect').first);
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pump();
  return controller;
}

/// Leave Viewing through the toolbar's Disconnect and let the tree settle;
/// every test in this file ends here so no poll timer is left pending.
Future<void> endSession(WidgetTester tester) async {
  await tester.tap(find.byTooltip('Disconnect'));
  await tester.pump();
  await tester.pumpAndSettle();
}

void main() {
  testWidgets(
    'with a frame arriving every 16 ms the viewer shows at least 55 frames a second',
    (tester) async {
      final backend = seededBackend();
      await openConnected(tester, backend);

      backend.session = viewing();
      backend.frames.addAll(List.generate(120, (i) => tinyFrame(seq: i)));
      // The slow poll picks up the Viewing phase and the fast poll starts.
      await tester.pump(const Duration(seconds: 1));

      // One second of fake time in 62 display-frame steps: every tick the
      // viewer takes the newest frame, so the queue drains at the poll rate.
      final before = backend.frames.length;
      for (var i = 0; i < 62; i++) {
        await tester.pump(const Duration(milliseconds: 16));
      }
      final taken = before - backend.frames.length;

      // The release's 100 ms poll took about 10; a 16 ms poll takes about
      // 62. Fifty-five leaves room for one lost tick and still fails the
      // release cadence by a wide margin.
      expect(taken, greaterThanOrEqualTo(55));
      await endSession(tester);
    },
  );

  testWidgets(
    'status polling stays slow while the frame poll runs at 16 ms',
    (tester) async {
      final backend = seededBackend();
      await openConnected(tester, backend);

      backend.session = viewing();
      backend.frames.addAll(List.generate(120, (i) => tinyFrame(seq: i)));
      await tester.pump(const Duration(seconds: 1));
      backend.sessionStatusCalls = 0;
      backend.statusPollCalls = 0;

      for (var i = 0; i < 62; i++) {
        await tester.pump(const Duration(milliseconds: 16));
      }

      // The session state is polled every fast tick, but the share, pairing,
      // daemon and link states keep their one-second cadence: at most one
      // full poll's worth of calls (four) in this second. The release polled
      // all of them every 100 ms.
      expect(backend.sessionStatusCalls, greaterThanOrEqualTo(55));
      expect(backend.statusPollCalls, lessThanOrEqualTo(4));
      await endSession(tester);
    },
  );

  testWidgets('fast polling stops when the session disconnects', (tester) async {
    final backend = seededBackend();
    await openConnected(tester, backend);

    backend.session = viewing();
    backend.frames.addAll(List.generate(120, (i) => tinyFrame(seq: i)));
    await tester.pump(const Duration(seconds: 1));
    await tester.pump(const Duration(milliseconds: 16));

    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    // disconnectSession empties the queue; re-fill it to prove that nothing
    // is taken once the session is gone.
    backend.frames.addAll(List.generate(20, (i) => tinyFrame(seq: 1000 + i)));

    await tester.pump(const Duration(seconds: 2));
    expect(backend.frames.length, 20);
    await tester.pumpAndSettle();
  });

  testWidgets(
    'fast polling stops when the session ends and the viewer is hidden',
    (tester) async {
      final backend = seededBackend();
      await openConnected(tester, backend);

      backend.session = viewing();
      backend.frames.addAll(List.generate(120, (i) => tinyFrame(seq: i)));
      await tester.pump(const Duration(seconds: 1));
      await tester.pump(const Duration(milliseconds: 16));

      // The host ends the session: the frame area is hidden and the ended
      // card shows. The fast poll sees the phase leave Viewing and stops.
      backend.session = const SessionState(
        phase: 'failed',
        error: 'the host ended the session',
        granted: [],
        control: false,
        clipboard: false,
      );
      // Drop whatever is still queued and re-fill: nothing may be taken.
      backend.frames
        ..clear()
        ..addAll(List.generate(20, (i) => tinyFrame(seq: 1000 + i)));

      await tester.pump(const Duration(seconds: 2));
      expect(backend.frames.length, 20);

      await tester.tap(find.text('Close'));
      await tester.pump();
      await tester.pumpAndSettle();
    },
  );
}