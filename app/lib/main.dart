import 'package:flutter/widgets.dart';

import 'src/app.dart';
import 'src/controller.dart';
import 'src/ffi_backend.dart';

/// Desktop entry point: load the Rust bridge, then run the app. The bridge
/// library is built by scripts/build-app.sh and sits beside the executable.
Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final backend = FfiBackend();
  await backend.init();
  final controller = Controller(backend: backend)..refresh();
  runApp(RhYdeskApp(controller: controller));
}