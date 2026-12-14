import 'package:flutter/foundation.dart';

import 'backend.dart';
import 'native/api.dart';

/// The state the screens read and the calls they make. Every operation goes
/// through the [Backend] into the same crates the CLI and the gate use; no
/// business logic lives here. Failures become [error], which the UI shows
/// once and clears. The clock is injectable so time labels are deterministic
/// in tests (never sleep there).
class Controller extends ChangeNotifier {
  Controller({required this.backend, DateTime Function()? clock})
      : _clock = clock ?? DateTime.now;

  /// The bridge every operation goes through.
  final Backend backend;
  final DateTime Function() _clock;

  MachineInfo? _machine;
  List<ComputerRow> _computers = const [];
  List<AccessRow> _access = const [];
  DaemonStatus? _daemon;
  InvitationInfo? _invitation;
  String _query = '';
  String? _error;
  String? _renaming;
  String? _selected;
  bool _accessTab = false;
  bool _firstRun = true;

  /// This machine, null before first run.
  MachineInfo? get machine => _machine;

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

  /// True until first run has created the identity.
  bool get firstRunNeeded => _firstRun;

  /// The outstanding invitation the share dialog shows.
  InvitationInfo? get invitation => _invitation;

  /// Reload every screen from the backend.
  void refresh() => _apply(() {});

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

  /// The incoming policy of the bottom strip.
  void setIncomingEnabled(bool enabled) => _apply(() {
    backend.setIncomingEnabled(enabled);
    _machine = backend.machineInfo();
  });

  /// Select a row (tap, or the keyboard).
  void select(String? deviceId) {
    _selected = deviceId;
    notifyListeners();
  }

  /// Switch to the Access tab or back.
  void showAccessTab(bool value) {
    _accessTab = value;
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

  /// "Share this computer": issue a fresh invitation (design 03).
  void shareComputer({required bool protected}) => _apply(() {
    _invitation = backend.shareComputer(protected: protected);
  });

  /// "New QR code": cancel outstanding invitations, issue a fresh one.
  void newQrCode() => _apply(() {
    _invitation = backend.newQrCode();
  });

  /// Close the share dialog's invitation.
  void clearInvitation() {
    _invitation = null;
    notifyListeners();
  }

  /// Double-click: start `rhydesk connect <name>` (existing code, rd12/rd24).
  void connectComputer(String name) => _apply(() {
    backend.connectComputer(name);
  });

  /// "Add computer": redeem a pasted invitation with `rhydesk add`.
  void addComputer(String invitation, String? words) => _apply(() {
    backend.addComputer(invitation, words);
  });

  /// Start the host daemon this app supervises.
  void startDaemon() => _apply(() {
    backend.startDaemon();
  });

  /// Stop the host daemon; outstanding grants are untouched.
  void stopDaemon() => _apply(() {
    backend.stopDaemon();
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

  /// "path or last contact" under the status word (design 01).
  String describeContact(ComputerRow row) {
    if (row.status == 'Online' && row.routes.isNotEmpty) return row.routes.first;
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
    notifyListeners();
  }

  void _reload() {
    _firstRun = backend.firstRunNeeded();
    _machine = backend.machineInfo();
    _computers = _query.isEmpty
        ? backend.listComputers()
        : backend.searchComputers(_query);
    _access = backend.listAccess();
    _daemon = backend.daemonStatus();
  }
}