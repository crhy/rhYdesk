import 'backend.dart';
import 'native/api.dart';
import 'native/flows.dart';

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
    this.share = const ShareState(phase: ''),
    this.pair = const PairState(phase: '', scope: []),
    this.daemonUi = const UiState(connected: false),
    DateTime Function()? clock,
  })  : _computers = List.of(computers),
        _access = List.of(access),
        _clock = clock ?? DateTime.now;

  /// This machine's record, null before first run.
  MachineInfo? machine;
  final List<ComputerRow> _computers;
  final List<AccessRow> _access;

  /// Whether the supervised daemon is running.
  bool daemonRunning;

  /// Every program call the UI asked for, in order: connect, add, share,
  /// pair, answer, stop.
  final List<List<String>> spawned = [];

  ShareState share;
  PairState pair;
  UiState daemonUi;
  final DateTime Function() _clock;
  DateTime? _consentShownAt;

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

  @override
  ShareState startSharing({required bool protected}) {
    spawned.add(['share', protected ? '--words' : 'quick']);
    share = const ShareState(phase: 'starting');
    return share;
  }

  @override
  ShareState shareStatus() => share;

  @override
  void answerSharing({required String answer}) {
    spawned.add(['answer', answer]);
    if (share.phase != 'consent') return;
    // The CLI consumes the invitation and approves on "y" or "view"; anything
    // else denies and the window keeps waiting for the next claimant.
    final approved = answer == 'y' || answer == 'view';
    share = ShareState(
      phase: approved ? 'approved' : 'waiting',
      qrText: share.qrText,
      words: share.words,
      hostDeviceId: share.hostDeviceId,
      hostName: share.hostName,
      timeoutSecs: share.timeoutSecs,
      claim: approved ? share.claim : null,
      error: approved ? null : 'the request was denied',
    );
  }

  @override
  void stopSharing() {
    spawned.add(['stop-share']);
    share = const ShareState(phase: '');
  }

  @override
  PairState startPairing({required String invitation, String? words}) {
    spawned.add(
        words == null ? ['pair', invitation] : ['pair', invitation, '--words', words]);
    if (pair.phase.isEmpty) {
      pair = const PairState(phase: 'starting', scope: []);
    }
    return pair;
  }

  @override
  PairState pairStatus() => pair;

  @override
  void cancelPairing() {
    spawned.add(['cancel-pair']);
    pair = const PairState(phase: '', scope: []);
  }

  @override
  UiState daemonUiState() {
    // The daemon denies a prompt that is not answered within its window
    // (design 06): once the window passes, the prompt is gone.
    final consent = daemonUi.consent;
    if (consent != null) {
      _consentShownAt ??= _clock();
      final elapsed = _clock().difference(_consentShownAt!).inSeconds;
      if (elapsed >= consent.timeoutSecs.toInt()) {
        spawned.add(['consent-timeout']);
        daemonUi = UiState(connected: daemonUi.connected);
      }
    }
    return daemonUi;
  }

  @override
  void daemonUiAnswer({required BigInt id, required String answer}) {
    spawned.add(['daemon-answer', id.toString(), answer]);
    final consent = daemonUi.consent;
    if (consent == null || consent.id != id) return;
    // The daemon maps "control" to View+Control, "view" to View only and
    // denies anything else; a denial brings no strip event.
    final scopes = switch (answer) {
      'control' => ['view', 'control'],
      'view' => ['view'],
      _ => null,
    };
    daemonUi = scopes == null
        ? UiState(connected: daemonUi.connected)
        : UiState(
            connected: daemonUi.connected,
            strip: StripInfo(name: consent.name, scope: scopes),
          );
  }

  @override
  void daemonUiStopSharing() {
    spawned.add(['daemon-stop-sharing']);
    daemonUi = UiState(connected: daemonUi.connected);
  }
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