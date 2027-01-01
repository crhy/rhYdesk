import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';

import 'backend.dart';
import 'device_name.dart';
import 'lock.dart';
import 'native/api.dart';
import 'native/flows.dart';
import 'native/session.dart';
import 'native/startup.dart';
import 'native/wallet.dart';
import 'phone_clipboard.dart';

/// The share window phases the Rust FFI reports (flows.rs `PHASE_*` words).
abstract final class SharePhase {
  /// The program is spawned, the QR is not yet.
  static const String starting = 'starting';

  /// The window is open and waiting for a claimant.
  static const String waiting = 'waiting';

  /// A claimant arrived; the handshake is running.
  static const String claim = 'claim';

  /// The host must answer the pairing prompt.
  static const String consent = 'consent';

  /// The pairing was approved; the invitation is spent.
  static const String approved = 'approved';

  /// The window closed (expired, or stopped by the host).
  static const String closed = 'closed';

  /// The flow failed; `error` says why.
  static const String failed = 'failed';
}

/// The pairing ("Add computer") phases (flows.rs `PAIR_PHASE_*` words).
abstract final class PairPhase {
  /// The program is spawned.
  static const String starting = 'starting';

  /// The handshake ran; both sides show the same verification phrase.
  static const String phrase = 'phrase';

  /// The host approved and this machine saved it.
  static const String paired = 'paired';

  /// The flow failed; `error` says why.
  static const String failed = 'failed';
}

/// The one-time link phases the Rust FFI reports (wallet.rs `LINK_PHASE_*`
/// words).
abstract final class LinkPhase {
  /// The link is not running.
  static const String idle = 'idle';

  /// The computer listens and shows its code; the phone has not claimed yet.
  static const String waiting = 'waiting';

  /// A claimant is in the session; both devices show the phrase and the
  /// computer waits for the local answer.
  static const String phrase = 'phrase';

  /// The computer approved; the phone is linked and may deliver bundles.
  static const String linked = 'linked';

  /// The link failed; `error` says why.
  static const String failed = 'failed';
}

/// The wallet claim states the Rust FFI reports (wallet.rs `CLAIM_STATE_*`
/// words), issue #39 step 2: adding a desktop never waits for the host, so the
/// row shows where its background claim stands until the host answers or the
/// code's window ends.
abstract final class WalletClaimState {
  /// The claim is running; the row says "Pairing...".
  static const String pairing = 'pairing';

  /// The host answered; the entry carries a ticket and the row is Ready.
  static const String ready = 'ready';

  /// The host did not answer; the claim tries again while the code is good.
  static const String retrying = 'retrying';

  /// The code's window ended; the row says "Scan the code again".
  static const String expired = 'expired';
}

/// The session phases the Rust FFI reports (session.rs `SESSION_PHASE_*`
/// words): the Tailremote-style single flow (task rd26).
abstract final class SessionPhase {
  /// No session is running.
  static const String idle = 'idle';

  /// Dialling the peer over its direct route.
  static const String connecting = 'connecting';

  /// The peer's host must accept the request.
  static const String waitingForApproval = 'waiting_for_approval';

  /// The session is live: frames arrive and input flows when granted.
  static const String viewing = 'viewing';

  /// The host dropped the session and the app is re-establishing it a bounded
  /// number of times (task rd28).
  static const String reconnecting = 'reconnecting';

  /// The flow failed; `error` says why.
  static const String failed = 'failed';
}

/// The state the screens read and the calls they make. Every operation goes
/// through the [Backend] into the same crates the CLI and the gate use; no
/// business logic lives here. Failures become [error], which the UI shows
/// once and clears. The clock is injectable so time labels are deterministic
/// in tests (never sleep there).
class Controller extends ChangeNotifier {
  Controller({
    required this.backend,
    DateTime Function()? clock,
    double Function()? refreshRate,
    PhoneClipboard? phoneClipboard,
    ScreenLock? screenLock,
    bool? binaryReplaced,
    DeviceName? deviceName,
  }) : _clock = clock ?? DateTime.now,
       _deviceName = deviceName ?? DeviceName(),
       _phoneClipboard =
           phoneClipboard ??
           (defaultTargetPlatform == TargetPlatform.android
               ? PhoneClipboard()
               : null),
       _screenLock =
           screenLock ??
           (defaultTargetPlatform == TargetPlatform.android
               ? PlatformScreenLock()
               : null),
       binaryReplaced = binaryReplaced ?? _binaryWasReplaced() {
    _refreshRate = refreshRate;
  }

  /// The bridge every operation goes through.
  final Backend backend;
  final DateTime Function() _clock;

  /// Whether this app's own binary was replaced since it started (task rk9
  /// step 3): a .deb upgrade swaps the file under the running process, which
  /// keeps the old code. `readlink /proc/self/exe` then ends with
  /// " (deleted)"; the session bar asks for a restart, one line. Read once at
  /// startup - the answer cannot change while the process lives.
  final bool binaryReplaced;

  /// The check behind [`binaryReplaced`]: Linux only, where the kernel marks
  /// a replaced executable in `/proc/self/exe`. Any other platform, or a
  /// failed read, means "not replaced" - the bar stays quiet.
  static bool _binaryWasReplaced() {
    if (!Platform.isLinux) return false;
    try {
      final result = Process.runSync('readlink', <String>['/proc/self/exe']);
      if (result.exitCode != 0) return false;
      return (result.stdout as String).trim().endsWith(' (deleted)');
    } on Object {
      return false;
    }
  }

  /// The phone's clipboard; null on a computer.
  final PhoneClipboard? _phoneClipboard;

  /// The name this machine gives itself (task rn1, repaired by task rz2b
  /// step 8): a phone takes the owner's name or its model, never "localhost".
  final DeviceName _deviceName;

  /// The phone's screen lock in front of the wallet (issue #39 step 4); null
  /// on a computer, where there is no lock to ask for.
  ScreenLock? get screenLock => _screenLock;
  final ScreenLock? _screenLock;

  /// The display's refresh rate, injected for tests (issue #32); null reads it
  /// from the scheduler's platform dispatcher at each pace change.
  double Function()? _refreshRate;

  MachineInfo? _machine;
  StartupStatus? _startup;
  List<ComputerRow> _computers = const [];
  List<AccessRow> _access = const [];
  DaemonStatus? _daemon;
  String? _joiningPhase;
  String _query = '';
  String? _error;
  String? _renaming;
  String? _selected;
  bool _accessTab = false;
  bool _walletTab = false;
  bool _firstRun = true;
  // The auto first run (task rn1): the identity is created at the first
  // refresh with the machine's own name, so a fresh install opens the main
  // window with no question. One attempt per session; a failure leaves the
  // first-run card as the fallback.
  bool _autoIdentityTried = false;
  bool _autoIdentityDone = false;
  // Task rz2b step 8: a phone rhYdesk named "localhost" gets its real name
  // once; the flag keeps the rename from repeating.
  bool _localhostRenamed = false;
  // Whether a phone's forwarded invitation has been redeemed by itself.
  bool _autoRedeemedInvitation = false;

