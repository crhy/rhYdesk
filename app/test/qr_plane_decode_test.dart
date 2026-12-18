import 'dart:math';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';
import 'package:rhydesk/src/qr_plane_decoder.dart';

/// The FOSS QR decode path (task rd43): the camera plugin's Y plane through
/// the pure-Dart zxing2 decoder. The strict path is proven here against the
/// exact QR text `rhydesk share --name rd42-cam` printed during the Android
/// release task (rd42) — the same fixture as LIVE_SHARE_QR in
/// crates/rhydesk-invite/src/qr.rs, whose Rust unit test still passes. The
/// share is ephemeral and long expired; the fixture carries only the public
/// invitation material and a one-time secret that never worked again.
const String liveShareQr =
    'RHYD1:AgE3Axstn6yz-skdz6fBD6wm0-A96O2Qvk0hNjlQgajAKQtv7qIphspWGhBz8B24k1TD-'
    'PbKb1OxPKl2vwUkPsSgye7PfpYwrxnxu15G3QPEUgAIcmQ0Mi1jYW0DBMCoWNpSCARkQAABUggG'
    '_XoRXKHgAAAAAAAAAAAAAVIIASwAAAAAAAAAAQMLzjTpYh5OioA5hueaIoYYIcQROD2gS'
    'o_JQcaWdGqdkCHTvwWMipMEr6LPlG8FoEfjhnzx5TpzOVO83ImCODqid-FLvkaCBlJXyhc'
    'IybmQAQ';

/// A rendered frame: the pixels plus the plane geometry they were read with.
typedef Frame = ({Uint8List pixels, int width, int height});

/// Render [text] as the share QR and return its pixels as luminance bytes
/// (0-255), the way a camera's Y plane would carry them.
Future<Frame> renderQrLuminance(WidgetTester tester, String text) async {
  final key = GlobalKey();
  await tester.pumpWidget(MaterialApp(
    home: Center(
      child: RepaintBoundary(
        key: key,
        child: QrImageView(
          data: text,
          size: 600,
          padding: EdgeInsets.zero,
          errorCorrectionLevel: QrErrorCorrectLevel.M,
          backgroundColor: Colors.white,
          eyeStyle:
              const QrEyeStyle(eyeShape: QrEyeShape.square, color: Colors.black),
          dataModuleStyle: const QrDataModuleStyle(
              dataModuleShape: QrDataModuleShape.square, color: Colors.black),
        ),
      ),
    ),
  ));
  await tester.pumpAndSettle();
  final boundary =
      tester.renderObject<RenderRepaintBoundary>(find.byKey(key));
  final image = await tester.runAsync(() => boundary.toImage());
  if (image == null) fail('the QR boundary did not render');
  addTearDown(image.dispose);
  final data = await tester.runAsync(
    () => image.toByteData(format: ui.ImageByteFormat.rawRgba),
  );
  if (data == null) fail('the QR pixel data is missing');
  final out = Uint8List(image.width * image.height);
  for (var i = 0, p = 0; p < out.length; p++, i += 4) {
    final r = data.getUint8(i);
    final g = data.getUint8(i + 1);
    final b = data.getUint8(i + 2);
    out[p] = (r * 299 + g * 587 + b * 114) ~/ 1000;
  }
  return (pixels: out, width: image.width, height: image.height);
}

/// One camera-like frame of [source]: rotated a few degrees on a white
/// backdrop, sensor noise added, and every row padded to a stride wider than
/// the width — the layout a real camera plane arrives in. The noise is
/// seeded, so the frame is the same on every run.
({Uint8List frame, int width, int height, int stride}) cameraLikeFrame(
  Frame source, {
  required double degrees,
  required Random noise,
}) {
  final radians = degrees * pi / 180;
  final cosA = cos(radians).abs();
  final sinA = sin(radians).abs();
  final width = (source.width * cosA + source.height * sinA).ceil();
  final height = (source.width * sinA + source.height * cosA).ceil();
  final stride = width + 13;
  final frame = Uint8List(stride * height);
  final cx = source.width / 2;
  final cy = source.height / 2;
  final ox = width / 2;
  final oy = height / 2;
  for (var y = 0; y < height; y++) {
    for (var x = 0; x < width; x++) {
      // Inverse-rotate the output pixel back into the source frame.
      final dx = x - ox;
      final dy = y - oy;
      final sx = (cx + dx * cosA + dy * sinA).round();
      final sy = (cy - dx * sinA + dy * cosA).round();
      var value = 255; // the white backdrop around the tilted QR
      if (sx >= 0 && sx < source.width && sy >= 0 && sy < source.height) {
        value = source.pixels[sy * source.width + sx];
      }
      value += noise.nextInt(21) - 10; // sensor noise, +/- 10
      if (value < 0) value = 0;
      if (value > 255) value = 255;
      frame[y * stride + x] = value;
    }
  }
  return (frame: frame, width: width, height: height, stride: stride);
}

void main() {
  // One rendered pixel per logical pixel, so the frame geometry below is
  // exactly what the decoder sees.
  void useUnitDpr(WidgetTester tester) {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);
  }

  testWidgets('the decoder reads the exact host share QR from a clean plane',
      (tester) async {
    useUnitDpr(tester);
    final source = await renderQrLuminance(tester, liveShareQr);
    // A packed plane (stride == width): the strict decode path.
    final text =
        decodeQrFromPlane(source.pixels, source.width, source.height, source.width);
    expect(text, liveShareQr);
  });

  testWidgets('the decoder reads a camera-like noisy rotated frame of it',
      (tester) async {
    useUnitDpr(tester);
    final source = await renderQrLuminance(tester, liveShareQr);
    final noise = Random(42);
    for (final degrees in <double>[0, 7, 15]) {
      final shot =
          cameraLikeFrame(source, degrees: degrees, noise: noise);
      final text = decodeQrFromPlane(
          shot.frame, shot.width, shot.height, shot.stride);
      expect(text, liveShareQr, reason: 'rotation $degrees degrees');
    }
  });

  testWidgets('a frame without a QR decodes to nothing, not an error',
      (tester) async {
    useUnitDpr(tester);
    // The same camera-like treatment of an empty white frame: the scanner
    // simply keeps looking.
    final blank = (pixels: Uint8List(600 * 600)..fillRange(0, 600 * 600, 245),
        width: 600, height: 600);
    final noise = Random(7);
    final shot = cameraLikeFrame(blank, degrees: 7, noise: noise);
    expect(
      decodeQrFromPlane(shot.frame, shot.width, shot.height, shot.stride),
      isNull,
    );
  });
}