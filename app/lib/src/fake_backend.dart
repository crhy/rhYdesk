import 'backend.dart';
import 'native/api.dart';

/// The in-memory backend widget tests and screenshots run against: the same
/// shapes the Rust bridge returns, seeded by the test, and it records every
/// program call the UI makes so tests can assert them. It never spawns
/// processes and holds no secrets.
class FakeBackend implements Backend {
  FakeBackend({
    this.machine,
    List<ComputerRow> computers = const [],
    List<AccessRow> access = const [],
    this.daemonRunning = false,
  })  : _computers = List.of(computers),
        _access = List.of(access);

  /// This machine's record, null before first run.
  MachineInfo? machine;
  final List<ComputerRow> _computers;
  final List<AccessRow> _access;

  /// Whether the supervised daemon is running.
  bool daemonRunning;

  /// Every program call the UI asked for, in order: connect, add.
  final List<List<String>> spawned = [];

  @override
  bool firstRunNeeded() => machine == null;

  @override
  MachineInfo? machineInfo() => machine;

  @override
  MachineInfo completeFirstRun(String displayName) {
    machine = MachineInfo(
      deviceId: 'fake-machine-device-id',
      fingerprint: 'FAKE01',
      displayName: displayName,
      incomingEnabled: false,
      theme: 'system',
    );
    return machine!;
  }

  @override
  void setTheme(String theme) => _updateMachine((current) =>
      MachineInfo(
        deviceId: current.deviceId,
        fingerprint: current.fingerprint,
        displayName: current.displayName,
        incomingEnabled: current.incomingEnabled,
        theme: theme,
      ));

  @override
  void setIncomingEnabled(bool enabled) => _updateMachine((current) =>
      MachineInfo(
        deviceId: current.deviceId,
        fingerprint: current.fingerprint,
        displayName: current.displayName,
        incomingEnabled: enabled,
        theme: current.theme,
      ));

  void _updateMachine(MachineInfo Function(MachineInfo) update) {
    final current = machine;
    if (current == null) return;
    machine = update(current);
  }

  @override
  List<ComputerRow> listComputers() => List.unmodifiable(_computers);

  @override
  List<ComputerRow> searchComputers(String query) {
    final needle = query.toLowerCase();
    return List.unmodifiable(_computers
        .where((row) =>
            row.alias.toLowerCase().contains(needle) ||
            row.advertisedName.toLowerCase().contains(needle))
        .toList());
  }

  @override
  void renameComputer(String deviceId, String name) {
    final index = _computers.indexWhere((row) => row.deviceId == deviceId);
    if (index < 0) return;
    final row = _computers[index];
    _computers[index] = ComputerRow(
      deviceId: row.deviceId,
      fingerprint: row.fingerprint,
      alias: name,
      advertisedName: row.advertisedName,
      platform: row.platform,
      pinned: row.pinned,
      routes: row.routes,
      lastAuthenticatedSecs: row.lastAuthenticatedSecs,
      identityChanged: row.identityChanged,
      status: row.status,
      statusHint: row.statusHint,
    );
  }

  @override
  void setPinned(String deviceId, bool pinned) {
    final index = _computers.indexWhere((row) => row.deviceId == deviceId);
    if (index < 0) return;
    final row = _computers[index];
    _computers[index] = ComputerRow(
      deviceId: row.deviceId,
      fingerprint: row.fingerprint,
      alias: row.alias,
      advertisedName: row.advertisedName,
      platform: row.platform,
      pinned: pinned,
      routes: row.routes,
      lastAuthenticatedSecs: row.lastAuthenticatedSecs,
      identityChanged: row.identityChanged,
      status: row.status,
      statusHint: row.statusHint,
    );
  }

  @override
  void forgetComputer(String deviceId) =>
      _computers.removeWhere((row) => row.deviceId == deviceId);

  @override
  List<AccessRow> listAccess() => List.unmodifiable(_access);

  @override
  List<String> revokeAccess(String deviceId) {
    _markRevoked(deviceId);
    return [deviceId];
  }

  @override
  List<String> revokeAllAccess() {
    final open = _access
        .where((row) => !row.revoked)
        .map((row) => row.subject)
        .toList();
    for (final id in open) {
      _markRevoked(id);
    }
    return open;
  }

  void _markRevoked(String deviceId) {
    final index = _access.indexWhere((row) => row.subject == deviceId);
    if (index < 0) return;
    final row = _access[index];
    _access[index] = AccessRow(
      subject: row.subject,
      subjectName: row.subjectName,
      fingerprint: row.fingerprint,
      scopes: row.scopes,
      expiresAtSecs: row.expiresAtSecs,
      revoked: true,
    );
  }

  @override
  InvitationInfo shareComputer({required bool protected}) => _invitation(protected);

  @override
  InvitationInfo newQrCode() => _invitation(false);

  InvitationInfo _invitation(bool protected) => InvitationInfo(
    deviceId: machine?.deviceId ?? 'fake-machine-device-id',
    displayName: machine?.displayName ?? 'this computer',
    qrText: protected
        ? 'rhYdesk-env:fake-demo-payload'
        : 'rhYdesk:fake-demo-payload',
    words: protected ? List.generate(12, (i) => 'word$i').join(' ') : null,
    expiresInSecs: 300,
  );

  @override
  void connectComputer(String name) => spawned.add(['connect', name]);

  @override
  void addComputer(String invitation, String? words) {
    spawned.add(words == null
        ? ['add', invitation]
        : ['add', invitation, '--words', words]);
  }

  @override
  DaemonStatus daemonStatus() => DaemonStatus(running: daemonRunning);

  @override
  void startDaemon() => daemonRunning = true;

  @override
  void stopDaemon() => daemonRunning = false;
}

/// A Computers row for tests: everything the UI shows, with defaults.
ComputerRow testRow({
  required String deviceId,
  required String alias,
  String advertisedName = '',
  String platform = 'Linux',
  bool pinned = false,
  List<String> routes = const [],
  int? lastAuthenticatedSecs,
  bool identityChanged = false,
  String status = 'Checking',
  String? statusHint,
}) =>
    ComputerRow(
      deviceId: deviceId,
      fingerprint: 'FP${deviceId.hashCode.abs() % 100000}',
      alias: alias,
      advertisedName: advertisedName,
      platform: platform,
      pinned: pinned,
      routes: routes,
      lastAuthenticatedSecs: lastAuthenticatedSecs,
      identityChanged: identityChanged,
      status: status,
      statusHint: statusHint,
    );

/// An Access row for tests.
AccessRow testGrant({
  required String subject,
  required String subjectName,
  List<String> scopes = const ['View', 'Control'],
  int? expiresAtSecs,
  bool revoked = false,
}) =>
    AccessRow(
      subject: subject,
      subjectName: subjectName,
      fingerprint: 'FP${subject.hashCode.abs() % 100000}',
      scopes: scopes,
      expiresAtSecs: expiresAtSecs,
      revoked: revoked,
    );