  // The rd16 wallet: the desktop cards, the ticked rows for a selection
  // send, and the one-time phone link (design 08).
  List<WalletRow> _wallet = const [];
  final Set<String> _walletSelection = {};
  LinkState? _link;

  // The rd15 flows: the share window, the pairing flow and the daemon UI.
  // The backend is the source of truth; the app polls it once a second while
  // a flow is live, and notifies only when something a screen reads changed
  // (state or a countdown's whole second), so pumpAndSettle settles.
  ShareState? _share;
  PairState? _pair;
  UiState? _daemonUi;
  // The phones that joined the owner's mesh (task rd58c). Read once per share
  // window and after a revoke, so the once-a-second poll never re-runs the
  // headscale CLI; null until the first read.
  List<MeshPhoneRow>? _meshPhones;
  // Whether this machine is the mesh owner (task rq1 step 7), read together
  // with the phone list; null until the first read.
  bool? _meshOwner;

  // The rd26 in-app session: the state the session screen reads, the newest
  // frame, the name being connected to, and the poll period (a live session
  // polls frames quickly while viewing, everything else stays at one second).
  SessionState? _session;
  FrameInfo? _frame;
  ui.Image? _picture;
  // Bumped by every upload and by leaving Viewing: an upload that finishes
  // after a newer one (or after the session left Viewing) is dropped.
  int _uploadTicket = 0;
  int _shownTicket = 0;
  bool _disposed = false;
  String? _sessionTarget;
  // Whether the viewer's clipboard sharing is on during a session (task rk3b,
  // issue #20); the host's grant decides whether it can run at all.
  bool _sessionClipboardOn = true;
  DateTime? _shareDeadline;
  DateTime? _consentShownAt;
  BigInt? _lastConsentId;
  int? _lastShareRemaining;
  int? _lastConsentRemaining;

  /// This machine, null before first run.
  MachineInfo? get machine => _machine;

  /// The sign-in startup registration (issue #7), null before the first
  /// reload; the details column and the first-run page read it.
  StartupStatus? get startup => _startup;

  /// The Computers list, pinned first then alphabetical.
  List<ComputerRow> get computers => _computers;

  /// The Access list: who can connect here.
  List<AccessRow> get access => _access;

  /// The supervised host daemon, if asked.
  DaemonStatus? get daemon => _daemon;

  /// The current search query (Ctrl+F).
  String get query => _query;

  /// The last failure message; the UI shows it once and clears it.
  String? get error => _error;

  /// The device whose name is being edited, if any.
  String? get renamingDeviceId => _renaming;

  /// The selected row (keyboard focus target for F2 and the details).
  String? get selectedDeviceId => _selected;

  /// Whether the Access tab is showing.
  bool get accessTab => _accessTab;

  /// Whether the Wallet tab is showing.
  bool get walletTab => _walletTab;

  /// The desktops in the wallet: their public cards (design 08).
  List<WalletRow> get wallet => _wallet;

  /// The ticked wallet rows: a non-empty set sends the selection, an empty
  /// one sends every desktop.
  Set<String> get walletSelection => _walletSelection;

  /// The one-time phone link's state, null before it has been started
  /// (design 08).
  LinkState? get link => _link;

  /// True until first run has created the identity.
  bool get firstRunNeeded => _firstRun;

  /// True once the automatic first run (task rn1) created this machine's
  /// identity; the main window opens the share dialog once on that frame.
  bool get justCompletedFirstRun => _autoIdentityDone;

  /// The share window's state, null before it has been opened (design 03).
  ShareState? get share => _share;

  /// The pairing flow's state, null before it has been started (design 02).
  PairState? get pair => _pair;

  /// What the daemon is asking and showing right now (design 06).
  UiState? get daemonUi => _daemonUi;

  /// The in-app session's state, null before it has been started (task rd26).
  SessionState? get session => _session;

  /// The size and sequence of the newest frame taken; null before the first
  /// (task rd26). The screen lays out and maps input with it.
  FrameInfo? get sessionFrame => _frame;

  /// The newest frame uploaded to the engine, painted by the session screen;
  /// it is replaced only once the next one is ready, so the view never
  /// blanks between frames. Null until the first upload lands.
  ui.Image? get sessionPicture => _picture;

  /// The name being connected to, kept while the session is live so the
  /// screen can label Connecting and Waiting before the peer's alias lands.
  String? get sessionTarget => _sessionTarget;

  /// Whether the viewer's clipboard sharing is on during a session (task rk3b,
  /// issue #20); effective only when the host granted clipboard.
  bool get sessionClipboardOn => _sessionClipboardOn;

  /// "Expires in …" for the open share window; null when not applicable.
  String? get shareCountdown {
    final phase = _share?.phase ?? '';
    if (phase != SharePhase.waiting && phase != SharePhase.claim) return null;
    final remaining = _shareRemainingSecs();
    if (remaining == null) return null;
    if (remaining <= 0) return 'Expired';
    if (remaining < 60) return 'Expires in $remaining s';
    return 'Expires in ${remaining ~/ 60} m ${remaining % 60} s';
  }

  /// "Denies in N s" for the open consent prompt; hidden once it reaches
  /// zero, because the daemon has denied by then (design 06).
  String? get consentCountdown {
    final remaining = _consentRemainingSecs();
    if (remaining == null || remaining <= 0) return null;
    return 'Denies in $remaining s';
  }

  /// Reload every screen from the backend. A fresh install creates its
  /// identity at the first refresh with the machine's own name (task rn1), so
  /// the main window opens with no question; one attempt per session, and a
  /// failure leaves the first-run card as the fallback.
  void refresh() => _apply(() {
    if (backend.firstRunNeeded() && !_autoIdentityTried) {
      _autoIdentityTried = true;
      unawaited(_autoIdentity());
    } else if (!_localhostRenamed &&
        backend.machineInfo()?.displayName == 'localhost') {
      _localhostRenamed = true;
      unawaited(_renameFromLocalhost());
    }
  });

