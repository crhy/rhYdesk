import 'dart:async';

import 'package:camera_platform_interface/camera_platform_interface.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/native/wallet.dart';
import 'package:rhydesk/src/scanner_page.dart';

import 'qr_plane_decode_test.dart' show Frame, renderQrLuminance;

/// The pairing flow from any tab (task rd50, issue #21): a join started from
/// the Computers tab or from the scanner must show the link flow on the Wallet
/// tab, the remembered computers must refresh when it lands, and a
/// changed-identity row must offer a confirmed Forget. The camera is stood in
/// for with [FakeQrCamera] so the scan path runs without a device.
const String invitationQr = 'RHYD1:fake-link';
const int nowSecs = 1700000000;
final DateTime now =
    DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo phoneMachine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Pixel',
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

Controller phone({FakeBackend? backend}) {
  final controller = Controller(
    backend: backend ?? FakeBackend(machine: phoneMachine()),
    clock: () => now,
  )..refresh();
  addTearDown(controller.dispose);
  return controller;
}

/// A [CameraPlatform] that stands in for the device camera: it reports a back
/// camera (unless [withCamera] is false, which lands the scanner on its
/// no-camera recovery card), initializes instantly, and streams [frame]
/// whenever [pushFrame] is called. The scanner decodes that frame through the
/// real pure-Dart path.
class FakeQrCamera extends CameraPlatform {
  FakeQrCamera(this._frame, {this.withCamera = true});

  final Frame? _frame;
  final bool withCamera;
  final StreamController<CameraImageData> _frames =
      StreamController<CameraImageData>.broadcast();
  int _nextCameraId = 0;

  /// Hand one rendered QR frame to whoever is streaming.
  void pushFrame() {
    final frame = _frame;
    if (frame == null) return;
    _frames.add(CameraImageData(
      format: CameraImageFormat(ImageFormatGroup.yuv420, raw: 35),
      planes: [
        CameraImagePlane(bytes: frame.pixels, bytesPerRow: frame.width),
      ],
      height: frame.height,
      width: frame.width,
    ));
  }

  @override
  Future<List<CameraDescription>> availableCameras() async => withCamera
      ? [
          CameraDescription(
            name: 'fake-back',
            lensDirection: CameraLensDirection.back,
            sensorOrientation: 90,
          ),
        ]
      : <CameraDescription>[];

  @override
  Future<int> createCamera(
    CameraDescription cameraDescription,
    ResolutionPreset? resolutionPreset, {
    bool enableAudio = false,
  }) async =>
      _nextCameraId++;

  @override
  Future<void> initializeCamera(
    int cameraId, {
    ImageFormatGroup imageFormatGroup = ImageFormatGroup.unknown,
  }) async {}

  @override
  Stream<CameraInitializedEvent> onCameraInitialized(int cameraId) {
    return Stream.value(CameraInitializedEvent(
      cameraId,
      640,
      480,
      ExposureMode.auto,
      false,
      FocusMode.auto,
      false,
    ));
  }

  @override
  Stream<CameraErrorEvent> onCameraError(int cameraId) {
    // Never emits: the controller's `.first` on it stays pending, which is
    // what we want (an empty stream would make `.first` throw).
    return StreamController<CameraErrorEvent>.broadcast().stream;
  }

  @override
  Stream<DeviceOrientationChangedEvent> onDeviceOrientationChanged() {
    return Stream.empty();
  }

  @override
  bool supportsImageStreaming() => true;

  @override
  Stream<CameraImageData> onStreamedFrameAvailable(
    int cameraId, {
    CameraImageStreamOptions? options,
  }) {
    return _frames.stream;
  }

  @override
  Widget buildPreview(int cameraId) => const SizedBox.shrink();

  @override
  Future<void> dispose(int cameraId) async {}
}

/// Install [FakeQrCamera] as the platform for this test and restore the real
/// one afterwards. [withCamera] false makes it report no camera, so the
/// scanner lands on its recovery card deterministically.
FakeQrCamera useFakeCamera(Frame? frame, {bool withCamera = true}) {
  final original = CameraPlatform.instance;
  final camera = FakeQrCamera(frame, withCamera: withCamera);
  CameraPlatform.instance = camera;
  addTearDown(() => CameraPlatform.instance = original);
  return camera;
}

/// Pump until the fake camera's preview is live (the scanner shows Close).
Future<void> bringScannerLive(WidgetTester tester) async {
  for (var i = 0; i < 40; i++) {
    await tester.pump();
    if (find.byTooltip('Close').evaluate().isNotEmpty) return;
  }
  fail('the fake camera never went live');
}

