import 'dart:convert';
import 'dart:math';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:qr_flutter/qr_flutter.dart';
import 'package:rhydesk/src/qr_plane_decoder.dart';
import 'package:rhydesk/src/theme.dart' show kDarkSurface, kDarkText;

/// Task rq1 step 1: measure how the share QR reads on a real phone. The codes
/// are drawn the way the app draws them, degraded the way life does (a remote
/// desktop window shrinks and enlarges them; JPEG, blur, a 15-degree tilt, the
/// dark theme, glare and half brightness), and fed through the shipped decoder
/// (zxing2 on the Y plane) as camera-like 720p and 1080p frames. The table:
/// the smallest on-screen size (fraction of the frame height) and the worst
/// condition that still reads, before and after the changes.
///
/// The four codes: the plain share (the real rd42 fixture), a protected
/// envelope, a mesh invite (the long one rhY saw), and a wallet bundle.
///
/// Run: flutter test app/test/qr_read_table_test.dart --reporter expanded
/// The table prints to the test log; it is pasted into the task notes.

/// The real host share QR (the rd42 fixture, same as qr_plane_decode_test).
const String plainShareQr =
    'RHYD1:AgE3Axstn6yz-skdz6fBD6wm0-A96O2Qvk0hNjlQgajAKQtv7qIphspWGhBz8B24k1TD-'
    'PbKb1OxPKl2vwUkPsSgye7PfpYwrxnxu15G3QPEUgAIcmQ0Mi1jYW0DBMCoWNpSCARkQAABUggG'
    '_XoRXKHgAAAAAAAAAAAAAVIIASwAAAAAAAAAAQMLzjTpYh5OioA5hueaIoYYIcQROD2gS'
    'o_JQcaWdGqdkCHTvwWMipMEr6LPlG8FoEfjhnzx5TpzOVO83ImCODqid-FLvkaCBlJXyhc'
    'IybmQAQ';

/// A rendered luminance image plus its geometry.
typedef Lum = ({Uint8List pixels, int width, int height});

/// How one code is drawn: the QR data (text or raw bytes as a latin1 string),
/// the drawn box in logical pixels, and whether the dark theme inverts it.
typedef Draw = ({String data, double box, bool dark, int moduleQuadruple});

Uint8List base64UrlDecode(String s) {
  final pad = (4 - s.length % 4) % 4;
  return base64Url.decode(s + '=' * pad);
}

String base64UrlEncode(List<int> bytes) {
  final out = base64Url.encode(bytes);
  final end = out.endsWith('=') ? out.length - out.lastIndexOf('=') : 0;
  return out.substring(0, out.length - end);
}

/// The plain share's signed payload bytes (canonical + signature).
Uint8List plainPayload() => base64UrlDecode(plainShareQr.substring(6));

/// The mesh invite text the app issued for rhY's Arizona test: the plain
/// payload stamped version 3 with the owner's login server and an 88-byte
/// headscale preauth key (the long code: 439 characters).
String meshShareText() {
  final payload = Uint8List.fromList(plainPayload());
  payload[0] = 3;
  final server = utf8.encode('https://arizona.example:443');
  final key = utf8.encode('tskey-auth-KcJv8n2qLpW4xR7tYbM3eD9sFgH1aZQ6uX5cV0bN4mJrT8wQ2vLpXkZnB7yHdF6gS3jM9cW4eR1tUvB8aN5xD0pLqZ');
  final mesh = BytesBuilder()
    ..add([(server.length >> 8) & 0xff, server.length & 0xff])
    ..add(server)
    ..add([(key.length >> 8) & 0xff, key.length & 0xff])
    ..add(key);
  final whole = BytesBuilder()
    ..add(payload)
    ..add(mesh.toBytes());
  return 'RHYD1:${base64UrlEncode(whole.toBytes())}';
}

/// The protected envelope text: version, mode, salt, nonce and the sealed
/// ciphertext (the plain payload plus the poly1305 tag), as the CLI prints it.
String protectedShareText() {
  final payload = plainPayload();
  final env = BytesBuilder()
    ..add([1, 2])
    ..add(List.filled(16, 0x5c))
    ..add(List.filled(24, 0xa3))
    ..add(payload)
    ..add(List.filled(16, 0x77));
  return 'RHYD1P:${base64UrlEncode(env.toBytes())}';
}

