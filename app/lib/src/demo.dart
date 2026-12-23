import 'dart:async';
import 'dart:io';
import 'dart:typed_data';

import 'backend.dart';
import 'controller.dart' show SessionPhase;
import 'fake_backend.dart';
import 'native/api.dart';
import 'native/session.dart';

/// Demo mode (task rd45b): the screenshot builds run the app's own widget
/// tree on a [FakeBackend] seeded with three computers and one live session
/// streaming a test pattern, so the real renders and the store screenshots
/// show the whole UI without a second machine. Enable with
/// `--dart-define=RHYDESK_DEMO=true` (the desktop bundle and the phone APK
/// alike); the theme the demo opens with comes from the RHYDESK_DEMO_THEME
/// environment variable (`light`, `dark` or unset for the system theme).
///
/// The demo holds no secrets and spawns nothing: it is the fake backend's
/// shapes with a host that approves on a timer, so the consent-waiting and
/// the viewing screens are both on camera.
Backend demoBackend() {
  final theme = Platform.environment['RHYDESK_DEMO_THEME'];
  final backend = DemoBackend(
    machine: MachineInfo(
      deviceId: 'demo-machine-device-id',
      fingerprint: 'DEMO01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: theme == 'light' || theme == 'dark' ? theme! : 'system',
      notifyConnected: true,
    ),
    computers: [
      testRow(
        deviceId: 'studio',
        alias: 'Studio PC',
        advertisedName: 'studio.local',
        platform: 'Linux',
        pinned: true,
        status: 'Online',
        routes: const ['192.168.1.20:21001'],
        lastAuthenticatedSecs:
            DateTime.now().millisecondsSinceEpoch ~/ 1000 - 10,
      ),
      testRow(
        deviceId: 'annex',
        alias: 'Road annex',
        advertisedName: 'road-annex.local',
        platform: 'Linux',
        status: 'Unreachable',
        statusHint: 'No direct route from here.',
        lastAuthenticatedSecs:
            DateTime.now().millisecondsSinceEpoch ~/ 1000 - 7200,
      ),
      testRow(
        deviceId: 'work',
        alias: 'Work laptop',
        advertisedName: 'work.local',
        status: 'Checking',
      ),
    ],
  );
  // The task's "active session showing a test pattern": the app opens on the
  // session screen with the pattern already streaming.
  backend.session = const SessionState(
    phase: SessionPhase.viewing,
    alias: 'Studio PC',
    deviceId: 'studio',
    route: '192.168.1.20:21001',
    granted: ['view', 'control'],
    control: true,
  );
  backend.startFrameFeed();
  return backend;
}

/// The fake backend with the demo's two extras: Connect walks the real flow
/// (waiting for the host's approval, then viewing), and the approval is
/// granted on a timer so a capture has the consent screen on camera first.
class DemoBackend extends FakeBackend {
  DemoBackend({
    super.machine,
    super.computers,
    super.startup,
    super.access,
    super.wallet,
    super.daemonRunning,
    super.share,
    super.pair,
    super.daemonUi,
    super.link,
    super.session,
    super.clock,
  });

  Timer? _frameFeed;
  int _seq = 0;

  /// How long the simulated host takes to approve a connection. Long enough
  /// for a screencap of the waiting screen; short enough to reach the session
  /// screen without hand-waiting.
  static const Duration approvalDelay = Duration(seconds: 8);

  /// Queue a test-pattern frame every 200 ms while a session is live; the
  /// controller polls at 10 Hz and holds the newest frame, so the gaps never
  /// blank the screen.
  void startFrameFeed() {
    _frameFeed ??= Timer.periodic(const Duration(milliseconds: 200), (_) {
      if (session.phase != SessionPhase.viewing) return;
      frames.add(testPatternFrame(++_seq));
    });
  }

  @override
  SessionState connectComputer(String name) {
    spawned.add(['connect', name]);
    // `this.` is required: the imported rust-bridge `listComputers()`
    // top-level function would otherwise shadow the inherited method.
    final row = this
        .listComputers()
        .where((computer) => computer.alias == name)
        .toList();
    final deviceId = row.isEmpty ? 'demo' : row.first.deviceId;
    final route = row.isEmpty || row.first.routes.isEmpty
        ? null
        : row.first.routes.first;
    session = SessionState(
      phase: SessionPhase.waitingForApproval,
      alias: name,
      deviceId: deviceId,
      route: route,
      granted: const [],
      control: false,
    );
    Timer(approvalDelay, () {
      if (session.phase != SessionPhase.waitingForApproval) return;
      session = SessionState(
        phase: SessionPhase.viewing,
        alias: name,
        deviceId: deviceId,
        route: route,
        granted: const ['view', 'control'],
        control: true,
      );
    });
    return session;
  }
}

/// A 1280x800 24-bit bottom-up BMP test pattern (task rd45b): seven colour
/// bars over a moving white block over a grey ramp. The block moves with
/// [seq], so a screenshot shows the pattern is a live video feed, not a
/// still. The wire carries BMP and `Image.memory` decodes it, exactly like
/// the real capture path.
FrameImage testPatternFrame(int seq) {
  const width = 1280;
  const height = 800;
  // Seven SMPTE-style bars over the top 600 px.
  const bars = <List<int>>[
    [192, 192, 192],
    [192, 192, 0],
    [0, 192, 192],
    [0, 192, 0],
    [192, 0, 192],
    [192, 0, 0],
    [0, 0, 192],
  ];
  final barWidth = width / bars.length;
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

  // The moving block's x, wrapped: 160 px wide across the middle strip.
  final blockX = (seq * 53) % (width - 160);
  for (var y = 0; y < height; y++) {
    // Bottom-up: BMP row 0 is the bottom of the image.
    final imageY = height - 1 - y;
    var rowStart = 54 + y * rowBytes;
    for (var x = 0; x < width; x++) {
      int r;
      int g;
      int b;
      if (imageY < 600) {
        final bar = bars[(x / barWidth).floor().clamp(0, bars.length - 1)];
        r = bar[0];
        g = bar[1];
        b = bar[2];
      } else if (imageY < 700) {
        // The motion strip: black with the white block.
        final inBlock = x >= blockX && x < blockX + 160;
        r = inBlock ? 255 : 12;
        g = inBlock ? 255 : 22;
        b = inBlock ? 255 : 38;
      } else {
        // The grey ramp: 16 steps across the width.
        final step = (x * 16 ~/ width).clamp(0, 15) * 17;
        r = g = b = step;
      }
      bytes[rowStart++] = b; // bottom-up, BGR order
      bytes[rowStart++] = g;
      bytes[rowStart++] = r;
    }
  }
  return FrameImage(seq: BigInt.from(seq), width: width, height: height, bmp: bytes);
}