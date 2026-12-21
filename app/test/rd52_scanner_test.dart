import 'dart:async';

import 'package:camera/camera.dart';
import 'package:camera_platform_interface/camera_platform_interface.dart'
    show
        CameraErrorEvent,
        CameraImageStreamOptions,
        CameraImageData,
        CameraInitializedEvent,
        CameraPlatform,
        DeviceOrientationChangedEvent,
        MediaSettings;
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/scanner_page.dart';

/// Task rd52 (issue #21, findings 4 and 5): the scanner's QR fires exactly
/// once per continuous detection, and the camera never leaks a controller —
/// a camera that initialized but was never claimed is disposed, retries are
/// serialized, and the camera is released in the background and taken up
/// again on resume.
///
/// The duplicate filter ([ScanGate]) is tested on its own, exactly as the
/// review reproduced it. The camera lifecycle is tested by driving the real
/// [CameraController] through [FakeCameraPlatform], which can fail at any
/// step and counts what was created and released. Nothing here sleeps: the
/// gate re-arms on frames, and the camera is driven through the platform.

/// The camera platform the scanner's lifecycle tests drive: one fake back
/// camera whose startup can fail at any step ([streamStartFails],
/// [gateInitialization]), and which counts how many cameras were created
/// and how many were released.
class FakeCameraPlatform extends CameraPlatform {
  /// When true, starting the image stream throws, as a camera that is busy
  /// or refused would (issue #21, finding 5).
  bool streamStartFails = false;

  /// When true, [initializeCamera] stays pending until
  /// [finishInitialization], so a test can hold a camera mid-start.
  bool gateInitialization = false;

  /// How many cameras the scanner asked to create: one per acquisition.
  int createCount = 0;

  /// How many cameras the platform released. A controller that initialized
  /// but never streamed must still be counted here — that is the leak
  /// finding 5 is about.
  int disposeCount = 0;

  final List<Completer<void>> _gates = <Completer<void>>[];
  final StreamController<CameraInitializedEvent> _initialized =
      StreamController<CameraInitializedEvent>.broadcast();
  final StreamController<CameraErrorEvent> _errors =
      StreamController<CameraErrorEvent>.broadcast();
  final StreamController<DeviceOrientationChangedEvent> _orientation =
      StreamController<DeviceOrientationChangedEvent>.broadcast();
  final StreamController<CameraImageData> _frames =
      StreamController<CameraImageData>.broadcast();

  /// Releases the held [initializeCamera] calls; those cameras then finish
  /// initializing.
  void finishInitialization() {
    for (final gate in List<Completer<void>>.of(_gates)) {
      gate.complete();
    }
    _gates.clear();
  }

  @override
  Future<List<CameraDescription>> availableCameras() async =>
      const <CameraDescription>[
        CameraDescription(
          name: 'Fake back camera',
          lensDirection: CameraLensDirection.back,
          sensorOrientation: 90,
        ),
      ];

  @override
  Future<int> createCameraWithSettings(
    CameraDescription cameraDescription,
    MediaSettings mediaSettings,
  ) async {
    createCount++;
    return 0;
  }

  @override
  Future<void> initializeCamera(
    int cameraId, {
    ImageFormatGroup imageFormatGroup = ImageFormatGroup.unknown,
  }) async {
    if (gateInitialization) {
      final gate = Completer<void>();
      _gates.add(gate);
      await gate.future;
    }
    _initialized.add(
      CameraInitializedEvent(
        cameraId,
        640,
        480,
        ExposureMode.auto,
        false,
        FocusMode.auto,
        false,
      ),
    );
  }

  @override
  Stream<CameraInitializedEvent> onCameraInitialized(int cameraId) =>
      _initialized.stream.where((event) => event.cameraId == cameraId);

  @override
  Stream<CameraErrorEvent> onCameraError(int cameraId) =>
      _errors.stream.where((event) => event.cameraId == cameraId);

  @override
  Stream<DeviceOrientationChangedEvent> onDeviceOrientationChanged() =>
      _orientation.stream;

  @override
  bool supportsImageStreaming() => true;

  @override
  Stream<CameraImageData> onStreamedFrameAvailable(
    int cameraId, {
    CameraImageStreamOptions? options,
  }) {
    if (streamStartFails) {
      throw PlatformException(
        code: 'streamStartFailed',
        message: 'the image stream could not start',
      );
    }
    return _frames.stream;
  }

  @override
  Widget buildPreview(int cameraId) => const Placeholder();

  @override
  Future<void> dispose(int cameraId) async {
    disposeCount++;
  }
}

/// Pumps the real [QrScanner] and puts its camera platform on [camera] for
/// the duration of the test.
Future<void> pumpScanner(
  WidgetTester tester,
  FakeCameraPlatform camera,
  List<String> scans,
) async {
  final previous = CameraPlatform.instance;
  CameraPlatform.instance = camera;
  addTearDown(() => CameraPlatform.instance = previous);
  await tester.pumpWidget(
    MaterialApp(
      home: QrScanner(
        onScan: scans.add,
        onManual: () {},
        onOpenSettings: () {},
        onClose: () {},
      ),
    ),
  );
}

