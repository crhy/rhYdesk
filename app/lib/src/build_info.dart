/// What the running app is (task rk4): the version from pubspec and the commit
/// the build was made from, passed in with --dart-define by the packaging
/// scripts (build-app.sh, package-linux.sh, package-windows.ps1, the APK
/// build). A dev run without the defines reports "dev" / "unknown", which is
/// what a checkout shows; the packaged builds always carry both.
const String rhYdeskVersion = String.fromEnvironment(
  'RHYDESK_VERSION',
  defaultValue: 'dev',
);
const String rhYdeskCommit = String.fromEnvironment(
  'RHYDESK_COMMIT',
  defaultValue: 'unknown',
);

/// One line naming the app build, shown in the bottom strip and the machine
/// details: "rhYdesk 0.1.0+2 (b7ca769)".
String buildLabel() => 'rhYdesk $rhYdeskVersion ($rhYdeskCommit)';