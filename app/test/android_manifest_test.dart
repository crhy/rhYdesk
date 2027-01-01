// Task xd3 (issue #3, fix item 3): the phone's private directory holds the
// sealed identity vault and the embedded mesh state, whose node private key
// is a secret. The design keeps secrets out of cloud backup and out of
// device-to-device transfer (design 03 and 08), so the manifest turns the
// backup of the whole app off.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

void main() {
  test('the phone excludes its secrets from backup and transfer', () {
    final manifest =
        File('android/app/src/main/AndroidManifest.xml').readAsStringSync();
    final application =
        RegExp(r'<application[^>]*>', dotAll: true).firstMatch(manifest)!.group(0)!;
    expect(application, contains('android:allowBackup="false"'));
  });
}