import 'dart:math';
import 'dart:typed_data';

import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:camera/camera.dart' show ResolutionPreset;
import 'package:rhydesk/src/qr_plane_decoder.dart';
import 'package:rhydesk/src/scanner_page.dart' show kScannerResolution;

import 'qr_plane_decode_test.dart' show renderQrLuminance, liveShareQr;

/// Issue #19: the phone never read the host's QR. A frame like a phone camera
/// takes of a laptop screen at a normal distance: the QR is [fraction] of the
/// frame height, area-downsampled, low in contrast (screen glare), defocused
/// by a 3x3 blur, noisy, and its rows padded past the width.
({Uint8List frame, int width, int height, int stride}) phoneFrame(
    ({Uint8List pixels, int width, int height}) src,
    int fw, int fh, double fraction, Random noise, {bool invert = false}) {
  final side = (fh * fraction).round();
  final stride = fw + 32;
  final out = Uint8List(stride * fh);
  final x0 = (fw - side) ~/ 2, y0 = (fh - side) ~/ 2;
  final scale = src.width / side;
  final lum = Float64List(fw * fh)..fillRange(0, fw * fh, 70);
  for (var y = 0; y < side; y++) {
    for (var x = 0; x < side; x++) {
      var acc = 0.0, n = 0;
      final sx0 = (x * scale).floor(), sy0 = (y * scale).floor();
      final sx1 = max(sx0 + 1, ((x + 1) * scale).floor()), sy1 = max(sy0 + 1, ((y + 1) * scale).floor());
      for (var sy = sy0; sy < sy1 && sy < src.height; sy++) {
        for (var sx = sx0; sx < sx1 && sx < src.width; sx++) { acc += src.pixels[sy * src.width + sx]; n++; }
      }
      var v = acc / max(n, 1);
      if (invert) v = 255 - v;
      lum[(y0 + y) * fw + x0 + x] = 35 + v * 0.65; // screen glare: low contrast
    }
  }
  for (var y = 0; y < fh; y++) {
    for (var x = 0; x < fw; x++) {
      var acc = 0.0, n = 0; // 3x3 defocus
      for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
          final yy = y + dy, xx = x + dx;
          if (yy >= 0 && yy < fh && xx >= 0 && xx < fw) { acc += lum[yy * fw + xx]; n++; }
        }
      }
      out[y * stride + x] = (acc / n + noise.nextInt(25) - 12).round().clamp(0, 255);
    }
  }
  return (frame: out, width: fw, height: fh, stride: stride);
}

void main() {
  void useUnitDpr(WidgetTester tester) {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(900, 900);
    addTearDown(tester.view.resetPhysicalSize);
  }

  test('the scanner asks the camera for 1920x1080, not 720x480', () {
    // Task rq1 step 4: at ResolutionPreset.medium the share QR only decoded
    // at 70 % of the frame height; the read table measured the long mesh code
    // reading at 0.2-0.3 of a 1080p frame and surviving tilt and glare that
    // 720p could not.
    expect(kScannerResolution, ResolutionPreset.veryHigh);
  });

  testWidgets('a phone-distance frame of the share QR decodes at 1280x720',
      (tester) async {
    useUnitDpr(tester);
    final source = await renderQrLuminance(tester, liveShareQr);
    for (final fraction in <double>[0.3, 0.4, 0.5, 0.7]) {
      final shot = phoneFrame(source, 1280, 720, fraction, Random(1));
      expect(decodeQrFromPlane(shot.frame, shot.width, shot.height, shot.stride),
          liveShareQr, reason: 'QR at $fraction of the frame height');
    }
  });

  testWidgets('the dark-mode (inverted) share QR decodes too', (tester) async {
    useUnitDpr(tester);
    final source = await renderQrLuminance(tester, liveShareQr);
    for (final fraction in <double>[0.3, 0.5, 0.7]) {
      final shot = phoneFrame(source, 1280, 720, fraction, Random(2), invert: true);
      expect(decodeQrFromPlane(shot.frame, shot.width, shot.height, shot.stride),
          liveShareQr, reason: 'inverted QR at $fraction of the frame height');
    }
  });
}