/// The wallet bundle text: the RHYDW1 prefix over a bundle of the size the
/// wallet sends (a desktop card plus hints, a few hundred bytes).
String walletLinkText() {
  final bundle = List<int>.generate(360, (i) => (i * 37 + 11) & 0xff);
  return 'RHYDW1:${base64UrlEncode(bundle)}';
}

/// Parse the canonical invitation layout up to the counter: name length,
/// hints, expiry. Returns the offset of the u64 counter and the offset just
/// past it (perms byte).
({int counterOff, int afterCounter}) parseInvite(Uint8List p) {
  var o = 82; // version, mode, id(16), pk(32), static(32)
  final nameLen = (p[o] << 8) | p[o + 1];
  o = 84 + nameLen;
  final hintCount = p[o];
  o++;
  for (var i = 0; i < hintCount; i++) {
    final kind = p[o];
    o += 1 + (kind == 4 ? 4 : 16) + 2; // type byte, address, port u16
  }
  o += 2; // expiry u16
  final counterOff = o;
  return (counterOff: counterOff, afterCounter: counterOff + 8);
}

/// The version-4 binary payload of [p]: version byte 4, the u64 issue counter
/// narrowed to u32 (four bytes saved), everything else byte-identical. The
/// signature covers the old bytes; the decoder only measures readability.
Uint8List binaryV4(Uint8List p) {
  final loc = parseInvite(p);
  final counter = p.sublist(loc.counterOff + 4, loc.counterOff + 8); // low u32
  final out = BytesBuilder()
    ..add(p.sublist(0, loc.counterOff)..[0] = 4)
    ..add(counter)
    ..add(p.sublist(loc.afterCounter, loc.afterCounter + 1 + 16)) // perms+secret
    ..add(p.sublist(p.length - 64)); // signature
  return out.toBytes();
}

/// The mesh invite as version-4 binary: the owner's login server and the
/// preauth key ride between the secret and the signature, as version 3 does.
Uint8List meshBinaryV4() {
  final payload = plainPayload();
  final loc = parseInvite(payload);
  final server = utf8.encode('https://arizona.example:443');
  final key = utf8.encode('tskey-auth-KcJv8n2qLpW4xR7tYbM3eD9sFgH1aZQ6uX5cV0bN4mJrT8wQ2vLpXkZnB7yHdF6gS3jM9cW4eR1tUvB8aN5xD0pLqZ');
  final mesh = BytesBuilder()
    ..add([(server.length >> 8) & 0xff, server.length & 0xff])
    ..add(server)
    ..add([(key.length >> 8) & 0xff, key.length & 0xff])
    ..add(key);
  // perms+secret come from the tail; the mesh section goes between secret
  // and signature.
  final out = BytesBuilder()
    ..add(payload.sublist(0, loc.counterOff)..[0] = 4)
    ..add(payload.sublist(loc.counterOff + 4, loc.counterOff + 8))
    ..add(payload.sublist(loc.afterCounter, loc.afterCounter + 1 + 16))
    ..add(mesh.toBytes())
    ..add(payload.sublist(payload.length - 64));
  return out.toBytes();
}

/// Render [data] the way the app draws it: [box] logical pixels, the module
/// grid inside a 4-module quiet zone when [moduleQuadruple] is set (the new
/// integer-pixel drawing), else the old fixed padding. Returns luminance.
Future<Lum> renderCode(WidgetTester tester, Draw draw) async {
  final key = GlobalKey();
  final qr = QrCode.fromData(
      data: draw.data, errorCorrectLevel: QrErrorCorrectLevel.M);
  final modulePx = draw.moduleQuadruple == 0
      ? 0
      : (draw.box / (qr.moduleCount + 8)).floor();
  final content = modulePx == 0 ? draw.box - 20 : modulePx * qr.moduleCount;
  final pad = modulePx == 0 ? 10.0 : modulePx * 4.0;
  await tester.pumpWidget(MaterialApp(
    home: Center(
      child: RepaintBoundary(
        key: key,
        child: SizedBox(
          width: draw.box,
          height: draw.box,
          child: QrImageView.withQr(
            qr: qr,
            size: content.toDouble(),
            padding: EdgeInsets.all(pad),
            errorCorrectionLevel: QrErrorCorrectLevel.M,
            backgroundColor: draw.dark ? kDarkSurface : Colors.white,
            eyeStyle: QrEyeStyle(
              eyeShape: QrEyeShape.square,
              color: draw.dark ? kDarkText : Colors.black,
            ),
            dataModuleStyle: QrDataModuleStyle(
              dataModuleShape: QrDataModuleShape.square,
              color: draw.dark ? kDarkText : Colors.black,
            ),
          ),
        ),
      ),
    ),
  ));
  await tester.pumpAndSettle();
  final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(key));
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

