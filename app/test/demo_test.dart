// Task rd45b regression: the demo's test-pattern frame must be a valid BMP.
// tinyFrame (fake_backend) and solidFrame (rd45 screens) both open their BMP
// with the 'BM' magic; testPatternFrame did not, so Image.memory decoded
// nothing and the live demo's video area stayed black. This test keeps the
// demo feed honest.
library;

import 'dart:ui' show instantiateImageCodec;

import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/demo.dart';

void main() {
  test('demo test-pattern frame is a decodable BMP (rd45b)', () async {
    final frame = testPatternFrame(7);
    expect(frame.bmp[0], 0x42, reason: "BMP magic 'B'");
    expect(frame.bmp[1], 0x4D, reason: "BMP magic 'M'");
    final codec = await instantiateImageCodec(frame.bmp);
    final decoded = await codec.getNextFrame();
    expect(decoded.image.width, 1280);
    expect(decoded.image.height, 800);
  });
}