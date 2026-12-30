import 'dart:typed_data';

import 'backend.dart';
import 'controller.dart';
import 'native/api.dart';
import 'native/flows.dart';
import 'native/session.dart';
import 'native/startup.dart';
import 'native/wallet.dart';

/// The in-memory backend widget tests and screenshots run against: the same
/// shapes the Rust bridge returns, seeded by the test, and it records every
/// program call the UI makes so tests can assert them. It never spawns
/// processes and holds no secrets.
class FakeBackend implements Backend {
  FakeBackend({
    this.machine,
    this.startup =
        const StartupStatus(enabled: false, registered: false, mechanism: 'xdg-autostart'),
    List<ComputerRow> computers = const [],
    List<AccessRow> access = const [],
    List<WalletRow> wallet = const [],
    this.daemonRunning = false,
    this.supervisedDaemon = true,
    this.share = const ShareState(phase: '', incomingOff: false),
    this.shareStartFailure,
    this.linkJoinFailure,
    this.pair = const PairState(phase: '', scope: []),
    this.daemonUi = const UiState(connected: false),
    this.link = const LinkState(phase: 'idle', triedAddresses: []),
    this.session = const SessionState(
        phase: 'idle', granted: [], control: false, clipboard: false,
    ),
    DateTime Function()? clock,
  })  : _computers = List.of(computers),
        _access = List.of(access),
        _wallet = List.of(wallet),
        _clock = clock ?? DateTime.now;

  /// This machine's record, null before first run.
  MachineInfo? machine;

  /// Whether the viewer's clipboard sharing is on (task rk3b, issue #20).
  bool clipboardOn = false;

  /// The newest text the host copied, for the phone (task rk3b step 4).
  String? remoteClipboard;

  /// The sign-in startup registration (issue #7); tests set it directly to
  /// drive the details column, and [setStartupEnabled] keeps it current.
  StartupStatus startup;
  final List<ComputerRow> _computers;
  final List<AccessRow> _access;

  /// Whether the supervised daemon is running.
  bool daemonRunning;

  /// Whether this platform supervises a host daemon process (task xd3): the
  /// phone runs the host in process and supervises none. Tests set it false.
  bool supervisedDaemon;

  /// Whether this machine holds a 100.64.x.x mesh address (task rd57);
  /// tests set it false to drive the phone's "not on your mesh" advice and
  /// the host's share-window warn. Defaults to true so the ordinary share
  /// and link tests see no mesh complaint.
  bool onMesh = true;

  /// This phone's embedded mesh client state (task rd58b); tests set it to
  /// drive the home screen's mesh row. The default is a joined phone with a
  /// fake 100.64 address, so the ordinary phone tests see no mesh complaint.
  MeshStatus mesh = const MeshStatus(phase: 'joined', address: '100.64.0.2');

  /// Every program call the UI asked for, in order: connect, add, share,
  /// pair, answer, stop.
  final List<List<String>> spawned = [];

  ShareState share;
  PairState pair;
  UiState daemonUi;

  /// When set, [startSharing] throws this error (issue #4: the CLI was not
  /// found), so a test can drive the failed-start UI. Nothing is spawned
  /// when it is set.
  FfiError? shareStartFailure;

  /// When set, [walletLinkJoin] throws this error (task rn2 item 6: the
  /// bridge's "This rhYdesk is too old, please update" for a version it
  /// cannot read), so a test can drive the too-old sentence on screen.
  FfiError? linkJoinFailure;

  /// The phones that joined the owner's mesh (task rd58c); tests seed it to
  /// drive the host UI's joined-phone list and its Revoke buttons. Empty by
  /// default, which is also what the real bridge returns for an owner with no
  /// phones yet.
  List<MeshPhoneRow> meshPhones = const [];

  /// Whether this machine is the mesh owner (task rq1 step 7). On by default,
  /// matching the real bridge for an owner; a test sets it false to drive the
  /// share dialog's hidden "Let a phone join my mesh" switch.
  bool meshOwner = true;

  /// The wallet's desktops and the link's state; tests set the link's phase
  /// directly to drive the phrase and linked screens.
  final List<WalletRow> _wallet;
  LinkState link;

  /// The in-app session's state and queued frames (task rd26); tests drive
  /// the phase directly and queue frames to drive the Viewing screen.
  SessionState session;
  final List<SessionFrame> frames = [];
  final DateTime Function() _clock;
  DateTime? _consentShownAt;
  DateTime? _replaceShownAt;

  @override
  bool firstRunNeeded() => machine == null;

  @override
  bool deviceOnMesh() => onMesh;

