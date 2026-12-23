import 'package:flutter/services.dart';

/// Copy and paste between the phone and the host during one session (issue
/// #20). A phone app may read the clipboard only while it is in front, so the
/// controller asks here twice a second instead of being told.
///
/// Only a copy made during the session is sent: what the phone held before it
/// connected, or while sharing was off, stays on the phone, and so does text
/// Android marks as sensitive. Text from the host is never sent back.
class PhoneClipboard {
  PhoneClipboard({
    Future<String?> Function()? read,
    Future<void> Function(String text)? write,
    Future<bool> Function()? sensitive,
  }) : _read = read ?? _readPhone,
       _write = write ?? _writePhone,
       _sensitive = sensitive ?? _isSensitive;

  static const MethodChannel _channel = MethodChannel('rhydesk/clipboard');

  final Future<String?> Function() _read;
  final Future<void> Function(String text) _write;
  final Future<bool> Function() _sensitive;

  String? _known;
  bool _knowsPhone = false;
  bool _busy = false;

  /// Forget the phone's clipboard: the next look only takes note of it.
  void reset() {
    _known = null;
    _knowsPhone = false;
  }

  /// Put [fromHost] on the phone, or [send] what was copied on the phone.
  Future<void> exchange({
    required String? fromHost,
    required bool inFront,
    required void Function(String text) send,
  }) async {
    if (_busy) return;
    _busy = true;
    try {
      if (fromHost != null && fromHost.isNotEmpty) {
        _known = fromHost;
        _knowsPhone = true;
        await _write(fromHost);
        return;
      }
      if (!inFront) return;
      final text = await _read();
      if (text == null || text.isEmpty || text == _known) return;
      final first = !_knowsPhone;
      _known = text;
      _knowsPhone = true;
      if (first || await _sensitive()) return;
      send(text);
    } on PlatformException {
      // The clipboard is busy or refused; the next look tries again.
    } on MissingPluginException {
      // Without the sensitive check nothing is sent.
    } finally {
      _busy = false;
    }
  }

  static Future<String?> _readPhone() async =>
      (await Clipboard.getData(Clipboard.kTextPlain))?.text;

  static Future<void> _writePhone(String text) =>
      Clipboard.setData(ClipboardData(text: text));

  static Future<bool> _isSensitive() async =>
      await _channel.invokeMethod<bool>('isSensitive') ?? true;
}