  /// The fresh machine's identity, named by the platform (task rn1): a phone
  /// takes the name its owner gave it or its model, never "localhost"
  /// (task rz2b step 8).
  Future<void> _autoIdentity() async {
    final name = await _deviceName.machineName();
    _apply(() {
      _machine = backend.completeFirstRun(name);
      _autoIdentityDone = true;
      // Task rn2 item 4: on a fresh install the sign-in startup entry has not
      // run yet, so the first app start brings the host up itself - app and
      // host run without signing out and in (the Linux package rule; the
      // Windows installer's last page launches the app, which lands here).
      // The phone supervises no daemon process (design 08), so it skips this
      // instead of asking the bridge for a program it cannot spawn (task xd3).
      if (backend.daemonSupervised() &&
          !backend.daemonStatus().running &&
          !backend.daemonUiState().connected) {
        backend.startDaemon();
      }
    });
  }

  /// The phone rhYdesk named "localhost" (task rn1 before step 8) gets the
  /// owner's name or its model, once.
  Future<void> _renameFromLocalhost() async {
    final name = await _deviceName.machineName();
    _apply(() {
      _machine = backend.completeFirstRun(name);
    });
  }

  /// Ctrl+F: search across alias and advertised name (design 01).
  void search(String query) {
    _query = query;
    refresh();
  }

  /// First run: create the identity locally, keep the display name.
  void completeFirstRun(String displayName) => _apply(() {
    _machine = backend.completeFirstRun(displayName);
  });

  /// The persistent theme override (design 01).
  void setTheme(String theme) => _apply(() {
    backend.setTheme(theme);
    _machine = backend.machineInfo();
  });

  /// The incoming policy of the bottom strip. The share window follows it
  /// through [_reload] (task rn2 item 3): the open window reads the live
  /// switch, not the state at issue time.
  void setIncomingEnabled(bool enabled) => _apply(() {
    backend.setIncomingEnabled(enabled);
    // On a fresh install the sign-in startup entry has not run yet.
    if (enabled && !backend.daemonStatus().running &&
        !backend.daemonUiState().connected) {
      backend.startDaemon();
    }
    _machine = backend.machineInfo();
  });

  /// The host's "show when someone is connected" notifications (task rd44).
  void setNotifyConnected(bool enabled) => _apply(() {
    backend.setNotifyConnected(enabled);
    _machine = backend.machineInfo();
  });

  /// The sign-in startup preference (issue #7): the platform mechanism is
  /// updated and read back; the daemon process is never spawned or stopped.
  void setStartupEnabled(bool enabled) => _apply(() {
    backend.setStartupEnabled(enabled);
  });

  /// Select a row (tap, or the keyboard).
  void select(String? deviceId) {
    _selected = deviceId;
    notifyListeners();
  }

  /// Switch to the Access tab or back.
  void showAccessTab(bool value) {
    _accessTab = value;
    if (value) _walletTab = false;
    notifyListeners();
  }

  /// Switch to the Wallet tab or back.
  void showWalletTab(bool value) {
    _walletTab = value;
    if (value) _accessTab = false;
    notifyListeners();
  }

  /// Show one of the three tabs: 0 Computers, 1 Access, 2 Wallet.
  void showTab(int index) {
    _accessTab = index == 1;
    _walletTab = index == 2;
    notifyListeners();
  }

  /// Start renaming a row (pencil or F2, design 01).
  void startRename(String deviceId) {
    _renaming = deviceId;
    notifyListeners();
  }

  /// Escape cancels the rename (design 01).
  void cancelRename() {
    _renaming = null;
    notifyListeners();
  }

  /// Enter saves the rename locally; an invalid name keeps the editor open
  /// with the backend's reason (design 01).
  void commitRename(String name) {
    final deviceId = _renaming;
    if (deviceId == null) return;
    try {
      backend.renameComputer(deviceId, name);
      _renaming = null;
    } on FfiError catch (error) {
      _error = error.message;
      notifyListeners();
      return;
    }
    refresh();
  }

  /// Pin or unpin a favorite (menu, design 01).
  void togglePin(String deviceId, bool pinned) => _apply(() {
    backend.setPinned(deviceId, pinned);
  });

  /// Forget ends the outgoing record (menu, design 01).
  void forget(String deviceId) => _apply(() {
    backend.forgetComputer(deviceId);
    if (_selected == deviceId) _selected = null;
  });

  /// Revoke one client now; sessions close at once (design 06).
  void revokeAccess(String deviceId) => _apply(() {
    backend.revokeAccess(deviceId);
  });

  /// Revoke every client now (design 06).
  void revokeAllAccess() => _apply(() {
    backend.revokeAllAccess();
  });

  /// Revoke the phone and every client it passed on (issue #39 step 5).
  void revokePhoneAccess(String deviceId) => _apply(() {
    backend.revokePhoneAccess(deviceId);
  });

  /// Allow or withdraw unattended access for one controller (design 06,
  /// issue #16): `days` null asks again for every session, otherwise the
  /// window is 1-366 days. The caller has already confirmed with the user.
  void setUnattended(String deviceId, int? days) => _apply(() {
    backend.setUnattended(deviceId, days);
  });

  /// Switch clipboard text sharing on or off for one already-approved
  /// controller (issue #20): the owner can allow clipboard for a device
  /// approved for view/control without re-prompting.
  void setClipboard(String deviceId, bool enabled) => _apply(() {
    backend.setClipboard(deviceId, enabled);
  });

  /// Switch the viewer's own clipboard sharing on or off during a session
  /// (task rk3b, issue #20): starts or stops the clipboard worker for this
  /// viewer. The host's grant ([session]) decides whether it can run.
  void setSessionClipboard(bool enabled) {
    _sessionClipboardOn = enabled;
    backend.sessionClipboardSet(enabled: enabled);
    notifyListeners();
  }

  /// "Share this computer" / "Show QR code" (design 03): open the share
  /// window, restarting it only when none is open or the last one is spent
  /// (closed, failed or approved). Closing the dialog does not stop the
  /// window; it expires on its own. A failed start stays as a failed share
  /// state with its message (issue #4), so the dialog shows the error and a
  /// "Try again" button; it is never a spinner that runs forever.
  void openShareWindow({required bool protected, bool meshInvite = false, bool clipboard = true}) {
    final phase = _share?.phase ?? '';
    final spent = phase.isEmpty ||
        phase == SharePhase.closed ||
        phase == SharePhase.failed ||
        phase == SharePhase.approved;
    if (spent) {
      _share = _startShare(protected: protected, meshInvite: meshInvite, clipboard: clipboard);
      _shareDeadline = null;
    }
    _refreshMeshPhones();
    _syncPolling();
    notifyListeners();
  }

