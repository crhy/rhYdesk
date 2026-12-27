import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/session.dart';
import 'package:rhydesk/src/session_overlay.dart';

/// The session bar's peer name, scoped to the overlay: the page behind it
/// carries the same name in its own computer card.
Finder barName(String name) =>
    find.descendant(of: find.byType(SessionOverlay), matching: find.text(name));

/// Design 01: the Computers list — pinned first, status in words, path or
/// last contact, rename by F2, connect, forget, search, Ctrl+N.
const int nowSecs = 1700000000;
final DateTime now = DateTime.fromMillisecondsSinceEpoch(
  nowSecs * 1000,
  isUtc: true,
);

MachineInfo machine() => MachineInfo(
  deviceId: 'fake-machine-device-id',
  fingerprint: 'FAKE01',
  displayName: 'Road laptop',
  incomingEnabled: false,
  theme: 'system',
  notifyConnected: true,
);

List<ComputerRow> rows() => [
  testRow(
    deviceId: 'studio',
    alias: 'Studio PC',
    advertisedName: 'studio.local',
    platform: 'Windows',
    pinned: true,
    status: 'Online',
    routes: ['192.168.1.20:21001'],
    lastAuthenticatedSecs: nowSecs - 10,
  ),
  testRow(
    deviceId: 'annex',
    alias: 'Road annex',
    advertisedName: 'road-annex.local',
    status: 'Unreachable',
    statusHint: 'No direct route from here.',
    lastAuthenticatedSecs: nowSecs - 7200,
  ),
  testRow(deviceId: 'work', alias: 'Work laptop', advertisedName: 'work.local'),
  testRow(
    deviceId: 'old',
    alias: 'Old machine',
    advertisedName: 'old.local',
    status: 'Unreachable',
    lastAuthenticatedSecs: nowSecs - 259200,
  ),
];

Controller seeded({List<ComputerRow>? computers}) {
  final backend = FakeBackend(
    machine: machine(),
    computers: computers ?? rows(),
  );
  return Controller(backend: backend, clock: () => now)..refresh();
}

Future<void> open(Controller controller, WidgetTester tester) async {
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
}

