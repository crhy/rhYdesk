import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';
import 'package:rhydesk/src/native/flows.dart';

/// Design 02: "Add computer" — paste or scan an invitation, type the twelve
/// words of a protected one, both sides show the same verification phrase,
/// the host confirms; Done forgets the flow's result. Ctrl+N opens it.
const int nowSecs = 1700000000;
final DateTime now =
    DateTime.fromMillisecondsSinceEpoch(nowSecs * 1000, isUtc: true);

MachineInfo machine() => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: 'Road laptop',
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

/// Open the Add dialog (Ctrl+N) over a seeded backend.
Future<Controller> openAdd(WidgetTester tester, FakeBackend backend) async {
  final controller = Controller(backend: backend, clock: () => now)..refresh();
  addTearDown(controller.dispose);
  await tester.pumpWidget(RhYdeskApp(controller: controller));
  await tester.pumpAndSettle();
  await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
  await tester.sendKeyDownEvent(LogicalKeyboardKey.keyN);
  await tester.sendKeyUpEvent(LogicalKeyboardKey.keyN);
  await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
  await tester.pumpAndSettle();
  return controller;
}

/// The dialog's three text fields in tree order: invitation, file path,
/// words. Scoped to the dialog so the Computers tab's search field does not
/// shift the indices.
Finder field(int index) => find
    .descendant(of: find.byType(AlertDialog), matching: find.byType(TextField))
    .at(index);

void main() {
  testWidgets('Add spawns rhydesk pair with the pasted invitation',
      (tester) async {
    final backend = FakeBackend(machine: machine());
    final controller = await openAdd(tester, backend);

    expect(find.text('Invitation'), findsOneWidget);
    await tester.enterText(field(0), 'rhYdesk:test-invitation');
    // Typing enables Add through onChanged; render that frame before tapping.
    await tester.pump();
    await tester.tap(find.widgetWithText(FilledButton, 'Add'));
    // Starting spins forever, so pump one frame; the tap set the state.
    await tester.pump();

    expect(backend.spawned, [
      ['pair', 'rhYdesk:test-invitation'],
    ]);
    expect(controller.pair?.phase, 'starting');
  });

  testWidgets('protected invitations add the twelve words', (tester) async {
    const words = 'alpha bravo charlie delta echo foxtrot golf hotel india '
        'juliet kilo';
    final backend = FakeBackend(machine: machine());
    await openAdd(tester, backend);

    await tester.enterText(field(0), 'rhYdesk-env:test-invitation');
    await tester.enterText(field(2), words);
    await tester.pump();
    await tester.tap(find.widgetWithText(FilledButton, 'Add'));
    await tester.pump();

    expect(backend.spawned, [
      ['pair', 'rhYdesk-env:test-invitation', '--words', words],
    ]);
  });

  testWidgets('both sides show the same verification phrase', (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      pair: const PairState(phase: 'phrase', phrase: '4821-9377', scope: []),
    );
    await openAdd(tester, backend);

    expect(find.text('Verification phrase'), findsOneWidget);
    expect(find.text('4821-9377'), findsOneWidget);
    expect(
      find.textContaining('Confirm it matches'),
      findsOneWidget,
    );
  });

  testWidgets('Done forgets a paired flow', (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      pair: const PairState(
        phase: 'paired',
        alias: 'Studio PC',
        deviceId: 'studio-device-id',
        scope: ['View', 'Control'],
      ),
    );
    await openAdd(tester, backend);

    expect(find.textContaining('Paired with Studio PC'), findsOneWidget);
    expect(find.textContaining('Scope: View, Control'), findsOneWidget);

    await tester.tap(find.text('Done'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['cancel-pair'],
    ]);
    expect(find.text('Done'), findsNothing);
  });

  testWidgets('a failed flow shows the reason; Cancel clears it',
      (tester) async {
    final backend = FakeBackend(
      machine: machine(),
      pair: const PairState(
        phase: 'failed',
        error: 'the invitation expired',
        scope: [],
      ),
    );
    final controller = await openAdd(tester, backend);

    expect(find.text('Pairing failed.'), findsOneWidget);
    expect(find.text('the invitation expired'), findsOneWidget);

    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();

    expect(backend.spawned, [
      ['cancel-pair'],
    ]);
    expect(controller.pair?.phase, '');
  });

  testWidgets('an invitation file is loaded into the form', (tester) async {
    // Sync file APIs: the test zone is fake-async, so async I/O would hang.
    final dir = Directory.systemTemp.createTempSync('rhydesk-pair');
    addTearDown(() => dir.deleteSync(recursive: true));
    final file = File('${dir.path}/invitation.txt');
    file.writeAsStringSync('rhYdesk:file-invitation');

    final backend = FakeBackend(machine: machine());
    await openAdd(tester, backend);

    await tester.enterText(field(1), file.path);
    await tester.tap(find.text('Load file'));
    await tester.pumpAndSettle();

    // The loaded text pairs exactly like a pasted invitation.
    await tester.tap(find.widgetWithText(FilledButton, 'Add'));
    await tester.pump();
    expect(backend.spawned, [
      ['pair', 'rhYdesk:file-invitation'],
    ]);
  });

  testWidgets('an invitation file over 1 KiB is rejected', (tester) async {
    final dir = Directory.systemTemp.createTempSync('rhydesk-pair');
    addTearDown(() => dir.deleteSync(recursive: true));
    final file = File('${dir.path}/big.txt');
    file.writeAsStringSync('x' * 2000);

    final backend = FakeBackend(machine: machine());
    await openAdd(tester, backend);

    await tester.enterText(field(1), file.path);
    await tester.tap(find.text('Load file'));
    await tester.pumpAndSettle();

    expect(
      find.text('The invitation file is too large; the limit is 1 KiB.'),
      findsOneWidget,
    );
    expect(backend.spawned, isEmpty);
  });
}