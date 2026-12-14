import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'root_page.dart';
import 'theme.dart';

/// The app: the two themes of the design, the system window frame and the
/// persistent theme override (design 01). The theme word comes from the
/// backend; "system" follows the platform brightness.
class RhYdeskApp extends StatelessWidget {
  const RhYdeskApp({super.key, required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final theme = controller.machine?.theme ?? ThemeWords.system;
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
      home: RootPage(controller: controller),
    );
  }
}