  @override
  MeshStatus meshStatus() => mesh;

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
      notifyConnected: true,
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
        incomingOffByUser: current.incomingOffByUser,
        theme: theme,
        notifyConnected: current.notifyConnected,
      ));

  @override
  void setIncomingEnabled(bool enabled) => _updateMachine((current) =>
      MachineInfo(
        deviceId: current.deviceId,
        fingerprint: current.fingerprint,
        displayName: current.displayName,
        incomingEnabled: enabled,
        // Task rn2: a hand switch off is the one case showing a code does not
        // open the way by itself - the share window asks once instead.
        incomingOffByUser: !enabled,
        theme: current.theme,
        notifyConnected: current.notifyConnected,
      ));

  @override
  void setNotifyConnected(bool enabled) => _updateMachine((current) =>
      MachineInfo(
        deviceId: current.deviceId,
        fingerprint: current.fingerprint,
        displayName: current.displayName,
        incomingEnabled: current.incomingEnabled,
        incomingOffByUser: current.incomingOffByUser,
        theme: current.theme,
        notifyConnected: enabled,
      ));

  @override
  StartupStatus startupStatus() => startup;

  @override
  void setStartupEnabled(bool enabled) {
    startup = StartupStatus(
        enabled: enabled, registered: true, mechanism: 'xdg-autostart');
  }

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
  List<String> revokePhoneAccess(String deviceId) {
    final closed = <String>[deviceId];
    for (final row in _access) {
      if (row.via == deviceId && !row.revoked) closed.add(row.subject);
    }
    for (final id in closed) {
      _markRevoked(id);
    }
    return closed;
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

  @override
  void setUnattended(String deviceId, int? days) {
    final index = _access.indexWhere((row) => row.subject == deviceId);
    if (index < 0) return;
    final row = _access[index];
    final until = days == null
        ? null
        : _clock().add(Duration(seconds: days * 86400)).millisecondsSinceEpoch ~/
            1000;
    _access[index] = AccessRow(
      subject: row.subject,
      subjectName: row.subjectName,
      fingerprint: row.fingerprint,
      scopes: row.scopes,
      expiresAtSecs: row.expiresAtSecs,
      revoked: row.revoked,
      unattendedUntilSecs: until,
    );
  }

  @override
  void setClipboard(String deviceId, bool enabled) {
    final index = _access.indexWhere((row) => row.subject == deviceId);
    if (index < 0) return;
    final row = _access[index];
    final scopes = enabled
        ? {...row.scopes, "clipboard"}.toList()
        : row.scopes.where((s) => s != "clipboard").toList();
    _access[index] = AccessRow(
      subject: row.subject,
      subjectName: row.subjectName,
      fingerprint: row.fingerprint,
      scopes: scopes,
      expiresAtSecs: row.expiresAtSecs,
      revoked: row.revoked,
      unattendedUntilSecs: row.unattendedUntilSecs,
    );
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
      unattendedUntilSecs: row.unattendedUntilSecs,
      via: row.via,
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
  SessionState connectComputer(String name) {
    spawned.add(['connect', name]);
    session = const SessionState(
        phase: 'connecting', granted: [], control: false, clipboard: false,
    );
    return session;
  }

  @override
  String updateComputerRoute({required String deviceId, required String route}) {
    spawned.add(['update-route', deviceId, route]);
    return route;
  }

  @override
  SessionState sessionStatus() => session;

  @override
  void sessionDismissWarning() {
    session = SessionState(
      phase: session.phase,
      alias: session.alias,
      deviceId: session.deviceId,
      route: session.route,
      granted: session.granted,
      control: session.control,
      clipboard: session.clipboard,
      clipboardNote: session.clipboardNote,
      error: session.error,
      system: session.system,
    );
  }

  @override
  SessionFrame? sessionFrame() => frames.isEmpty ? null : frames.removeAt(0);

  @override
  void sessionPointerMove({required int x, required int y}) =>
      spawned.add(['pointer-move', '$x', '$y']);

  @override
  void sessionButton({required String button, required bool down}) =>
      spawned.add(['button', button, '$down']);

  @override
  void sessionScroll({required int delta}) =>
      spawned.add(['scroll', '$delta']);

  @override
  void sessionKey({required int keysym, required bool down}) =>
      spawned.add(['key', '$keysym', '$down']);

  @override
  void sessionText({required String text}) => spawned.add(['text', text]);

  @override
  void sessionClipboardSet({required bool enabled}) {
    clipboardOn = enabled;
    spawned.add(['clipboard-set', '$enabled']);
  }

  @override
  String? sessionClipboardTakeRemote() {
    final text = remoteClipboard;
    remoteClipboard = null;
    return text;
  }

  @override
  void sessionClipboardSendLocal({required String text}) =>
      spawned.add(['clipboard-send', text]);

  @override
  void disconnectSession() {
    spawned.add(['disconnect']);
    frames.clear();
    session = const SessionState(
        phase: 'idle', granted: [], control: false, clipboard: false,
    );
  }

  @override
  void addComputer(String invitation, String? words) {
    spawned.add(words == null
        ? ['add', invitation]
        : ['add', invitation, '--words', words]);
  }

  @override
  bool daemonSupervised() => supervisedDaemon;

  @override
  DaemonStatus daemonStatus() => DaemonStatus(running: daemonRunning);

  @override
  void startDaemon() => daemonRunning = true;

  @override
  void stopDaemon() => daemonRunning = false;

  @override
  ShareState startSharing({required bool protected, required bool meshInvite, bool clipboard = true}) {
    final failure = shareStartFailure;
    if (failure != null) throw failure;
    spawned.add([
      'share',
      protected ? '--words' : 'quick',
      if (meshInvite) '--mesh-invite',
      if (!clipboard) '--no-clipboard',
    ]);
    // Task rn2, like the real bridge's start_sharing: showing a code opens
    // the way by itself (incoming on) unless the user switched it off by
    // hand - then the CLI keeps it off and says so before the QR, and the
    // share window asks once in friendly words.
    final machine = this.machine;
    if (machine != null && !machine.incomingOffByUser && !machine.incomingEnabled) {
      this.machine = MachineInfo(
        deviceId: machine.deviceId,
        fingerprint: machine.fingerprint,
        displayName: machine.displayName,
        incomingEnabled: true,
        incomingOffByUser: machine.incomingOffByUser,
        theme: machine.theme,
        notifyConnected: machine.notifyConnected,
      );
    }
    final off = this.machine == null || !this.machine!.incomingEnabled;
    share = ShareState(phase: 'starting', incomingOff: off);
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
      meshUsername: share.meshUsername,
      meshKeyId: share.meshKeyId,
      timeoutSecs: share.timeoutSecs,
      incomingOff: share.incomingOff,
      claim: approved ? share.claim : null,
      error: approved ? null : 'the request was denied',
    );
  }

  @override
  void stopSharing() {
    spawned.add(['stop-share']);
    share = const ShareState(phase: '', incomingOff: false);
  }

  @override
  List<MeshPhoneRow> listMeshPhones() {
    // Task rq1 step 7: the real bridge refuses a non-owner with a plain error;
    // the controller reads that refusal as "not the mesh owner" and hides the
    // mesh switch, so the fake must refuse too.
    if (!meshOwner) {
      throw const FfiError(
        message: 'this machine is not the mesh owner; run the owner setup first',
      );
    }
    return meshPhones;
  }

  @override
  void cancelMeshInvite({required BigInt keyId}) {
    spawned.add(['cancel-mesh-invite', '$keyId']);
    // The bridge clears the spent invite from the share state, so the fake
    // does too: the app polls shareStatus every second and a cancelled invite
    // must not come back as a dead pending row.
    if (share.meshUsername != null || share.meshKeyId != null) {
      share = ShareState(
        phase: share.phase,
        qrText: share.qrText,
        words: share.words,
        hostDeviceId: share.hostDeviceId,
        hostName: share.hostName,
        timeoutSecs: share.timeoutSecs,
        incomingOff: share.incomingOff,
        claim: share.claim,
        error: share.error,
      );
    }
  }

  @override
  void revokeMeshPhone({required BigInt nodeId}) {
    spawned.add(['revoke-mesh-phone', '$nodeId']);
    meshPhones = meshPhones.where((phone) => phone.nodeId != nodeId).toList();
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
    // The calm line dismisses the same way (task qr4c step 2).
    final replace = daemonUi.replace;
    if (replace != null) {
      _replaceShownAt ??= _clock();
      final elapsed = _clock().difference(_replaceShownAt!).inSeconds;
      if (elapsed >= replace.timeoutSecs.toInt()) {
        spawned.add(['replace-timeout']);
        daemonUi = UiState(connected: daemonUi.connected);
      }
    }
    return daemonUi;
  }

  @override
  void daemonUiAnswerReplace({required BigInt id, required String answer}) {
    spawned.add(['daemon-answer-replace', id.toString(), answer]);
    final replace = daemonUi.replace;
    if (replace == null || replace.id != id) return;
    daemonUi = UiState(connected: daemonUi.connected);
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

  @override
  void daemonUiRevokeDevice({required String device}) {
    spawned.add(['daemon-revoke', device]);
    daemonUi = UiState(connected: daemonUi.connected);
  }

  @override
  void daemonUiBlockAddress({required String address}) {
    spawned.add(['daemon-block', address]);
    daemonUi = UiState(connected: daemonUi.connected);
  }

  @override
  void daemonUiBlockDevice({required String device}) {
    spawned.add(['daemon-block-device', device]);
    daemonUi = UiState(connected: daemonUi.connected);
  }

  @override
  void daemonUiDismissWarning() {
    spawned.add(['daemon-dismiss-warning']);
    daemonUi = UiState(connected: daemonUi.connected);
  }

  @override
  List<WalletRow> walletList() => List.unmodifiable(_wallet);

  @override
  WalletAdded walletAddQr({required String qrText, String? words}) {
    spawned.add(
        words == null ? ['wallet-add-qr', qrText] : ['wallet-add-qr', qrText, '--words', words]);
    return _addFakeWalletRow();
  }

  @override
  WalletAdded walletAddFile({required String path, String? words}) {
    spawned.add(
        words == null ? ['wallet-add-file', path] : ['wallet-add-file', path, '--words', words]);
    return _addFakeWalletRow();
  }

  WalletAdded _addFakeWalletRow() {
    final number = _wallet.length + 1;
    final row = WalletRow(
      deviceId: 'fake-wallet-device-$number',
      fingerprint: 'FAKEW${number.toString().padLeft(2, '0')}',
      displayName: 'Desktop $number',
      platform: 'Linux',
      hints: const [],
      paired: false,
      claim: WalletClaim(state: WalletClaimState.pairing, deadlineSecs: BigInt.zero),
    );
    _wallet.add(row);
    return WalletAdded(
      deviceId: row.deviceId,
      fingerprint: row.fingerprint,
      displayName: row.displayName,
      paired: false,
    );
  }

  @override
  void walletRename({required String deviceId, required String name}) {
    spawned.add(['wallet-rename', deviceId, name]);
    final index = _wallet.indexWhere((row) => row.deviceId == deviceId);
    if (index < 0) return;
    final row = _wallet[index];
    _wallet[index] = WalletRow(
      deviceId: row.deviceId,
      fingerprint: row.fingerprint,
      displayName: name,
      platform: row.platform,
      hints: row.hints,
      paired: row.paired,
      claim: row.claim,
    );
  }

  @override
  void walletRemove({required String deviceId}) {
    spawned.add(['wallet-remove', deviceId]);
    _wallet.removeWhere((row) => row.deviceId == deviceId);
  }

  @override
  void walletWipe() {
    spawned.add(['wallet-wipe']);
    _wallet.clear();
  }

  @override
  Future<void> forwardInvitation({required String target, required String qr}) async {
    spawned.add(['forward-invitation', target]);
  }

  @override
  SendInfo walletSend({required WalletSendRequest request}) {
    spawned.add([
      'wallet-send',
      request.targetKind,
      request.deviceIds?.join(',') ?? 'all',
    ]);
    final count = request.deviceIds?.length ?? _wallet.length;
    return SendInfo(
      bundleId: 'fake-bundle-id',
      entryCount: BigInt.from(count),
      qrText: request.targetKind == 'qr' ? 'rhYdesk-bundle:fake' : null,
      expiresInSecs: BigInt.from(300),
      deliveredTo: request.targetKind,
      sameNetworkOnly: request.targetKind != 'computer',
    );
  }

  @override
  ImportInfo walletImportQr({required String qrText}) {
    spawned.add(['wallet-import-qr', qrText]);
    return ImportInfo(
        added: BigInt.one,
        alreadyPresent: BigInt.zero,
        ready: BigInt.zero,
        identityChanged: const []);
  }

  @override
  ImportInfo walletImportFile({required String path}) {
    spawned.add(['wallet-import-file', path]);
    return ImportInfo(
        added: BigInt.one,
        alreadyPresent: BigInt.zero,
        ready: BigInt.zero,
        identityChanged: const []);
  }

  @override
  LinkState walletLinkStart() {
    spawned.add(['wallet-link-start']);
    link = const LinkState(
        phase: 'waiting',
        code: 'FAKE01',
        qrText: 'rhYdesk:fake-link',
        triedAddresses: []);
    return link;
  }

  @override
  LinkState walletLinkJoin({required String qrText, String? words}) {
    final failure = linkJoinFailure;
    if (failure != null) throw failure;
    spawned.add(['wallet-link-join', qrText]);
    // As the Rust bridge does (wallet.rs wallet_link_join): the join runs on
    // its own thread and reports "waiting" while the computer listens; the
    // computer is saved only when the thread finishes and the link is linked
    // (walletLinkStatus below, like save_linked_computer).
    link = const LinkState(
        phase: 'waiting', hostName: 'Office PC', triedAddresses: []);
    return link;
  }

  @override
  LinkState walletLinkStatus() {
    // The real bridge saves the linked computer when the join thread
    // finishes (wallet.rs run_join -> save_linked_computer); the fake does
    // it the first time the linked state is seen, once per computer.
    if (link.phase == 'linked' &&
        link.hostName != null &&
        !_computers.any((row) => row.alias == link.hostName)) {
      _computers.add(testRow(
        deviceId: 'office-pc',
        alias: link.hostName!,
        advertisedName: 'office-pc.local',
        routes: const ['192.168.1.20:21001'],
        status: 'Online',
      ));
    }
    return link;
  }

  @override
  void walletLinkApprove({required String answer}) {
    spawned.add(['wallet-link-approve', answer]);
    if (link.phase != 'phrase') return;
    // The fake stands in for the computer's local answer (wallet.rs
    // attempt_join): "yes" links and keeps the computer's name; on the
    // phone's join a denial fails the run with the reason, as run_join's
    // Decided does, while the host's prompt stays open on a denial.
    final approved = answer == 'yes' || answer == 'y' || answer == 'approved';
    if (approved) {
      link = link.hostName != null
          ? LinkState(
              phase: 'linked', hostName: link.hostName, triedAddresses: const [])
          : const LinkState(
              phase: 'linked', peerName: 'Pixel', triedAddresses: []);
    } else if (link.hostName != null) {
      // A refusal happens on a live connection, so no candidate failed and
      // the tried list stays empty (wallet.rs run_join -> Decided).
      link = LinkState(
          phase: 'failed',
          error: 'the computer refused the link',
          hostName: link.hostName,
          triedAddresses: const []);
    } else {
      link = LinkState(
          phase: 'phrase',
          phrase: link.phrase,
          error: 'the request was denied',
          triedAddresses: const []);
    }
  }

  @override
  void walletLinkCancel() {
    spawned.add(['wallet-link-cancel']);
    link = const LinkState(phase: 'idle', triedAddresses: []);
  }

  // The viewer log (task rd54) has no file behind the fake: the calls are
  // accepted and dropped, so tests never touch the real log directory.

  @override
  String viewerInit() => '';

  @override
  void viewerLog(String message) {}

  @override
  void viewerHeartbeat() {}
}

/// A Computers row for tests: everything the UI shows, with defaults.
ComputerRow testRow({
  required String deviceId,
  required String alias,
  String advertisedName = '',
  String platform = 'Linux',

  /// What the computer runs (issue #5): the `os:distro:like,like` word.
  String? system,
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
      system: system,
      pinned: pinned,
      routes: routes,
      lastAuthenticatedSecs: lastAuthenticatedSecs,
      identityChanged: identityChanged,
      status: status,
      statusHint: statusHint,
    );

/// A Wallet row for tests: a desktop card with defaults.
WalletRow testWalletRow({
  required String deviceId,
  required String displayName,
  String platform = 'Linux',
  List<String> hints = const [],
  bool paired = false,
  WalletClaim? claim,
}) =>
    WalletRow(
      deviceId: deviceId,
      fingerprint: 'FP${deviceId.hashCode.abs() % 100000}',
      displayName: displayName,
      platform: platform,
      hints: hints,
      paired: paired,
      claim: claim ??
          WalletClaim(state: WalletClaimState.pairing, deadlineSecs: BigInt.zero),
    );

/// A session frame for tests (task rd26): one opaque black BGRA pixel, the
/// packed form the session delivers, so widget tests need no real capture.
SessionFrame tinyFrame({int seq = 1}) => SessionFrame(
      seq: seq,
      width: 1,
      height: 1,
      bgra: Uint8List.fromList(<int>[0, 0, 0, 0xFF]),
    );

/// An Access row for tests.
AccessRow testGrant({
  required String subject,
  required String subjectName,
  List<String> scopes = const ['View', 'Control'],
  int? expiresAtSecs,
  bool revoked = false,
  int? unattendedUntilSecs,
  String? via,
}) =>
    AccessRow(
      subject: subject,
      subjectName: subjectName,
      fingerprint: 'FP${subject.hashCode.abs() % 100000}',
      scopes: scopes,
      expiresAtSecs: expiresAtSecs,
      revoked: revoked,
      unattendedUntilSecs: unattendedUntilSecs,
      via: via,
    );