/// Pump until the scanner settles on its recovery card (the way into manual
/// entry), which is where it lands when the camera is unavailable.
Future<void> bringScannerToRecovery(WidgetTester tester) async {
  for (var i = 0; i < 40; i++) {
    await tester.pump();
    if (find.text('Enter 12 words').evaluate().isNotEmpty) return;
  }
  fail('the scanner never reached its recovery card');
}

/// Deliver one QR frame through the fake camera, past the scanner's 200 ms
/// decode throttle, and let the scan callback run.
Future<void> deliverScan(WidgetTester tester, FakeQrCamera camera) async {
  await tester.runAsync(
      () => Future<void>.delayed(const Duration(milliseconds: 210)));
  camera.pushFrame();
  await tester.pump();
  await tester.pump();
}

void main() {
  testWidgets('a camera scan from the Wallet tab shows the link flow',
      (tester) async {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);

    final frame = await renderQrLuminance(tester, invitationQr);
    final camera = useFakeCamera(frame);
    final backend = FakeBackend(machine: phoneMachine());
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text("Scan a computer's QR code"));
    await tester.pump();
    await bringScannerLive(tester);
    await deliverScan(tester, camera);

    // The join starts: the scanner closes and the waiting panel shows.
    expect(find.byType(QrScanner), findsNothing);
    expect(find.text('Connecting to Office PC'), findsOneWidget);
  });

  testWidgets(
      'a camera scan from the Computers tab runs the whole link flow and '
      'remembers the computer', (tester) async {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);

    final frame = await renderQrLuminance(tester, invitationQr);
    final camera = useFakeCamera(frame);
    final backend = FakeBackend(machine: phoneMachine());
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    // Start the pairing on the Computers tab (the empty list's scan button).
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    await tester.tap(find.text("Scan a computer's QR code"));
    await tester.pump();
    await bringScannerLive(tester);
    await deliverScan(tester, camera);

    // Wherever the join started, the scanner closes and the link flow takes
    // over on the Wallet tab (the shared transition, task rd50).
    expect(find.byType(QrScanner), findsNothing);
    expect(find.text('Connecting to Office PC'), findsOneWidget);

    // The computer claims the join: the flow moves to the comparison phrase.
    backend.link = const LinkState(
        phase: 'phrase',
        phrase: 'ABCD1234',
        hostName: 'Office PC',
        triedAddresses: []);
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.text('Compare the code with Office PC'), findsOneWidget);
    expect(find.text('ABCD1234'), findsOneWidget);

    // The computer approves: the link goes live and the computer is saved.
    backend.link =
        const LinkState(phase: 'linked', hostName: 'Office PC', triedAddresses: []);
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.text('Office PC is connected'), findsOneWidget);
    expect(find.text('View and control Office PC'), findsOneWidget);

    // The remembered computers refreshed when the link landed: the Computers
    // tab now lists it, ready to connect.
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    expect(find.text('Office PC'), findsOneWidget);
    expect(find.text('Connect'), findsOneWidget);
  });

  testWidgets(
      'manual entry from the scanner starts the link flow on the Wallet tab',
      (tester) async {
    final backend = FakeBackend(machine: phoneMachine());
    // No camera: the scanner lands on its recovery card, where the manual way
    // in lives. This is deterministic (no platform-channel error timing).
    useFakeCamera(null, withCamera: false);
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    // Start from the Computers tab: the scanner is the only way in from here.
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    await tester.tap(find.text("Scan a computer's QR code"));
    await tester.pump();
    await bringScannerToRecovery(tester);

    await tester.tap(find.text('Enter 12 words'));
    await tester.pumpAndSettle();
    await tester.enterText(
        find.widgetWithText(TextField, 'Invitation'), invitationQr);
    await tester.tap(find.text('Connect'));
    await tester.pump();
    await tester.pump();

    // The join starts: the dialog and the scanner close and the flow takes
    // over on the Wallet tab, the same transition the camera uses.
    expect(find.byType(QrScanner), findsNothing);
    expect(find.text('Connecting to Office PC'), findsOneWidget);
  });

  testWidgets('cancelling the link returns the Wallet tab to the scan buttons',
      (tester) async {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);

    final frame = await renderQrLuminance(tester, invitationQr);
    final camera = useFakeCamera(frame);
    final backend = FakeBackend(machine: phoneMachine());
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text("Scan a computer's QR code"));
    await tester.pump();
    await bringScannerLive(tester);
    await deliverScan(tester, camera);
    expect(find.text('Connecting to Office PC'), findsOneWidget);

    // Cancel ends the run: the state goes idle and the scan buttons return.
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.text('Connecting to Office PC'), findsNothing);
    expect(find.text("Scan a computer's QR code"), findsOneWidget);
    expect(find.text('Enter 12 words'), findsOneWidget);
  });

  testWidgets('a denied link offers the ways forward and a retry',
      (tester) async {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);

    final frame = await renderQrLuminance(tester, invitationQr);
    final camera = useFakeCamera(frame);
    final backend = FakeBackend(machine: phoneMachine());
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    await tester.tap(find.text("Scan a computer's QR code"));
    await tester.pump();
    await bringScannerLive(tester);
    await deliverScan(tester, camera);
    expect(find.text('Connecting to Office PC'), findsOneWidget);

    // The computer refuses: the run fails with the plain-language reason.
    backend.link = const LinkState(
        phase: 'failed',
        error: 'the computer refused the link',
        hostName: 'Office PC',
        triedAddresses: []);
    await tester.pump(const Duration(seconds: 1));
    await tester.pump();
    expect(find.text('The connection did not go through'), findsOneWidget);
    // Task rq1 step 7: the raw reason sits behind "Expert".
    await tester.tap(find.text('Expert'));
    await tester.pumpAndSettle();
    expect(find.textContaining('the computer refused the link'), findsOneWidget);
    expect(find.text('Scan again'), findsOneWidget);

    // "Scan again" reopens the camera for a fresh attempt.
    await tester.tap(find.text('Scan again'));
    await tester.pump();
    expect(find.byType(QrScanner), findsOneWidget);
  });

  testWidgets('Exchange fresh QR pairs again from the ended session card',
      (tester) async {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);

    final frame = await renderQrLuminance(tester, invitationQr);
    final camera = useFakeCamera(frame);
    final backend = FakeBackend(
      machine: phoneMachine(),
      computers: [
        testRow(
          deviceId: 'studio',
          alias: 'Studio PC',
          advertisedName: 'studio.local',
          status: 'Online',
          routes: ['192.168.1.20:21001'],
        ),
      ],
    );
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();

    // Open a session, then lose its route so the ended card offers a fresh QR.
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Connect'));
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pump();
    backend.session = const SessionState(
      phase: 'failed',
      error: 'invalid input: no route for Studio PC: pair it first',
      granted: [],
      control: false,
      clipboard: false,
    );
    await tester.pump(const Duration(seconds: 1));
    expect(find.text('Exchange fresh QR'), findsOneWidget);

    await tester.tap(find.text('Exchange fresh QR'));
    await tester.pump();
    expect(find.byType(QrScanner), findsOneWidget);

    // Pair again with the fresh code: the join starts on the Wallet tab.
    await bringScannerLive(tester);
    await deliverScan(tester, camera);
    expect(find.text('Connecting to Office PC'), findsOneWidget);
  });

  testWidgets(
      'a changed-identity row offers a confirmed Forget and the others '
      'survive', (tester) async {
    final backend = FakeBackend(
      machine: phoneMachine(),
      computers: [
        testRow(deviceId: 'annex', alias: 'Road annex', identityChanged: true),
        testRow(
          deviceId: 'studio',
          alias: 'Studio PC',
          advertisedName: 'studio.local',
          status: 'Online',
          routes: ['192.168.1.20:21001'],
        ),
      ],
    );
    // No camera: when the confirmed Forget opens the scanner to pair afresh,
    // it lands on its recovery card deterministically.
    useFakeCamera(null, withCamera: false);
    await tester.pumpWidget(
        RhYdeskApp(controller: phone(backend: backend), mobile: true));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Computers'));
    await tester.pumpAndSettle();

    // The changed row names the next action and has no Connect; the healthy
    // row keeps its Connect.
    expect(find.text('Road annex'), findsOneWidget);
    expect(find.text('Studio PC'), findsOneWidget);
    expect(find.text('Connect'), findsOneWidget);
    expect(
      find.textContaining('Remove it here and scan its QR code again'),
      findsOneWidget,
    );

    // The Forget action is confirmed and names the affected computer.
    await tester.tap(find.text('Forget'));
    await tester.pumpAndSettle();
    expect(find.text('Forget Road annex?'), findsOneWidget);

    // Cancelling keeps the row.
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.text('Road annex'), findsOneWidget);
    expect(find.text('Forget'), findsOneWidget);

    // Confirming forgets it and opens the scanner to pair afresh.
    await tester.tap(find.text('Forget'));
    await tester.pumpAndSettle();
    await tester.tap(find.widgetWithText(FilledButton, 'Forget'));
    await tester.pumpAndSettle();
    expect(find.byType(QrScanner), findsOneWidget);

    // Leaving the scanner shows the list behind it: the forgotten row is gone
    // and the other computer is untouched.
    await bringScannerToRecovery(tester);
    await tester.tap(find.text('Back'));
    await tester.pumpAndSettle();
    expect(find.text('Road annex'), findsNothing);
    expect(find.text('Studio PC'), findsOneWidget);
  });
}