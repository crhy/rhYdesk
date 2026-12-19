import 'package:flutter/widgets.dart';

import 'src/app.dart';
import 'src/backend.dart';
import 'src/controller.dart';
import 'src/demo.dart';
import 'src/ffi_backend.dart';

/// Desktop entry point: load the Rust bridge, then run the app. The bridge
/// library is built by scripts/build-app.sh and sits beside the executable.
///
/// The screenshot builds (task rd45b) pass `--dart-define=RHYDESK_DEMO=true`
/// and run on the demo backend - three computers and a live session with a
/// test pattern - so the real renders and the store screenshots need no
/// second machine and no personal data. The shipped app never sees the flag.
Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final Backend backend;
  if (const bool.fromEnvironment('RHYDESK_DEMO')) {
    backend = demoBackend();
  } else {
    final ffi = FfiBackend();
    await ffi.init();
    backend = ffi;
  }
  final controller = Controller(backend: backend)..refresh();
  runApp(RhYdeskApp(controller: controller));
}