  /// "Revoke and new QR" (design 08): start_sharing kills the old process,
  /// which cancels every outstanding invitation at once, and opens a fresh
  /// window. Used by the dialog's protected toggle too. A failed start
  /// stays as a failed share state with its message, like [openShareWindow].
  void reissueShare({required bool protected, required bool meshInvite, required bool clipboard}) {
    _share = _startShare(protected: protected, meshInvite: meshInvite, clipboard: clipboard);
    _shareDeadline = null;
    _refreshMeshPhones();
    _syncPolling();
    notifyListeners();
  }

  /// Start the share program, or keep its failure as a failed share state:
  /// the dialog reads the failed state (the message and "Try again"), so a
  /// failed start is never a spinner that runs forever (issue #4).
  /// `meshInvite` is the owner's "Let a phone join my mesh" consent (task
  /// rd58c); only the mesh owner's CLI can honour it, and a machine that is
  /// not the owner fails here with the CLI's plain reason.
  ShareState _startShare({required bool protected, required bool meshInvite, required bool clipboard}) {
    try {
      return backend.startSharing(protected: protected, meshInvite: meshInvite, clipboard: clipboard);
    } on FfiError catch (error) {
      return ShareState(
          phase: SharePhase.failed, error: error.message, incomingOff: false
        );
    }
  }

  /// The phones that joined the owner's mesh (task rd58c): the host UI lists
  /// them with a Revoke. A machine that is not the mesh owner has none, so the
  /// bridge's plain refusal reads as an empty list here - never a crash while
  /// the window builds.
  List<MeshPhoneRow> meshPhones() {
    if (_meshPhones == null) _refreshMeshPhones();
    return _meshPhones!;
  }

  /// Whether this machine is the mesh owner (task rq1 step 7): the share dialog
  /// offers "Let a phone join my mesh" only where it can work. Derived from the
  /// bridge's plain refusal - a non-owner's phone list throws - so no new FFI
  /// function is needed.
  bool isMeshOwner() {
    if (_meshPhones == null) _refreshMeshPhones();
    return _meshOwner ?? false;
  }

  void _refreshMeshPhones() {
    try {
      _meshPhones = backend.listMeshPhones();
      _meshOwner = true;
    } on FfiError catch (error) {
      _meshPhones = const [];
      // The bridge's plain refusal names a non-owner; any other failure is a
      // transient one on a machine that is still the owner.
      _meshOwner = !error.message.contains('not the mesh owner');
    }
  }

  /// Cancel the pending phone invite (task rd58c): the host UI's Cancel
  /// expires its single-use preauth key now, closing the fifteen-minute window
  /// early. The key id is the one the CLI reported with the invite. A cancelled
  /// invite leaves the share state without its mesh fields, so the dialog's
  /// pending row disappears.
  void cancelMeshInvite() {
    final keyId = _share?.meshKeyId;
    if (keyId == null) return;
    try {
      backend.cancelMeshInvite(keyId: keyId);
    } on FfiError catch (error) {
      _share = ShareState(
        phase: SharePhase.failed, error: error.message, incomingOff: false
      );
      notifyListeners();
      return;
    }
    final current = _share;
    if (current != null) {
      _share = ShareState(
        phase: current.phase,
        qrText: current.qrText,
        words: current.words,
        hostDeviceId: current.hostDeviceId,
        hostName: current.hostName,
        timeoutSecs: current.timeoutSecs,
        incomingOff: current.incomingOff,
        claim: current.claim,
        error: current.error,
      );
    }
    notifyListeners();
  }

  /// Revoke one joined phone (task rd58c): expires its node so the phone is
  /// off the mesh, then reads the list back so the row disappears.
  void revokeMeshPhone(BigInt nodeId) {
    try {
      backend.revokeMeshPhone(nodeId: nodeId);
    } on FfiError {
      // A refused revoke leaves the list as it was; there is nothing to clear.
    }
    _refreshMeshPhones();
    notifyListeners();
  }

  /// Answer the share window's pairing prompt (design 03): "y" allows
  /// control, "view" is view only, anything else denies and the window keeps
  /// waiting.
  void answerShare({required String answer}) => _apply(() {
    backend.answerSharing(answer: answer);
  });

  /// "Add computer" (design 02): start the pairing flow with `rhydesk add`.
  /// A failed start stays as a failed pair state with its message (issue
  /// #4), so the dialog shows the error until it is dismissed; it never
  /// flashes by as a snackbar while the form sits behind a spinner.
  void startPairing({required String invitation, String? words}) {
    try {
      _pair = backend.startPairing(invitation: invitation, words: words);
    } on FfiError catch (error) {
      _pair = PairState(phase: PairPhase.failed, scope: const [], error: error.message);
    }
    _syncPolling();
    notifyListeners();
  }

  /// Cancel the pairing flow and forget its result (the dialog's Cancel and
  /// the paired "Done").
  void cancelPairing() => _apply(() {
    backend.cancelPairing();
  });

  /// Answer the daemon's consent prompt (design 06): "control", "view" or
  /// anything else denies.
  void answerDaemonConsent({required BigInt id, required String answer}) =>
      _apply(() {
        backend.daemonUiAnswer(id: id, answer: answer);
      });

  /// The host strip's "Stop sharing" (design 06): close the active session
  /// now.
  void stopDaemonSession() => _apply(() {
    backend.daemonUiStopSharing();
  });

  /// The red warning's "Revoke this device" (issue #40): the named device
  /// loses its grant now, and the warning goes with the answer.
  void revokeDaemonDevice(String device) => _apply(() {
    backend.daemonUiRevokeDevice(device: device);
  });

  /// The red warning's "Block this address" (issue #40): the address is
  /// blocked for twenty-four hours.
  void blockDaemonAddress(String address) => _apply(() {
    backend.daemonUiBlockAddress(address: address);
  });

  /// The red warning's "Block this device" for a mesh visitor (qr4b step 1):
  /// the device is blocked for twenty-four hours, not the loopback sentinel
  /// address every mesh device shares.
  void blockDaemonDevice(String device) => _apply(() {
    backend.daemonUiBlockDevice(device: device);
  });

  /// Dismiss the red warning without acting on it.
  void dismissDaemonWarning() => _apply(() {
    backend.daemonUiDismissWarning();
  });

  /// Answer the calm "wants to connect too" line (task qr4c step 2): "let_in"
  /// ends the running session and lets the owner's other device in, anything
  /// else keeps the running session.
  void answerDaemonReplace({required BigInt id, required String answer}) =>
      _apply(() {
        backend.daemonUiAnswerReplace(id: id, answer: answer);
      });

  /// Double-click or Connect (task rd26): open the in-app session screen for
  /// `name` instead of spawning the CLI's X11 viewer. The session runs in
  /// process; the app polls its state for the flow.
  void connectComputer(String name) => _apply(() {
    // A new session shares the clipboard as far as the host allows.
    _sessionClipboardOn = true;
    _phoneClipboard?.reset();
    _sessionTarget = name;
    _session = backend.connectComputer(name);
  });

