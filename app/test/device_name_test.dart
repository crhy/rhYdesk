// The machine's own name (task rn1, repaired by task rz2b step 8): a phone
// takes the name its owner gave it (Settings.Global device_name) or its
// model, never "localhost"; a phone rhYdesk already named "localhost" is
// renamed once; a computer keeps its hostname.
import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/controller.dart';
import 'package:rhydesk/src/device_name.dart';
import 'package:rhydesk/src/fake_backend.dart';
import 'package:rhydesk/src/native/api.dart';

MachineInfo named(String name) => MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: name,
      incomingEnabled: false,
      theme: 'system',
      notifyConnected: true,
    );

void main() {
  testWidgets('a fresh phone takes the name its owner gave it', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);

    final controller = Controller(
      backend: FakeBackend(),
      deviceName: DeviceName(read: () async => 'Samsung Galaxy S9'),
    );
    addTearDown(controller.dispose);
    controller.refresh();
    await tester.pumpAndSettle();
    expect(
      controller.machine?.displayName,
      'Samsung Galaxy S9',
      reason: 'the phone names itself with the owner\'s name',
    );
  });

  testWidgets('a phone with no owner name falls back to the hostname',
      (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);

    final controller = Controller(
      backend: FakeBackend(),
      deviceName: DeviceName(read: () async => null),
    );
    addTearDown(controller.dispose);
    controller.refresh();
    await tester.pumpAndSettle();
    expect(
      controller.machine?.displayName,
      Platform.localHostname,
      reason: 'no owner name: the platform hostname runs',
    );
  });

  testWidgets('a phone rhYdesk named localhost is renamed once',
      (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);

    final controller = Controller(
      backend: FakeBackend(machine: named('localhost')),
      deviceName: DeviceName(read: () async => 'Pixel 8'),
    );
    addTearDown(controller.dispose);
    controller.refresh();
    await tester.pumpAndSettle();
    expect(
      controller.machine?.displayName,
      'Pixel 8',
      reason: 'the localhost name is replaced once',
    );
  });

  testWidgets('a computer keeps its hostname', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.linux;
    addTearDown(() => debugDefaultTargetPlatformOverride = null);

    final controller = Controller(backend: FakeBackend());
    addTearDown(controller.dispose);
    controller.refresh();
    await tester.pumpAndSettle();
    expect(
      controller.machine?.displayName,
      Platform.localHostname,
      reason: 'a computer is named by its hostname',
    );
  });
}