/// One camera-like frame: [src] area-sampled so the code fills [fraction] of
/// the frame height, centred on a dark backdrop, with sensor noise and rows
/// padded past the width (the layout a real camera plane arrives in).
({Uint8List frame, int width, int height, int stride}) cameraShot(
  Lum src,
  int fw,
  int fh,
  double fraction,
  Random noise, {
  bool glare = false,
  bool half = false,
}) {
  final side = (fh * fraction).round();
  final stride = fw + 32;
  final out = Uint8List(stride * fh);
  final x0 = (fw - side) ~/ 2, y0 = (fh - side) ~/ 2;
  final scale = src.width / side;
  for (var y = 0; y < side; y++) {
    for (var x = 0; x < side; x++) {
      var acc = 0.0, n = 0;
      final sx0 = (x * scale).floor(), sy0 = (y * scale).floor();
      final sx1 = max(sx0 + 1, ((x + 1) * scale).floor());
      final sy1 = max(sy0 + 1, ((y + 1) * scale).floor());
      for (var sy = sy0; sy < sy1 && sy < src.height; sy++) {
        for (var sx = sx0; sx < sx1 && sx < src.width; sx++) {
          acc += src.pixels[sy * src.width + sx];
          n++;
        }
      }
      var v = acc / max(n, 1);
      if (half) v *= 0.5;
      if (glare) v = 35 + v * 0.65;
      out[(y0 + y) * stride + x0 + x] = v.round().clamp(0, 255);
    }
  }
  for (var y = 0; y < fh; y++) {
    for (var x = 0; x < fw; x++) {
      final base = y * stride + x;
      out[base] = (out[base] + noise.nextInt(25) - 12).clamp(0, 255);
    }
  }
  return (frame: out, width: fw, height: fh, stride: stride);
}

/// JPEG-like damage: 8x8 blocks quantised to a coarse luminance ladder, the
/// way a compressed photo of a screen breaks flat areas into blocks.
Lum jpegDamage(Lum src) {
  final out = Uint8List(src.pixels.length);
  for (var by = 0; by < src.height; by += 8) {
    for (var bx = 0; bx < src.width; bx += 8) {
      var sum = 0;
      var n = 0;
      for (var y = by; y < min(by + 8, src.height); y++) {
        for (var x = bx; x < min(bx + 8, src.width); x++) {
          sum += src.pixels[y * src.width + x];
          n++;
        }
      }
      final level = ((sum / n) ~/ 16) * 16 + 8;
      for (var y = by; y < min(by + 8, src.height); y++) {
        for (var x = bx; x < min(bx + 8, src.width); x++) {
          out[y * src.width + x] = level.clamp(0, 255);
        }
      }
    }
  }
  return (pixels: out, width: src.width, height: src.height);
}

/// 3x3 defocus, the way a phone camera at a near screen blurs.
Lum blur3(Lum src) {
  final out = Uint8List(src.pixels.length);
  for (var y = 0; y < src.height; y++) {
    for (var x = 0; x < src.width; x++) {
      var acc = 0, n = 0;
      for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
          final yy = y + dy, xx = x + dx;
          if (yy >= 0 && yy < src.height && xx >= 0 && xx < src.width) {
            acc += src.pixels[yy * src.width + xx];
            n++;
          }
        }
      }
      out[y * src.width + x] = acc ~/ n;
    }
  }
  return (pixels: out, width: src.width, height: src.height);
}

/// Rotate [src] by [degrees] on a white backdrop, nearest-neighbour.
Lum rotate(Lum src, double degrees) {
  final radians = degrees * pi / 180;
  final cosA = cos(radians).abs();
  final sinA = sin(radians).abs();
  final width = (src.width * cosA + src.height * sinA).ceil();
  final height = (src.width * sinA + src.height * cosA).ceil();
  final out = Uint8List(width * height)..fillRange(0, width * height, 255);
  final cx = src.width / 2, cy = src.height / 2;
  final ox = width / 2, oy = height / 2;
  for (var y = 0; y < height; y++) {
    for (var x = 0; x < width; x++) {
      final dx = x - ox, dy = y - oy;
      final sx = (cx + dx * cosA + dy * sinA).round();
      final sy = (cy - dx * sinA + dy * cosA).round();
      if (sx >= 0 && sx < src.width && sy >= 0 && sy < src.height) {
        out[y * width + x] = src.pixels[sy * src.width + sx];
      }
    }
  }
  return (pixels: out, width: width, height: height);
}