  /// The session's red warning (qr4b step 5): one tap clears it; the
  /// next poll carries the cleared state.
  void dismissSessionWarning() => _apply(() {
    backend.sessionDismissWarning();
  });

  /// One clear Disconnect (task rd26): end the session now; the screen
  /// closes once the state reports idle.
  void disconnectSession() => _apply(() {
    backend.disconnectSession();
    _sessionTarget = null;
  });

  /// "Update address" (task rd28): store the reachable address the user
  /// supplies after a route loss, then dial the computer again on it. The
  /// device id comes from the session once it is known; before the first
  /// connect the list resolves the name the user tapped.
  void updateRoute({required String name, required String route}) => _apply(() {
    final deviceId = _session?.deviceId ?? _deviceIdForAlias(name);
    if (deviceId == null) {
      throw FfiError(
          message: 'the computer is not in the list any more; pair it again');
    }
    backend.updateComputerRoute(deviceId: deviceId, route: route);
    _sessionTarget = name;
    _session = backend.connectComputer(name);
  });

  String? _deviceIdForAlias(String name) {
    for (final row in _computers) {
      if (row.alias == name) return row.deviceId;
    }
    return null;
  }

  /// Pointer move while viewing (task rd26): fire-and-forget. A move that
  /// lands after the session ended is dropped quietly; the screen closes on
  /// its own, so there is nothing to tell the user.
  void sendPointerMove({required int x, required int y}) {
    try {
      backend.sessionPointerMove(x: x, y: y);
    } on FfiError {
      // The session ended or control was revoked: nothing to surface.
    }
  }

  /// Press or release a mouse button (task rd26).
  void sendButton({required String button, required bool down}) => _sendInput(
        () => backend.sessionButton(button: button, down: down),
      );

  /// Scroll the wheel (task rd26).
  void sendScroll({required int delta}) =>
      _sendInput(() => backend.sessionScroll(delta: delta));

  /// Press or release a key (task rd26).
  void sendKey({required int keysym, required bool down}) =>
      _sendInput(() => backend.sessionKey(keysym: keysym, down: down));

  /// Send text (task rd26).
  void sendText({required String text}) =>
      _sendInput(() => backend.sessionText(text: text));

  // Input does not reload the whole window (a keystroke must not re-read
  // every list); a refusal becomes the plain-language error the UI shows.
  void _sendInput(void Function() send) {
    try {
      send();
    } on FfiError catch (error) {
      _error = error.message;
      notifyListeners();
    }
  }

  /// Start the host daemon this app supervises.
  void startDaemon() => _apply(() {
    backend.startDaemon();
  });

  /// Stop the host daemon; outstanding grants are untouched.
  void stopDaemon() => _apply(() {
    backend.stopDaemon();
  });

  /// "Add desktop" (design 08): the wallet keeps the public card only.
  void walletAddQr({required String qrText, String? words}) => _apply(() {
    backend.walletAddQr(qrText: qrText, words: words);
  });

  /// "Add desktop" from an invitation file (design 08).
  void walletAddFile({required String path, String? words}) => _apply(() {
    backend.walletAddFile(path: path, words: words);
  });

  /// Rename a desktop in the wallet.
  void walletRenameDevice({required String deviceId, required String name}) =>
      _apply(() {
        backend.walletRename(deviceId: deviceId, name: name);
      });

  /// Remove one desktop from the wallet.
  void walletRemoveDevice(String deviceId) => _apply(() {
    backend.walletRemove(deviceId: deviceId);
    _walletSelection.remove(deviceId);
  });

  /// Wipe the wallet: every desktop card is gone (design 08).
  void walletWipeDevices() => _apply(() {
    backend.walletWipe();
    _walletSelection.clear();
  });

  /// Tick a wallet row for the selection send.
  void toggleWalletSelection(String deviceId) {
    if (!_walletSelection.remove(deviceId)) _walletSelection.add(deviceId);
    notifyListeners();
  }

  /// Send the ticked desktops, or all of them when nothing is ticked, to a
  /// QR, a file or the linked computer (design 08). Returns what the send
  /// produced, null when it failed.
  SendInfo? sendWallet({required String targetKind, String? path}) {
    SendInfo? info;
    _apply(() {
      info = backend.walletSend(request: WalletSendRequest(
        deviceIds:
            _walletSelection.isEmpty ? null : (_walletSelection.toList()..sort()),
        targetKind: targetKind,
        targetDeviceId: null,
        targetPath: path,
      ));
    });
    return info;
  }

  /// "Link this computer" (design 08): start the one-time link.
  void startLink() => _apply(() {
    _link = backend.walletLinkStart();
  });

  /// "Join a computer" (design 08): scan the computer's link QR and prove
  /// the invitation secret inside the session.
  void joinLink({required String qrText, String? words}) => _apply(() {
    _link = backend.walletLinkJoin(qrText: qrText, words: words);
  });

  /// Answer the computer's pending link prompt: "yes" links, anything else
  /// denies.
  void approveLink({required String answer}) => _apply(() {
    backend.walletLinkApprove(answer: answer);
  });

  /// Cancel the link; the state goes back to idle.
  void cancelLink() => _apply(() {
    backend.walletLinkCancel();
  });

  /// Show a guidance message the UI displays (flow guidance only).
  void notice(String message) {
    _error = message;
    notifyListeners();
  }

  /// The UI shows [error] once; clear it afterwards.
  void clearError() {
    _error = null;
    notifyListeners();
  }

  /// "path or last contact" under the status word (design 01). A reachable
  /// computer says "On your network" (task rn1); the raw address lives in the
  /// Expert details.
  String describeContact(ComputerRow row) {
    if (row.status == 'Online' && row.routes.isNotEmpty) return 'On your network';
    if (row.statusHint != null) return row.statusHint!;
    final last = row.lastAuthenticatedSecs;
    if (last == null) return 'Never contacted';
    return 'Last contact ${_ago(last)}';
  }

  /// Expiry of one grant (design 06).
  String describeExpiry(AccessRow row) {
    if (row.revoked) return 'Revoked';
    final secs = row.expiresAtSecs;
    if (secs == null) return 'No expiry';
    final until = DateTime.fromMillisecondsSinceEpoch(secs * 1000, isUtc: true)
        .difference(_clock());
    if (until.isNegative) return 'Expired';
    final seconds = until.inSeconds;
    if (seconds < 60) return 'Expires in under a minute';
    if (seconds < 3600) return 'Expires in ${seconds ~/ 60} min';
    if (seconds < 86400) return 'Expires in ${seconds ~/ 3600} h';
    return 'Expires in ${seconds ~/ 86400} d';
  }

