import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// The name this machine gives itself (task rn1, repaired by task rz2b step
/// 8). A phone's hostname is "localhost" everywhere, so a phone takes the
/// name the owner gave it (Settings.Global device_name) and otherwise its
/// model; a computer keeps its hostname, with the plain fallback.
class DeviceName {
  DeviceName({Future<String?> Function()? read}) : _read = read ?? _readPhone;

  static const MethodChannel _channel = MethodChannel('rhydesk/storage');

  final Future<String?> Function() _read;

  /// The name for a fresh machine, or for one rhYdesk named "localhost".
  Future<String> machineName() async {
    if (defaultTargetPlatform == TargetPlatform.android) {
      try {
        final name = await _read();
        if (name != null && name.isNotEmpty) {
          return name;
        }
      } on PlatformException {
        // Android gave no name; the hostname fallback runs.
      } on MissingPluginException {
        // Not running on Android after all.
      }
    }
    try {
      final host = Platform.localHostname;
      if (host.isNotEmpty) {
        return host;
      }
    } on Object {
      // A platform without a hostname falls through to the plain name.
    }
    return 'this computer';
  }

  static Future<String?> _readPhone() =>
      _channel.invokeMethod<String>('deviceName');
}