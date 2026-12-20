import 'dart:async';

import 'package:camera/camera.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/scanner_page.dart';

class _Camera extends CameraController {
  _Camera({this.fail = false})
    : super(
        const CameraDescription(
          name: 'test',
          lensDirection: CameraLensDirection.back,
          sensorOrientation: 0,
        ),
        kScannerResolution,
        enableAudio: false,
      );

  final bool fail;
  int disposals = 0;
  bool initialized = false;

  @override
  Future<void> initialize() async {
    initialized = true;
  }

  @override
  Future<void> startImageStream(void Function(CameraImage) callback) async {
    if (!initialized) throw StateError("Camera not initialized");
    if (fail) throw CameraException('stream', 'Unavailable');
  }

  @override
  Future<void> dispose() async {
    disposals++;
    await super.dispose();
  }
}

Widget _scanner(Future<CameraController?> Function() create) => MaterialApp(
  home: Scaffold(
    body: QrScanner(
      createCamera: create,
      onScan: (_) {},
      onClose: () {},
      onManual: () {},
      onOpenSettings: () {},
    ),
  ),
);

void main() {
  testWidgets('background releases the preview and resume reopens once', (
    tester,
  ) async {
    final first = _Camera();
    final second = _Camera();
    final cameras = [first, second];
    await tester.pumpWidget(_scanner(() async => cameras.removeAt(0)));
    await tester.pumpAndSettle();
    expect(find.byType(CameraPreview), findsOneWidget);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    expect(first.disposals, 1);
    expect(find.byType(CameraPreview), findsNothing);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(second.initialized, isTrue);
    expect(find.byType(CameraPreview), findsOneWidget);
    expect(first.disposals, 1);
  });

  testWidgets('closing during acquisition disposes the late camera', (
    tester,
  ) async {
    final pending = Completer<CameraController?>();
    final camera = _Camera();
    await tester.pumpWidget(_scanner(() => pending.future));
    await tester.pump();
    await tester.pumpWidget(const SizedBox());
    pending.complete(camera);
    await tester.pump();
    expect(camera.initialized, isFalse);
    expect(camera.disposals, 1);
  });

  testWidgets('failed stream releases the camera before retry', (tester) async {
    final first = _Camera(fail: true);
    final second = _Camera();
    final cameras = [first, second];
    await tester.pumpWidget(_scanner(() async => cameras.removeAt(0)));
    await tester.pumpAndSettle();
    expect(first.disposals, 1);
    await tester.tap(find.text('Try again'));
    await tester.pumpAndSettle();
    expect(find.byType(CameraPreview), findsOneWidget);
    expect(second.disposals, 0);
    await tester.pumpWidget(const SizedBox());
    await tester.pumpAndSettle();
    expect(first.disposals, 1);
    expect(second.disposals, 1);
  });
}