  /// The unattended state of one grant (issue #16): "unattended for N more
  /// days" while a window is open, null when the device is asked for every
  /// session. The window counts down with the grant's expiry.
  String? describeUnattended(AccessRow row) {
    if (row.revoked) return null;
    final secs = row.unattendedUntilSecs;
    if (secs == null) return null;
    final until = DateTime.fromMillisecondsSinceEpoch(secs * 1000, isUtc: true)
        .difference(_clock());
    if (until.isNegative) return null;
    return 'unattended for ${until.inSeconds ~/ 86400} more days';
  }

  String _ago(int unixSecs) {
    final elapsed = _clock().difference(
        DateTime.fromMillisecondsSinceEpoch(unixSecs * 1000, isUtc: true));
    final seconds = elapsed.inSeconds;
    if (seconds < 60) return 'just now';
    if (seconds < 3600) return '${seconds ~/ 60} min ago';
    if (seconds < 86400) return '${seconds ~/ 3600} h ago';
    return '${seconds ~/ 86400} d ago';
  }

  void _apply(void Function() mutate) {
    try {
      mutate();
      _reload();
      _error = null;
    } on FfiError catch (error) {
      _error = error.message;
    }
    _syncPolling();
    notifyListeners();
  }

  /// Task rn2 item 3: the share window follows the incoming switch. The
  /// backend's share state carries the CLI's "incoming off" line from when the
  /// window was issued; the live switch decides what the window shows, so a
  /// turn of the switch lands in the open window at once (item 3's screenshot
  /// showed the switch ON with the warning still OFF). Both the reload and the
  /// once-a-second poll go through here, so the window never shows a setting
  /// older than the switch.
  ShareState? _followingSwitch(ShareState? share) {
    final machine = _machine;
    if (share == null || machine == null || share.phase.isEmpty ||
        share.incomingOff == !machine.incomingEnabled) {
      return share;
    }
    return ShareState(
      phase: share.phase,
      qrText: share.qrText,
      words: share.words,
      hostDeviceId: share.hostDeviceId,
      hostName: share.hostName,
      meshUsername: share.meshUsername,
      meshKeyId: share.meshKeyId,
      timeoutSecs: share.timeoutSecs,
      incomingOff: !machine.incomingEnabled,
      claim: share.claim,
      error: share.error,
    );
  }

  void _reload() {
    _firstRun = backend.firstRunNeeded();
    _machine = backend.machineInfo();
    _startup = backend.startupStatus();
    _computers = _query.isEmpty
        ? backend.listComputers()
        : backend.searchComputers(_query);
    _access = backend.listAccess();
    _daemon = backend.daemonStatus();
    _share = _followingSwitch(backend.shareStatus());
    _pair = backend.pairStatus();
    _daemonUi = backend.daemonUiState();
    _wallet = backend.walletList();
    _link = backend.walletLinkStatus();
    final session = backend.sessionStatus();
    _session = session;
    // The viewer holds the newest frame until the next one arrives: a poll
    // that finds no new frame keeps showing the last one, so the screen never
    // blanks between frames (task rd28).
    _frame = _takeFrame(session);
    _trackShareDeadline();
    _trackConsent();
  }

  // Poll once a second while a flow is live: the share window, the pairing
  // flow, an open consent prompt, a running daemon (which may push one), or
  // a live session. While the session is Viewing a second timer takes one
  // frame per display refresh (issue #32), so a 60, 90 or 120 Hz screen is
  // matched exactly; the slow states keep their one-second cadence even when
  // video is idle. Both stop the moment nothing is live, so tests leave no
  // pending timer behind.
  static const Duration _slowPoll = Duration(seconds: 1);
  Timer? _statusTimer;
  Timer? _viewTimer;
  Duration? _viewPeriod;
  // The clipboard pump (task rk3b, issue #20): while a session is viewing, a
  // slower timer moves text between the host and the phone's clipboard.
  static const Duration _clipboardPoll = Duration(milliseconds: 500);
  Timer? _clipboardTimer;

  // The viewer's pacing record (issue #32): what the display-paced fetch did
  // with the frames the engine offered, counted by sequence number.
  int _refreshes = 0;
  int _fetched = 0;
  int _uploadsStarted = 0;
  int _presented = 0;
  int _staleCallbacks = 0;
  int _idleRefreshes = 0;
  int _presentedSeq = -1;
  bool _uploadInFlight = false;

  /// What the display-paced viewer did with the frames it was given.
  ViewerPacing get viewerPacing => ViewerPacing(
        refreshes: _refreshes,
        fetched: _fetched,
        uploadsStarted: _uploadsStarted,
        presented: _presented,
        staleCallbacks: _staleCallbacks,
        idleRefreshes: _idleRefreshes,
      );

  void _syncPolling() {
    if (!_flowActive()) {
      _statusTimer?.cancel();
      _statusTimer = null;
      _viewTimer?.cancel();
      _viewTimer = null;
      _viewPeriod = null;
      _clipboardTimer?.cancel();
      _clipboardTimer = null;
      return;
    }
    _statusTimer ??= Timer.periodic(_slowPoll, (_) => _poll());
    if (_session?.phase != SessionPhase.viewing) {
      _viewTimer?.cancel();
      _viewTimer = null;
      _viewPeriod = null;
      _clipboardTimer?.cancel();
      _clipboardTimer = null;
      return;
    }
    // The viewing fetch runs once per display refresh, not on a fixed 16 ms
    // wall clock: a 16 ms poll drifts against a 60 Hz screen and fetches at
    // half rate on 120 Hz, so a refresh can be missed and frames pile up.
    final period = _viewPeriodFor();
    if (_viewPeriod != period) {
      _viewTimer?.cancel();
      _viewPeriod = period;
    }
    _viewTimer ??= Timer.periodic(period, (_) => _pollView());
    final phone = _phoneClipboard;
    if (phone != null) {
      _clipboardTimer ??= Timer.periodic(
        _clipboardPoll,
        (_) => _pollClipboard(phone),
      );
    }
  }

  /// Move clipboard text between the host and the phone (issue #20). On a
  /// computer the session's own worker does this.
  void _pollClipboard(PhoneClipboard phone) {
    if (!_sessionClipboardOn || !(_session?.clipboard ?? false)) {
      phone.reset();
      return;
    }
    unawaited(
      phone.exchange(
        fromHost: backend.sessionClipboardTakeRemote(),
        inFront:
            SchedulerBinding.instance.lifecycleState ==
            AppLifecycleState.resumed,
        send: (text) => backend.sessionClipboardSendLocal(text: text),
      ),
    );
  }

