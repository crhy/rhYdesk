// Issue #5: a computer says what it runs inside the session, and the list, the
// banners and the session bar draw its logo from a fixed table. These tests pin
// the table's rules: the distribution first, then a family it derives from, then
// Tux for an unknown Linux, and nothing at all for a computer that says nothing.
// The asset files themselves are checked against the table, so a logo the table
// names cannot be missing from the bundle.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:rhydesk/src/device_art.dart';
import 'package:rhydesk/src/system_logo.dart';

void main() {
  group('the system word', () {
    test('a computer that has not said what it runs parses to nothing', () {
      expect(SystemInfo.parse(null), isNull);
      expect(SystemInfo.parse(''), isNull);
      expect(SystemInfo.parse('linux'), isNull);
      expect(SystemInfo.parse(':debian:'), isNull);
    });

    test('the word carries the family, the distribution and the families', () {
      final info = SystemInfo.parse('linux:spaced:debian')!;
      expect(info.os, 'linux');
      expect(info.distro, 'spaced');
      expect(info.like, ['debian']);
      expect(SystemInfo.parse('linux:linuxmint:')!.like, isEmpty);
    });

    test('a phone is the android family', () {
      expect(SystemInfo.parse('android:unknown:')!.isPhone, isTrue);
      expect(SystemInfo.parse('linux:spaced:debian')!.isPhone, isFalse);
    });
  });

  group('the logo table', () {
    test('the distribution has its own logo', () {
      expect(SystemLogo.forSystem(SystemInfo.parse('linux:spaced:debian'))!.asset,
          'spaced');
      expect(SystemLogo.forSystem(SystemInfo.parse('windows:windows:'))!.asset,
          'windows');
      expect(SystemLogo.forSystem(SystemInfo.parse('linux:linuxmint:ubuntu,debian'))!
          .asset, 'linuxmint');
    });

    test('an unknown distribution falls back to a family it derives from', () {
      // A distro the table does not know: the first family it derives from that
      // the table does know wins, in order.
      expect(
        SystemLogo.forSystem(SystemInfo.parse('linux:rhodes:ubuntu,debian'))!
            .asset,
        'ubuntu',
      );
      expect(
        SystemLogo.forSystem(SystemInfo.parse('linux:rhodes:gentoo,debian'))!
            .asset,
        'gentoo',
      );
    });

    test('an unknown Linux is Tux, anything else nothing', () {
      expect(SystemLogo.forSystem(SystemInfo.parse('linux:unknown:'))!.asset,
          'linux');
      expect(SystemLogo.forSystem(SystemInfo.parse('other:haiku:')), isNull);
      expect(SystemLogo.forSystem(null), isNull);
    });

    test('the Spaced mark keeps its own colours, the others are tinted', () {
      expect(SystemLogo.forSystem(SystemInfo.parse('linux:spaced:debian'))!
          .fullColour, isTrue);
      expect(SystemLogo.forSystem(SystemInfo.parse('windows:windows:'))!
          .fullColour, isFalse);
    });

    test('the label names the system, the family or the platform word', () {
      expect(SystemLogo.label(SystemInfo.parse('linux:spaced:debian'),
          fallback: 'Linux'), 'Spaced Linux');
      expect(SystemLogo.label(SystemInfo.parse('linux:unknown:'),
          fallback: 'Linux'), 'Linux');
      expect(SystemLogo.label(SystemInfo.parse('windows:windows:'),
          fallback: 'Linux'), 'Windows');
      expect(SystemLogo.label(null, fallback: 'Linux'), 'Linux');
    });

    test('every logo the table names is in the bundle', () {
      final names = <String>{
        ...SystemLogo.distros.values.map((entry) => entry.asset),
        SystemLogo.tux.asset,
      };
      for (final name in names) {
        expect(File('assets/logos/$name.png').existsSync(), isTrue,
            reason: 'assets/logos/$name.png is missing');
      }
    });
  });

  group('the artwork', () {
    testWidgets('a computer that says nothing is drawn plain', (tester) async {
      await tester.pumpWidget(MaterialApp(
        home: Center(child: DeviceArtwork(platform: 'Linux')),
      ));
      expect(find.byType(Image), findsNothing);
      expect(find.byType(Tooltip), findsOneWidget);
      final tooltip = tester.widget<Tooltip>(find.byType(Tooltip));
      expect(tooltip.message, 'Linux');
    });

    testWidgets('the logo is drawn on the screen and named', (tester) async {
      await tester.pumpWidget(MaterialApp(
        home: Center(
          child: DeviceArtwork(
            platform: 'Linux',
            system: 'linux:spaced:debian',
          ),
        ),
      ));
      final image = tester.widget<Image>(find.byType(Image));
      expect((image.image as AssetImage).assetName, 'assets/logos/spaced.png');
      final tooltip = tester.widget<Tooltip>(find.byType(Tooltip));
      expect(tooltip.message, 'Spaced Linux');
      final labels = tester
          .widgetList<Semantics>(
            find.ancestor(
              of: find.byType(Tooltip),
              matching: find.byType(Semantics),
            ),
          )
          .map((node) => node.properties.label)
          .whereType<String>();
      expect(labels, contains('Spaced Linux'));
    });

    testWidgets('the platform word names a computer that says nothing',
        (tester) async {
      await tester.pumpWidget(MaterialApp(
        home: Center(child: DeviceArtwork(platform: 'Windows')),
      ));
      expect(find.byType(Image), findsNothing);
      expect(tester.widget<Tooltip>(find.byType(Tooltip)).message, 'Windows');
    });
  });
}