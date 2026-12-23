import 'package:material_ui/material_ui.dart' show Size;
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/startup.dart';

/// Issue #7: the startup settings surface in the details column (width
/// >= 1360) carries the spec's helper texts: what the toggle does, and that
/// turning it off does not end the current session - the existing Stop
/// sharing control does.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

void main() {
  testWidgets('the startup switch explains itself and points to Stop sharing', (
    tester,
  ) async {
    tester.view.physicalSize = const Size(1400, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);

    final backend = FakeBackend(
      machine: MachineInfo(
        deviceId: 'fake-machine-device-id',
        fingerprint: 'FAKE01',
        displayName: 'Road laptop',
        incomingEnabled: false,
        theme: 'system',
        notifyConnected: true,
      ),
      startup: const StartupStatus(
        enabled: true,
        registered: true,
        mechanism: 'xdg-autostart',
      ),
    );
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    addTearDown(controller.dispose);
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();

    expect(find.text('Start at sign-in'), findsOneWidget);
    expect(
      find.text(
        'Run the host in the background after you sign in. Your '
        'incoming-connection and approval settings still apply.',
      ),
      findsOneWidget,
    );
    expect(
      find.text(
        'Turning this off does not end the current session; Stop sharing '
        'in the host strip ends it now.',
      ),
      findsOneWidget,
    );
    expect(find.textContaining('Requires you to sign in'), findsOneWidget);
  });
}
