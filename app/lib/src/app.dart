import 'dart:io';

import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'mobile_root.dart';
import 'root_page.dart';
import 'theme.dart';

/// The app: the two themes of the design, the system window frame and the
/// persistent theme override (design 01). The theme word comes from the
/// backend; "system" follows the platform brightness. On Android the phone
/// home replaces the desktop window (task rd27, issue #3).
class RhYdeskApp extends StatelessWidget {
  const RhYdeskApp({super.key, required this.controller, this.mobile});

  final Controller controller;

  /// Force the phone home; null follows the platform (Android -> phone).
  final bool? mobile;

  @override
  Widget build(BuildContext context) {
    final theme = controller.machine?.theme ?? ThemeWords.system;
    final phone = mobile ?? Platform.isAndroid;
    return MaterialApp(
      title: 'rhYdesk',
      debugShowCheckedModeBanner: false,
      theme: rhYdeskTheme(Brightness.light),
      darkTheme: rhYdeskTheme(Brightness.dark),
      themeMode: switch (theme) {
        ThemeWords.light => ThemeMode.light,
        ThemeWords.dark => ThemeMode.dark,
        _ => ThemeMode.system,
      },
      home: phone ? MobileRoot(controller: controller) : RootPage(controller: controller),
    );
  }
}