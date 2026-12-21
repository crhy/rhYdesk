import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/widgets.dart';

import 'src/app.dart';
import 'src/controller.dart';
import 'src/ffi_backend.dart';

/// Desktop entry point: load the Rust bridge, then run the app. The bridge
/// library is built by scripts/build-app.sh and sits beside the executable.
Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final backend = FfiBackend();
  // The viewer log (task rd54): every uncaught error - in the zone, in the
  // framework or in the platform dispatcher - goes to the log file, so a
  // crash leaves evidence even when stderr is lost to the menu launch.
  void reportUncaught(Object error, StackTrace stack) {
    try {
      backend.viewerLog('uncaught error: $error\n$stack');
    } catch (_) {
      // The bridge itself is down: stderr is the only evidence left.
      stderr.writeln('uncaught error: $error\n$stack');
    }
  }

  FlutterError.onError = (FlutterErrorDetails details) {
    reportUncaught(details.exception, details.stack ?? StackTrace.empty);
  };
  ui.PlatformDispatcher.instance.onError = (error, stack) {
    reportUncaught(error, stack);
    return true;
  };
  await runZonedGuarded<Future<void>>(() async {
    await backend.init();
    // Start the log before anything else can fail: the panic hook, the
    // previous-run report and the watchdog all come up with it.
    backend.viewerInit();
    // The watchdog's heartbeat (task rd54): once a second while the UI
    // thread lives; the log reports the silence when it stops.
    Timer.periodic(
      const Duration(seconds: 1),
      (_) => backend.viewerHeartbeat(),
    );
    final controller = Controller(backend: backend)..refresh();
    runApp(RhYdeskApp(controller: controller));
  }, reportUncaught);
}