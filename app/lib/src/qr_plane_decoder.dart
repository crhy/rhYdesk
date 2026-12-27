import 'dart:typed_data';

import 'package:zxing2/qrcode.dart';

/// The FOSS QR decode path (task rd43, F-Droid): the camera plugin's Y
/// (luminance) plane, decoded in pure Dart by zxing2 — no Google Play
/// services, no MLKit, nothing proprietary in the chain.
///
/// The camera hands over planar YUV; plane 0 is the luminance. Its rows are
/// padded to [rowStride] bytes (the plane's `bytesPerRow`), which is wider
/// than the image width on some devices, so the source below indexes rows by
/// the stride rather than assuming a packed buffer.
String? decodeQrFromPlane(
  Uint8List yPlane,
  int width,
  int height,
  int rowStride,
) {
  if (width <= 0 || height <= 0 || rowStride < width) return null;
  if (yPlane.length < rowStride * (height - 1) + width) return null;
  // Zero-copy reinterpretation: the plane is read only through `& 0xFF`, so
  // the signedness of the view does not matter.
  final bytes = Int8List.view(
      yPlane.buffer, yPlane.offsetInBytes, yPlane.length);
  final source = _PlaneLuminanceSource(bytes, width, height, rowStride);
  // A frame that does not decode as-is is tried once more with the luminance
  // inverted (issue #19): the host's dark window used to show an inverted QR,
  // and phones in the wild still point at old screens.
  return _decode(source) ?? _decode(source.invert());
}

String? _decode(LuminanceSource source) {
  final bitmap = BinaryBitmap(HybridBinarizer(source));
  try {
    final result = QRCodeReader().decode(
      bitmap,
      hints: DecodeHints()
        ..put(DecodeHintType.possibleFormats, <BarcodeFormat>[
          BarcodeFormat.qrCode,
        ])
        // A phone frame is blurred, noisy and low in contrast; the share QR
        // is a dense version-11 grid (issue #19).
        ..put(DecodeHintType.tryHarder)
        // The payload is binary (the version-4 invite) or plain text; forcing
        // latin1 keeps every decoded byte as one code unit instead of letting
        // the charset guess mangle high bytes into UTF-8 or Shift_JIS.
        ..put(DecodeHintType.characterSet, 'ISO-8859-1'),
    );
    // The byte segments decode as latin1: every code unit is one payload byte,
    // so the app can pass the bytes on unchanged.
    return result.text.isEmpty ? null : result.text;
  } on ReaderException {
    // NotFoundException, ChecksumException, FormatReaderException: nothing
    // decodable in this frame. The caller simply tries the next one.
  } on Object {
    // zxing2's detector throws ArgumentError on a false finder pattern (a
    // noise corner that measures like a version-53 grid); a bad frame is
    // simply not decodable, never a crash of the scanner.
    return null;
  }
  return null;
}

/// A [LuminanceSource] over one padded camera plane. Values are the plane's
/// raw bytes (0-255 luminance); rows are read through the stride.
class _PlaneLuminanceSource extends LuminanceSource {
  _PlaneLuminanceSource(this._bytes, int width, int height, this._stride)
      : super(width, height);

  final Int8List _bytes;
  final int _stride;

  @override
  Int8List getRow(int y, Int8List? row) {
    if (y < 0 || y >= height) {
      throw ArgumentError('Requested row is outside the image: $y');
    }
    final out = (row != null && row.length >= width) ? row : Int8List(width);
    final offset = y * _stride;
    for (var x = 0; x < width; x++) {
      out[x] = _bytes[offset + x];
    }
    return out;
  }

  @override
  Int8List getMatrix() {
    // The contract allows a result longer than width * height (the packed
    // buffer when the stride equals the width); callers index it as
    // matrix[y * width + x], so a padded buffer is only returned when the
    // stride matches the width exactly.
    if (_stride == width) return _bytes;
    final packed = Int8List(width * height);
    for (var y = 0; y < height; y++) {
      final src = y * _stride;
      final dst = y * width;
      for (var x = 0; x < width; x++) {
        packed[dst + x] = _bytes[src + x];
      }
    }
    return packed;
  }
}