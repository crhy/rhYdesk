import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

/// The real fonts the committed goldens must show (task rd45b).
///
/// The test harness draws every glyph with the Ahem test font (a black box
/// per character) and loads no icon font at all, which is why the first rd45
/// goldens were boxes and empty squares. The golden tests call [loadGoldenFonts]
/// in their setup, the way golden_toolkit's loadAppFonts does:
///
/// - the app's own Roboto, loaded from the bundle pubspec.yaml declares
///   (regular, medium and bold - the same faces the real app gets, so the
///   weight matching in the goldens is the weight matching on screen);
/// - the Material icon font from the Flutter SDK, the same file
///   `uses-material-design: true` bundles into a real app;
/// - DejaVu Sans Mono from the bundle, registered under the generic
///   'monospace' family the app's words and phrases use - the desktop
///   system's monospace default, so the goldens draw those fields the way
///   the installed app does.
Future<void> loadGoldenFonts() async {
  final roboto = FontLoader('Roboto')
    ..addFont(rootBundle.load('assets/fonts/Roboto-Regular.ttf'))
    ..addFont(rootBundle.load('assets/fonts/Roboto-Medium.ttf'))
    ..addFont(rootBundle.load('assets/fonts/Roboto-Bold.ttf'));
  await roboto.load();
  final mono = FontLoader('monospace')
    ..addFont(rootBundle.load('assets/fonts/DejaVuSansMono.ttf'));
  await mono.load();

  final icons = await File(sdkMaterialIconsPath()).readAsBytes();
  final materialIcons = FontLoader('MaterialIcons')
    ..addFont(Future.value(ByteData.view(Uint8List.fromList(icons).buffer)));
  await materialIcons.load();
}

/// The Material icon font inside the Flutter SDK. The FLUTTER_ROOT
/// environment variable wins when the tool sets it; otherwise `flutter test`
/// runs inside the SDK's own flutter_tester binary, so the SDK root is a few
/// levels up from the executable.
String sdkMaterialIconsPath() {
  const relative = 'bin/cache/artifacts/material_fonts/MaterialIcons-Regular.otf';
  final candidates = <String>[];
  final root = Platform.environment['FLUTTER_ROOT'];
  if (root != null && root.isNotEmpty) candidates.add('$root/$relative');
  var dir = File(Platform.resolvedExecutable).parent;
  for (var i = 0; i < 8; i++) {
    candidates.add('${dir.path}/$relative');
    dir = dir.parent;
  }
  for (final candidate in candidates) {
    if (File(candidate).existsSync()) return candidate;
  }
  throw StateError(
    'MaterialIcons-Regular.otf not found from ${Platform.resolvedExecutable}; '
    'the goldens need the Flutter SDK (set FLUTTER_ROOT)',
  );
}