void main() {
  group('the scanner fires once per continuous detection (issue #21, finding 4)', () {
    test('ten identical decodes fire exactly one callback', () {
      final gate = ScanGate();
      final emitted = <String>[];
      for (var i = 0; i < 10; i++) {
        final text = gate.feed('rd52-invitation');
        if (text != null) emitted.add(text);
      }
      expect(emitted, <String>['rd52-invitation']);
    });

    test('a code that leaves the view and comes back fires again', () {
      final gate = ScanGate();
      final emitted = <String>[];
      void feed(String? text) {
        final emit = gate.feed(text);
        if (emit != null) emitted.add(emit);
      }

      feed('code-a');
      feed('code-a');
      // The code leaves the view: sustained absence re-arms the gate.
      for (var i = 0; i < ScanGate.rearmAfterAbsentFrames; i++) {
        feed(null);
      }
      feed('code-a');
      expect(emitted, <String>['code-a', 'code-a']);
    });

    test('brief missed frames do not re-arm the gate', () {
      final gate = ScanGate();
      final emitted = <String>[];
      void feed(String? text) {
        final emit = gate.feed(text);
        if (emit != null) emitted.add(emit);
      }

      feed('code-a');
      // The code stays in view; a few frames simply do not decode.
      feed(null);
      feed(null);
      feed('code-a');
      feed(null);
      feed(null);
      feed(null);
      feed(null); // one short of sustained absence
      feed('code-a');
      expect(emitted, <String>['code-a']);
    });

    test('two different codes each fire', () {
      final gate = ScanGate();
      final emitted = <String>[];
      void feed(String? text) {
        final emit = gate.feed(text);
        if (emit != null) emitted.add(emit);
      }

      feed('code-a');
      feed('code-a');
      // A different code is a new detection and fires on its own.
      feed('code-b');
      feed('code-b');
      // So is the first one again, as a new detection.
      feed('code-a');
      expect(emitted, <String>['code-a', 'code-b', 'code-a']);
    });

    test('a rejected code that stays in view does not retrigger', () {
      // The consumer rejects the code — a bad invitation — but the code
      // stays in view: the old filter retriggered the error eight times;
      // the gate fires once per continuous detection.
      final gate = ScanGate();
      var callbacks = 0;
      for (var i = 0; i < 10; i++) {
        if (gate.feed('not-an-invitation') != null) callbacks++;
      }
      expect(callbacks, 1);
    });

    test('Retry re-arms the gate', () {
      final gate = ScanGate();
      final emitted = <String>[];
      void feed(String? text) {
        final emit = gate.feed(text);
        if (emit != null) emitted.add(emit);
      }

      feed('code-a');
      feed('code-a');
      gate.rearm();
      feed('code-a');
      expect(emitted, <String>['code-a', 'code-a']);
    });
  });

  group('the scanner never leaks a camera controller (issue #21, finding 5)', () {
    testWidgets(
      'a camera that initializes but fails to stream is disposed, and Retry starts it',
      (tester) async {
        final camera = FakeCameraPlatform()..streamStartFails = true;
        await pumpScanner(tester, camera, <String>[]);
        await tester.pumpAndSettle();

        // The stream never started: the recovery card is up.
        expect(find.text('Try again'), findsOneWidget);

        // The controller initialized but was never claimed: it must be
        // disposed exactly once, not leaked.
        expect(camera.disposeCount, 1);

        // A successful retry takes the camera up again.
        camera.streamStartFails = false;
        await tester.tap(find.text('Try again'));
        await tester.pumpAndSettle();

        expect(camera.createCount, 2);
        // The live camera is not disposed; only the failed one was.
        expect(camera.disposeCount, 1);
        expect(find.byType(CameraPreview), findsOneWidget);
        expect(find.text('Try again'), findsNothing);
      },
    );

    testWidgets('two Retry taps in a row start one camera', (tester) async {
      final camera = FakeCameraPlatform()..streamStartFails = true;
      await pumpScanner(tester, camera, <String>[]);
      await tester.pumpAndSettle();

      // The retry is held mid-initialization, so the second tap lands while
      // the first acquisition is still running.
      camera.streamStartFails = false;
      camera.gateInitialization = true;
      await tester.tap(find.text('Try again'));
      await tester.tap(find.text('Try again'));
      camera.finishInitialization();
      await tester.pumpAndSettle();

      // One acquisition for the failed start, one for the retry: the second
      // tap started no second camera.
      expect(camera.createCount, 2);
      expect(find.byType(CameraPreview), findsOneWidget);
    });

    testWidgets(
      'the camera is released in the background and taken up again on resume',
      (tester) async {
        final camera = FakeCameraPlatform();
        await pumpScanner(tester, camera, <String>[]);
        await tester.pumpAndSettle();
        expect(camera.createCount, 1);
        expect(find.byType(CameraPreview), findsOneWidget);

        // Background: the camera is released so the OS does not fight over
        // it while the app is away. The framework stops rendering frames
        // while backgrounded (the UI is not on screen), so what is observed
        // here is the release itself — the controller is disposed exactly
        // once; the preview widget is rebuilt away when the app returns.
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.paused,
        );
        await tester.pump();
        expect(camera.disposeCount, 1);

        // Resume: the scanner takes the camera up again.
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.resumed,
        );
        await tester.pumpAndSettle();
        expect(camera.createCount, 2);
        // The reacquired camera is live; only the released one was disposed.
        expect(camera.disposeCount, 1);
        expect(find.byType(CameraPreview), findsOneWidget);
      },
    );

    testWidgets(
      'a resume while the camera is starting starts no second camera',
      (tester) async {
        final camera = FakeCameraPlatform()..gateInitialization = true;
        await pumpScanner(tester, camera, <String>[]);
        await tester.pumpAndSettle();
        expect(camera.createCount, 1);

        // The app goes away and comes back while the camera is still coming
        // up: the acquisition already running is the only one.
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.paused,
        );
        await tester.pump();
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.resumed,
        );
        await tester.pumpAndSettle();
        expect(camera.createCount, 1);

        camera.finishInitialization();
        await tester.pumpAndSettle();
        expect(camera.createCount, 1);
        expect(find.byType(CameraPreview), findsOneWidget);
      },
    );
  });
}