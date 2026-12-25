import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/app.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/fake_backend.dart';

/// Design 01 first run: create the identity locally, ask the display name,
/// incoming connections start disabled, both directions offered with the
/// one-sentence direction text.
void main() {
  testWidgets('first run asks the display name and starts incoming disabled',
      (tester) async {
    final controller = Controller(backend: FakeBackend());
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();

    // The direction sentence and both offers are on the first-run card.
    expect(find.text('Add computer'), findsOneWidget);
    expect(find.text('Share this computer'), findsOneWidget);
    expect(
      find.textContaining('Incoming connections start disabled'),
      findsOneWidget,
    );

    // The sign-in startup switch is on the first-run card and defaults on
    // (issue #7).
    expect(tester.widget<Switch>(find.byType(Switch)).value, isTrue);

    // Task rq1 step 6: the name is filled in with the computer's name and the
    // button is "Start", so the first run needs no typing to begin.
    expect(
      tester.widget<TextField>(find.byType(TextField)).controller?.text ?? '',
      isNotEmpty,
      reason: 'the name starts filled in with the computer\'s name',
    );

    await tester.enterText(find.byType(TextField), 'Road laptop');
    await tester.tap(find.text('Start'));
    await tester.pumpAndSettle();

    // The bottom strip identifies this machine; incoming is off by default.
    expect(find.text('Road laptop'), findsOneWidget);
    final incoming = tester.widget<Switch>(find.byType(Switch));
    expect(incoming.value, isFalse);

    // The Computers list is empty: the connection art, the direction line
    // and the one clear action (rd45).
    expect(find.text('No computers yet.'), findsOneWidget);
    expect(find.widgetWithText(FilledButton, 'Add computer'), findsOneWidget);
  });

  testWidgets('Add and Share before the identity ask for it first',
      (tester) async {
    final controller = Controller(backend: FakeBackend());
    await tester.pumpWidget(RhYdeskApp(controller: controller));
    await tester.pumpAndSettle();

    await tester.tap(find.text('Add computer'));
    await tester.pumpAndSettle();
    expect(find.text('Create the identity first.'), findsOneWidget);

    await tester.tap(find.text('Share this computer'));
    await tester.pumpAndSettle();
    expect(find.text('Create the identity first.'), findsOneWidget);
  });
}