  double _displayRefreshRate() {
    final injected = _refreshRate;
    if (injected != null) return injected();
    return SchedulerBinding.instance.platformDispatcher.views.first.display
        .refreshRate;
  }

  Duration _viewPeriodFor() {
    final rate = _displayRefreshRate();
    if (rate <= 0) return const Duration(milliseconds: 16);
    return Duration(
      microseconds: (Duration.microsecondsPerSecond / rate).round(),
    );
  }

  /// Whether a wallet row's claim is still running (issue #39 step 2): the
  /// add returns at once and the row is read again while its claim pairs or
  /// retries, so the poll keeps running until the host answers or the code's
  /// window ends.
  bool get _walletClaimLive => _wallet.any(
      (row) =>
          row.claim.state == WalletClaimState.pairing ||
          row.claim.state == WalletClaimState.retrying,
  );

  bool _flowActive() {
    final share = _share?.phase ?? '';
    final pair = _pair?.phase ?? '';
    final shareLive = share.isNotEmpty &&
        share != SharePhase.closed &&
        share != SharePhase.failed &&
        share != SharePhase.approved;
    final pairLive = pair.isNotEmpty &&
        pair != PairPhase.paired &&
        pair != PairPhase.failed;
    final linkPhase = _link?.phase ?? '';
    final linkLive = linkPhase != LinkPhase.idle && linkPhase != LinkPhase.failed;
    final sessionPhase = _session?.phase ?? '';
    final sessionLive = sessionPhase == SessionPhase.connecting ||
        sessionPhase == SessionPhase.waitingForApproval ||
        sessionPhase == SessionPhase.viewing ||
        sessionPhase == SessionPhase.reconnecting;
    return shareLive ||
        pairLive ||
        linkLive ||
        sessionLive ||
        _walletClaimLive ||
        _daemonUi?.consent != null ||
        (_machine?.incomingEnabled == true && _daemonUi?.connected == true) ||
        (_daemon?.running ?? false);
  }

  void _poll() {
    // The once-a-second poll reads the share, pairing, daemon and link states
    // and the session; while Viewing the display-paced timer takes the frames
    // between these ticks, so a still screen costs a few bridge calls a second.
    final share = _followingSwitch(backend.shareStatus());
    final pair = backend.pairStatus();
    final ui = backend.daemonUiState();
    final link = backend.walletLinkStatus();
    // Issue #39 step 2: a wallet row's claim runs on its own thread, so the
    // rows are read again while one is still pairing or retrying; a row that
    // is Ready or expired needs no poll, and a row the app has not added yet
    // carries no claim to watch.
    final wallet = _walletClaimLive ? backend.walletList() : _wallet;
    // The bridge saves the linked computer when the join finishes (the Rust
    // run_join -> save_linked_computer), so the remembered list goes stale the
    // moment the link lands. Refresh it on that transition so the Computers tab
    // shows the new computer without a manual reload (task rd50, issue #21).
    if (link.phase == LinkPhase.linked && _link?.phase != LinkPhase.linked) {
      _computers = _query.isEmpty
          ? backend.listComputers()
          : backend.searchComputers(_query);
    }
    final session = backend.sessionStatus();
    // Hold the newest frame until the next arrives (task rd28): a poll with
    // no new frame keeps the last one on screen instead of blanking it.
    final frame = _takeFrame(session);
    final daemon = _daemon?.running == true ? backend.daemonStatus() : _daemon;
    final joiningPhase = link.phase == LinkPhase.waiting
        ? backend.meshStatus().phase : null;
    final changed = _daemon?.running != daemon?.running ||
        _joiningPhase != joiningPhase ||
        _share != share ||
        _pair != pair ||
        _daemonUi != ui ||
        _link != link ||
        _wallet != wallet ||
        _session != session ||
        _frame != frame;
    _joiningPhase = joiningPhase;
    _daemon = daemon;
    _share = share;
    _pair = pair;
    _daemonUi = ui;
    _link = link;
    _wallet = wallet;
    _session = session;
    _frame = frame;
    // A phone's forwarded invitation is redeemed by itself (task rn1): the
    // client machine gave the yes through its own consent, so the host
    // starts pairing at once instead of waiting for "Review invitation";
    // that button stays as a manual retry. One redemption per link.
    if (!_autoRedeemedInvitation &&
        link.phase == LinkPhase.linked &&
        link.pendingInvitation != null) {
      _autoRedeemedInvitation = true;
      backend.walletLinkCancel();
      _pair = backend.startPairing(invitation: link.pendingInvitation!);
      _error = 'Setting up ${link.pendingHost ?? 'the computer'}; it joins '
          'your Computers list once its computer agrees.';
    }
    _trackShareDeadline();
    _trackConsent();
    final shareRemaining = _shareRemainingSecs();
    final consentRemaining = _consentRemainingSecs();
    final countdownChanged = shareRemaining != _lastShareRemaining ||
        consentRemaining != _lastConsentRemaining;
    _lastShareRemaining = shareRemaining;
    _lastConsentRemaining = consentRemaining;
    if (changed || countdownChanged) notifyListeners();
    _syncPolling();
  }

  /// One display refresh of the viewer (issue #32): read the session state and
  /// take its newest frame. The UI is signalled once, and only when the state
  /// or the frame size changed, so a still desktop rebuilds nothing.
  void _pollView() {
    _refreshes++;
    final session = backend.sessionStatus();
    final frame = _takeFrame(session);
    final changed = _session != session || _frame != frame;
    _session = session;
    _frame = frame;
    if (changed) notifyListeners();
    _syncPolling();
  }

  // The share window's deadline is fixed when it first reports its timeout,
  // so the countdown stays deterministic under the injected clock. It is
  // dropped when the window is spent or restarted.
  void _trackShareDeadline() {
    final phase = _share?.phase ?? '';
    if (phase.isEmpty ||
        phase == SharePhase.closed ||
        phase == SharePhase.failed ||
        phase == SharePhase.approved) {
      _shareDeadline = null;
      return;
    }
    final secs = _share?.timeoutSecs?.toInt();
    if (phase == SharePhase.waiting && secs != null && _shareDeadline == null) {
      _shareDeadline = _clock().add(Duration(seconds: secs));
    }
  }

  // Remember when the current consent prompt arrived to mirror the daemon's
  // 30-second timeout (design 06); a new id restarts the window.
  void _trackConsent() {
    final consent = _daemonUi?.consent;
    if (consent == null) {
      _consentShownAt = null;
      _lastConsentId = null;
      return;
    }
    if (_lastConsentId != consent.id) {
      _lastConsentId = consent.id;
      _consentShownAt = _clock();
    }
  }