/// The smallest fraction of the frame height that reads, or null when none of
/// the tried fractions reads. Fractions ascending; the first success wins.
Future<String?> smallestReading(
  WidgetTester tester,
  Draw draw,
  int fw,
  int fh,
  List<double> fractions,
  Random noise, {
  bool glare = false,
  bool half = false,
  bool blur = false,
  bool jpeg = false,
  double tilt = 0,
}) async {
  var src = await renderCode(tester, draw);
  if (jpeg) src = jpegDamage(src);
  if (blur) src = blur3(src);
  if (tilt != 0) src = rotate(src, tilt);
  for (final fraction in fractions) {
    final shot = cameraShot(src, fw, fh, fraction, noise,
        glare: glare, half: half);
    final text = decodeQrFromPlane(shot.frame, shot.width, shot.height, shot.stride);
    if (text != null) return '$fraction';
  }
  return null;
}

void main() {
  void useUnitDpr(WidgetTester tester) {
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetDevicePixelRatio);
    tester.view.physicalSize = const Size(2200, 2200);
    addTearDown(tester.view.resetPhysicalSize);
  }

  final codes = <String, String>{
    'plain': plainShareQr,
    'protected': protectedShareText(),
    'mesh': meshShareText(),
    'wallet': walletLinkText(),
  };

  testWidgets('rq1 read table - before (200 px text codes) and after (420 px)',
      (tester) async {
    useUnitDpr(tester);
    expect(plainShareQr.length, greaterThan(280));
    expect(meshShareText().length, greaterThan(440));
    // The "after" payload per code: plain and mesh become version-4 binary
    // (raw bytes, no prefix, u32 counter); protected and wallet keep their
    // text forms, only drawn bigger.
    final afterData = <String, String>{
      'plain': String.fromCharCodes(binaryV4(plainPayload())),
      'mesh': String.fromCharCodes(meshBinaryV4()),
      'protected': codes['protected']!,
      'wallet': codes['wallet']!,
    };
    final buffer = StringBuffer();
    buffer.writeln('code | condition | 720p | 1080p');
    for (final entry in codes.entries) {
      final name = entry.key;
      final text = entry.value;
      final before =
          (data: text, box: 200.0, dark: false, moduleQuadruple: 0);
      final darkDraw = (data: text, box: 200.0, dark: true, moduleQuadruple: 0);
      final after = (
        data: afterData[name]!,
        box: 420.0,
        dark: false,
        moduleQuadruple: 1,
      );
      final fractions = <double>[0.2, 0.3, 0.5];
      for (final spec in <String, Draw>{
        'before-clean': before,
        'before-dark': darkDraw,
        'before-jpeg': before,
        'before-blur': before,
        'before-tilt15': before,
        'before-glare': before,
        'before-half': before,
        'before-worst(glare+blur+jpeg+tilt)': before,
        'after-clean': after,
        'after-dark': (
          data: after.data,
          box: 420.0,
          dark: true,
          moduleQuadruple: 1,
        ),
        'after-jpeg': after,
        'after-blur': after,
        'after-tilt15': after,
        'after-glare': after,
        'after-half': after,
        'after-worst(glare+blur+jpeg+tilt)': after,
      }.entries) {
        final label = spec.key;
        final draw = spec.value;
        String? r720, r1080;
        r720 = await smallestReading(tester, draw, 1280, 720, fractions,
            Random(11),
            glare: label.contains('glare'),
            half: label.contains('half'),
            blur: label.contains('blur'),
            jpeg: label.contains('jpeg'),
            tilt: label.contains('tilt') ? 15 : 0);
        r1080 = await smallestReading(tester, draw, 1920, 1080, fractions,
            Random(12),
            glare: label.contains('glare'),
            half: label.contains('half'),
            blur: label.contains('blur'),
            jpeg: label.contains('jpeg'),
            tilt: label.contains('tilt') ? 15 : 0);
        buffer.writeln('$name | $label | ${r720 ?? 'none'} | ${r1080 ?? 'none'}');
      }
    }
    debugPrint(buffer.toString());
  });
}