/// A row carries both onTap (select) and onDoubleTap (connect, design 01),
/// so a single tap only resolves once the double-tap window has closed.
Future<void> tapRow(WidgetTester tester, Finder finder) async {
  await tester.tap(finder);
  await tester.pump(const Duration(milliseconds: 300));
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('Design 01 large text keeps the directory usable', (
    tester,
  ) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = const Size(1080, 720);
    tester.platformDispatcher.textScaleFactorTestValue = 2;
    addTearDown(tester.view.resetPhysicalSize);
    addTearDown(tester.view.resetDevicePixelRatio);
    addTearDown(tester.platformDispatcher.clearTextScaleFactorTestValue);
    await open(seeded(), tester);
    expect(find.text('Connect').first.hitTestable(), findsOneWidget);
  });

  for (final width in [640, 1080, 1366]) {
    testWidgets('Design 01 directory at $width logical pixels', (tester) async {
      tester.view.devicePixelRatio = 1;
      tester.view.physicalSize = Size(
        width.toDouble(),
        width == 640 ? 480 : 720,
      );
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      final controller = seeded();
      await open(controller, tester);
      final buttons = find.text('Connect');
      final first = tester.getCenter(buttons.first);
      final second = tester.getCenter(buttons.at(1));
      if (width == 640) {
        expect(second.dy, greaterThan(first.dy));
        expect(find.byTooltip('Rename'), findsNothing);
        return;
      }
      expect(second.dy, first.dy);
      expect(second.dx, greaterThan(first.dx));
      final third = tester.getCenter(buttons.at(2));
      expect(
        third.dy,
        width == 1080 ? greaterThan(first.dy) : equals(first.dy),
      );
      await tapRow(tester, find.byTooltip('Rename').first);
      await tester.pumpAndSettle();
      expect(controller.renamingDeviceId, 'studio');
    });
  }

  testWidgets('pinned first, status in words, path or last contact', (
    tester,
  ) async {
    final controller = seeded();
    await open(controller, tester);

    // Pinned favorites sort first: the directory order, never re-sorted here.
    expect(find.text('Studio PC'), findsOneWidget);
    expect(find.text('Road annex'), findsOneWidget);
    expect(find.text('Work laptop'), findsOneWidget);
    expect(find.text('Old machine'), findsOneWidget);
    final studioY = tester.getTopLeft(find.text('Studio PC')).dy;
    final annexY = tester.getTopLeft(find.text('Road annex')).dy;
    expect(studioY, lessThan(annexY));

    // Status words from rhydesk-status.
    expect(find.text('Online'), findsOneWidget);
    expect(find.text('Unreachable'), findsNWidgets(2));
    expect(find.text('Checking'), findsOneWidget);

    // Path or last contact under the word: an online computer with a route
    // reads as plain words (task rn1), never the raw address. The compact row
    // joins it with the platform, so match the phrase, not the whole string.
    expect(find.textContaining('On your network'), findsOneWidget);
    expect(find.textContaining('No direct route from here.'), findsOneWidget);
    expect(find.textContaining('Never contacted'), findsOneWidget);
    expect(find.textContaining('Last contact 3 d ago'), findsOneWidget);
  });

  testWidgets('F2 renames the selected computer; Enter saves, Escape cancels', (
    tester,
  ) async {
    final controller = seeded();
    await open(controller, tester);

    await tapRow(tester, find.text('Studio PC'));
    await tester.sendKeyDownEvent(LogicalKeyboardKey.f2);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.f2);
    await tester.pumpAndSettle();

    // The editor opens with the existing name selected.
    final field = find.byType(TextField).last;
    expect(tester.widget<TextField>(field).controller?.text, 'Studio PC');

    await tester.enterText(field, 'Studio');
    await tester.testTextInput.receiveAction(TextInputAction.done);
    await tester.pumpAndSettle();
    expect(controller.computers.first.alias, 'Studio');
    expect(find.text('Studio'), findsOneWidget);

    // Escape cancels the rename.
    await tapRow(tester, find.text('Road annex'));
    await tester.sendKeyDownEvent(LogicalKeyboardKey.f2);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.f2);
    await tester.pumpAndSettle();
    final second = find.byType(TextField).last;
    await tester.enterText(second, 'Annex renamed');
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(find.text('Road annex'), findsOneWidget);
    expect(find.text('Annex renamed'), findsNothing);
  });

  testWidgets('double-click and Connect open the in-app session screen', (
    tester,
  ) async {
    final backend = FakeBackend(machine: machine(), computers: rows());
    final controller = Controller(backend: backend, clock: () => now)
      ..refresh();
    await open(controller, tester);

    // The row's double-tap recognizer holds the arena, so the second tap must
    // land 40-300 ms after the first for the double tap to register.
    await tester.tap(find.text('Studio PC'));
    await tester.pump(const Duration(milliseconds: 100));
    await tester.tap(find.text('Studio PC'));
    await tester.pump();
    // Task rd26: the in-app session screen opens instead of spawning the
    // CLI's X11 viewer; the flow starts at Connecting.
    expect(backend.spawned, [
      ['connect', 'Studio PC'],
    ]);
    expect(find.text('Connecting to Studio PC'), findsOneWidget);

    // The host approves and frames flow: the screen shows the frame.
    backend.session = const SessionState(
      phase: 'viewing',
      alias: 'Studio PC',
      deviceId: 'studio',
      route: '192.168.1.20:21001',
      granted: ['view', 'control'],
      control: true,
      clipboard: false,
    );
    backend.frames.add(tinyFrame());
    await tester.pump(const Duration(seconds: 1));
    // The bar names the peer (rd45) and the frame fills the screen as the
    // controller's uploaded picture (rd48b).
    expect(barName('Studio PC'), findsOneWidget);
    expect(find.byKey(const Key('session-frame')), findsOneWidget);

    // The one red disconnect ends it: the screen closes and nothing polls.
    await tester.tap(find.byTooltip('Disconnect'));
    await tester.pump();
    expect(backend.spawned.last, ['disconnect']);
    expect(controller.session!.phase, 'idle');
    expect(find.text('Disconnect'), findsNothing);
    await tester.pumpAndSettle();

    // The Connect button opens the session screen too, then closes it.
    await tester.tap(find.text('Connect').first);
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pump();
    expect(backend.spawned, [
      ['connect', 'Studio PC'],
      ['disconnect'],
      ['connect', 'Studio PC'],
    ]);
    // Back on the Connecting card, whose own Disconnect ends it too.
    await tester.tap(find.text('Disconnect'));
    await tester.pump();
    await tester.pumpAndSettle();
  });

  testWidgets('search filters alias and advertised name', (tester) async {
    final controller = seeded();
    await open(controller, tester);

    await tester.enterText(find.byType(TextField).first, 'road');
    await tester.pumpAndSettle();
    expect(find.text('Road annex'), findsOneWidget);
    expect(find.text('Studio PC'), findsNothing);
    expect(find.text('Work laptop'), findsNothing);
    expect(find.text('Old machine'), findsNothing);
  });

  testWidgets('Forget removes the row from the directory', (tester) async {
    final controller = seeded();
    await open(controller, tester);

    // The menu button is inside the row, so its tap only opens the menu once
    // the row's double-tap window has closed.
    await tester.tap(find.byTooltip('Menu').first);
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Forget'));
    await tester.pumpAndSettle();
    expect(controller.computers, hasLength(3));
    expect(find.text('Studio PC'), findsNothing);
  });

  testWidgets('Ctrl+N opens Add computer', (tester) async {
    final controller = seeded();
    await open(controller, tester);

    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.keyN);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.keyN);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.pumpAndSettle();

    expect(find.text('Invitation'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.text('Invitation'), findsNothing);
  });

  testWidgets('the bottom strip toggles the incoming policy', (tester) async {
    final controller = seeded();
    await open(controller, tester);

    expect(tester.widget<Switch>(find.byType(Switch)).value, isFalse);
    await tester.tap(find.byType(Switch));
    await tester.pumpAndSettle();
    expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);
    expect(controller.machine!.incomingEnabled, isTrue);
    expect(controller.daemon!.running, isTrue);
    controller.dispose();
  });
}
