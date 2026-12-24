import 'package:flutter/services.dart';

/// The phone's screen lock in front of the wallet (issue #39 step 4): the
/// wallet opens only after the phone's lock - biometrics or device
/// credential - accepts. A phone without a lock is told that passing on
/// needs one. Desktops have no gate.
abstract class ScreenLock {
  /// Whether the phone has a screen lock at all: `null` when the phone has
  /// no lock platform at all (a desktop), and the wallet carries no gate.
  Future<bool?> hasLock();

  /// Show the system prompt; true once it accepted.
  Future<bool> authenticate();
}

/// The Android implementation: BiometricPrompt with the device credential,
/// over the rhydesk/lock channel (MainActivity.kt). Off Android the channel
/// is absent and the wallet carries no gate.
class PlatformScreenLock implements ScreenLock {
  static const MethodChannel _channel = MethodChannel('rhydesk/lock');

  @override
  Future<bool?> hasLock() async {
    try {
      return await _channel.invokeMethod<bool>('hasLock') ?? false;
    } on MissingPluginException {
      // No lock platform: the wallet carries no gate.
      return null;
    }
  }

  @override
  Future<bool> authenticate() async {
    try {
      return await _channel.invokeMethod<bool>('authenticate') ?? false;
    } on MissingPluginException {
      return false;
    }
  }
}

/// The fake for tests: the lock state the test drives and the prompts it
/// counts.
class FakeScreenLock implements ScreenLock {
  FakeScreenLock({this.locked = true});

  /// Whether the phone has a screen lock.
  final bool locked;

  /// The prompts shown so far.
  int prompts = 0;

  @override
  Future<bool?> hasLock() async => locked;

  @override
  Future<bool> authenticate() async {
    prompts += 1;
    return true;
  }
}