  int? _shareRemainingSecs() {
    final deadline = _shareDeadline;
    if (deadline == null) return null;
    final secs = deadline.difference(_clock()).inSeconds;
    return secs < 0 ? 0 : secs;
  }

  int? _consentRemainingSecs() {
    final consent = _daemonUi?.consent;
    final shownAt = _consentShownAt;
    if (consent == null || shownAt == null) return null;
    final secs =
        consent.timeoutSecs.toInt() - shownAt.difference(_clock()).inSeconds;
    return secs < 0 ? 0 : secs;
  }

  /// Take the newest frame while Viewing and start its upload at once: the
  /// session lends its pixels only until the next take, and `ui` copies them
  /// into the engine synchronously, before any await. Frames are counted by
  /// their sequence number (issue #32): one that is not newer than the last
  /// presented one is a stale callback and is released without being shown,
  /// and only one upload is in flight at a time, so a slow engine drops the
  /// frames it cannot keep up with instead of queueing them. Leaving Viewing
  /// drops the picture and any upload still in flight.
  FrameInfo? _takeFrame(SessionState session) {
    if (session.phase != SessionPhase.viewing) {
      _uploadTicket++;
      _shownTicket = _uploadTicket;
      _uploadInFlight = false;
      _presentedSeq = -1;
      _picture?.dispose();
      _picture = null;
      return null;
    }
    final fresh = backend.sessionFrame();
    if (fresh == null) {
      _idleRefreshes++;
      return _frame;
    }
    _fetched++;
    if (fresh.seq <= _presentedSeq) {
      // The engine delivered an older frame after a newer one: the screen
      // already shows the newer, so this upload would go backwards.
      _staleCallbacks++;
      return _frame;
    }
    if (_uploadInFlight) {
      // One upload at a time: the engine keeps the newest frame for the next
      // refresh, so the pixels of a frame that cannot be uploaded yet are
      // dropped rather than piled up behind the one in flight.
      return _frame;
    }
    _uploadInFlight = true;
    _uploadsStarted++;
    final ticket = ++_uploadTicket;
    ui.decodeImageFromPixels(
      fresh.bgra,
      fresh.width,
      fresh.height,
      ui.PixelFormat.bgra8888,
      (image) {
        _uploadInFlight = false;
        if (_disposed || ticket <= _shownTicket || fresh.seq <= _presentedSeq) {
          image.dispose();
          return;
        }
        _shownTicket = ticket;
        _presentedSeq = fresh.seq;
        _presented++;
        final previous = _picture;
        _picture = image;
        previous?.dispose();
        notifyListeners();
      },
    );
    final current = _frame;
    if (current != null &&
        current.width == fresh.width &&
        current.height == fresh.height) {
      return current;
    }
    return FrameInfo(width: fresh.width, height: fresh.height);
  }

  @override
  void dispose() {
    _disposed = true;
    _statusTimer?.cancel();
    _viewTimer?.cancel();
    _clipboardTimer?.cancel();
    _picture?.dispose();
    _picture = null;
    super.dispose();
  }
}

/// What the display-paced viewer did with the frames it was given (issue
/// #32). [refreshes] are display refreshes while Viewing, [fetched] the frames
/// the engine offered, [uploadsStarted] the decodes begun (at most one at a
/// time), [presented] the pictures that reached the screen, [staleCallbacks]
/// the frames that arrived after a newer one and [idleRefreshes] the refreshes
/// that found nothing new.
class ViewerPacing {
  const ViewerPacing({
    required this.refreshes,
    required this.fetched,
    required this.uploadsStarted,
    required this.presented,
    required this.staleCallbacks,
    required this.idleRefreshes,
  });

  final int refreshes;
  final int fetched;
  final int uploadsStarted;
  final int presented;
  final int staleCallbacks;
  final int idleRefreshes;

  @override
  bool operator ==(Object other) =>
      other is ViewerPacing &&
      other.refreshes == refreshes &&
      other.fetched == fetched &&
      other.uploadsStarted == uploadsStarted &&
      other.presented == presented &&
      other.staleCallbacks == staleCallbacks &&
      other.idleRefreshes == idleRefreshes;

  @override
  int get hashCode => Object.hash(
        refreshes,
        fetched,
        uploadsStarted,
        presented,
        staleCallbacks,
        idleRefreshes,
      );
}

/// The reason the ended-session card shows (task rd28): the bridge's
/// plain-language error is mapped to what a person needs to hear. Protocol
/// words ("noise", "grant", "FFI") and codes never reach the screen; an
/// unmapped message passes through only when it is already plain.
String friendlySessionReason(String? error) {
  final text = error ?? '';
  if (text.isEmpty) return 'The session ended.';
  if (text.contains('no route for')) return 'No direct route from here.';
  if (text.contains('host denied') ||
      text.contains('access revoked') ||
      text.contains('denied')) {
    return 'The computer declined the request.';
  }
  if (text.contains('pinned key') || text.contains('identity proof')) {
    return 'This computer\'s key changed. Remove it here and pair it again.';
  }
  if (text.contains('noise')) {
    return 'The computers could not secure the connection. '
        'Pair again to refresh it.';
  }
  if (text.contains('the host ended the session') ||
      text.contains('session is closed')) {
    return 'The computer closed the session.';
  }
  if (text.contains('the session stream failed')) {
    return 'The connection dropped and could not be restored.';
  }
  if (text.contains('I/O error') ||
      text.contains('stream error') ||
      text.contains('Connection refused') ||
      text.contains('timed out')) {
    return 'The computer could not be reached.';
  }
  if (text.contains('disconnected')) return 'The session ended.';
  final lowered = text.toLowerCase();
  if (lowered.contains('noise') ||
      lowered.contains('grant') ||
      lowered.contains('ffi')) {
    return 'The session ended.';
  }
  return text;
}

/// True when the ended session's reason is a lost or unreachable route, so
/// the card offers "Update address" and "Exchange fresh QR" (task rd28).
bool sessionRouteLost(String? error) {
  final text = error ?? '';
  return text.contains('no route for') ||
      text.contains('I/O error') ||
      text.contains('stream error') ||
      text.contains('Connection refused') ||
      text.contains('timed out') ||
      text.contains('unreachable');
}

/// The size of the remote screen being shown (task rd26). It changes only
/// when the host's resolution does, so the session screen rebuilds for a
/// new picture, not for every frame's metadata.
class FrameInfo {
  const FrameInfo({required this.width, required this.height});

  final int width;
  final int height;

  @override
  bool operator ==(Object other) =>
      other is FrameInfo && other.width == width && other.height == height;

  @override
  int get hashCode => Object.hash(width, height);
}
