import 'package:material_ui/material_ui.dart';

/// The two themes of design 01: dark surfaces #0D1721/#172632 with #EDF5FC
/// text, light surfaces #EDF1F6/white with #142436 text, primary blue #075DA6
/// with white text, and thin blue separators. The system theme follows the
/// platform brightness; the manual override persists through the backend.
const Color kPrimary = Color(0xFF075DA6);

/// The dark theme's surface and text, reused for the inverted share QR (rhY:
/// in dark mode the QR is light modules on the dark surface).
const Color kDarkSurface = Color(0xFF0D1721);
const Color kDarkText = Color(0xFFEDF5FC);

/// The theme words the backend stores (design 01: persistent override).
abstract final class ThemeWords {
  /// Follow the system theme.
  static const String system = 'system';

  /// The light theme.
  static const String light = 'light';

  /// The dark theme.
  static const String dark = 'dark';
}

/// Build the app theme for one platform brightness.
ThemeData rhYdeskTheme(Brightness brightness) {
  final dark = brightness == Brightness.dark;
  final surface = Color(dark ? 0xFF0D1721 : 0xFFEDF1F6);
  final card = Color(dark ? 0xFF172632 : 0xFFFFFFFF);
  final text = Color(dark ? 0xFFEDF5FC : 0xFF142436);
  final muted = Color(dark ? 0xFFA9B8C6 : 0xFF54677A);
  return ThemeData(
    useMaterial3: true,
    brightness: brightness,
    colorScheme: ColorScheme.fromSeed(seedColor: kPrimary, brightness: brightness).copyWith(
      primary: kPrimary,
      onPrimary: Colors.white,
      surface: surface,
      onSurface: text,
    ),
    scaffoldBackgroundColor: surface,
    cardColor: card,
    dividerColor: kPrimary.withValues(alpha: 0.35),
    textTheme: ThemeData(brightness: brightness).textTheme.copyWith(
      bodyLarge: TextStyle(fontSize: 14, height: 1.4, color: text),
      bodyMedium: TextStyle(fontSize: 14, height: 1.4, color: text),
      bodySmall: TextStyle(fontSize: 12, height: 1.4, color: muted),
    ),
    visualDensity: VisualDensity.compact,
  );
}