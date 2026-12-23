import 'package:material_ui/material_ui.dart';

/// The two themes of design 01, with the site palette (rd45, from
/// website/style.css): dark = navy #060c18 surfaces with #0c1626 panels,
/// #eef5ff text, #98a9be muted and the electric-blue accent #79c4ff from
/// the logo gradient; light = paper #eef2f8 with white panels, navy #0c1626
/// text, #51617a muted and the deeper accent #126caa. Every text pair passes
/// WCAG AA - scripts/check-theme-contrast.py proves it against this file.
/// The system theme follows the platform brightness; the manual override
/// persists through the backend.

/// The dark theme's surface and text, reused for the inverted share QR (rhY:
/// in dark mode the QR is light modules on the dark surface).
const Color kDarkSurface = Color(0xFF060c18);
const Color kDarkText = Color(0xFFeef5ff);

/// The theme words the backend stores (design 01: persistent override).
abstract final class ThemeWords {
  /// Follow the system theme.
  static const String system = 'system';

  /// The light theme.
  static const String light = 'light';

  /// The dark theme.
  static const String dark = 'dark';
}

/// The app's own typeface (task rd45b): the bundled Roboto (OFL, declared in
/// pubspec.yaml), so every platform draws the glyphs the goldens and the real
/// screenshots show. The generic 'monospace' fields stay the system's.
const String kAppFontFamily = 'Roboto';

/// Build the app theme for one platform brightness.
ThemeData rhYdeskTheme(Brightness brightness) {
  final dark = brightness == Brightness.dark;
  final surface = Color(dark ? 0xFF060c18 : 0xFFeef2f8);
  final card = Color(dark ? 0xFF0c1626 : 0xFFFFFFFF);
  final text = Color(dark ? 0xFFeef5ff : 0xFF0c1626);
  final muted = Color(dark ? 0xFF98a9be : 0xFF51617a);
  final accent = Color(dark ? 0xFF79c4ff : 0xFF126caa);
  final onAccent = Color(dark ? 0xFF06121f : 0xFFFFFFFF);
  final hairline = Color(dark ? 0xFFFFFFFF : 0xFF0c1626)
      .withValues(alpha: dark ? 0.08 : 0.12);
  return ThemeData(
    useMaterial3: true,
    brightness: brightness,
    fontFamily: kAppFontFamily,
    colorScheme: ColorScheme.fromSeed(seedColor: accent, brightness: brightness)
        .copyWith(
          primary: accent,
          onPrimary: onAccent,
          surface: surface,
          onSurface: text,
        ),
    scaffoldBackgroundColor: surface,
    cardColor: card,
    dividerColor: hairline,
    textTheme: ThemeData(brightness: brightness).textTheme.copyWith(
      bodyLarge: TextStyle(fontSize: 14, height: 1.4, color: text),
      bodyMedium: TextStyle(fontSize: 14, height: 1.4, color: text),
      bodySmall: TextStyle(fontSize: 12, height: 1.4, color: muted),
    ),
    visualDensity: VisualDensity.compact,
  );
}
