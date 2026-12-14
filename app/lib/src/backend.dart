import 'native/api.dart';

/// The bridge the UI talks to. The real implementation loads the Rust library
/// ([FfiBackend]); widget tests and screenshots use the in-memory [FakeBackend].
/// No logic lives in Dart: every list, rename, revoke and connection goes
/// through the backend into the same crates the CLI and the gate use.
abstract class Backend {
  /// True until first run has created the identity vault.
  bool firstRunNeeded();

  /// This machine's record, null before first run.
  MachineInfo? machineInfo();

  /// First run: create the identity, keep the display name.
  MachineInfo completeFirstRun(String displayName);

  /// The persistent theme override: "system", "light" or "dark".
  void setTheme(String theme);

  /// The incoming policy of the bottom strip.
  void setIncomingEnabled(bool enabled);

  /// The Computers list.
  List<ComputerRow> listComputers();

  /// Search across alias and advertised name (Ctrl+F).
  List<ComputerRow> searchComputers(String query);

  /// Rename by pencil or F2.
  void renameComputer(String deviceId, String name);

  /// Pin or unpin a favorite.
  void setPinned(String deviceId, bool pinned);

  /// Forget removes the outgoing record.
  void forgetComputer(String deviceId);

  /// The Access list: who can connect here.
  List<AccessRow> listAccess();

  /// Revoke one client now; returns the device IDs whose sessions close.
  List<String> revokeAccess(String deviceId);

  /// Revoke every client now; returns the device IDs whose sessions close.
  List<String> revokeAllAccess();

  /// "Share this computer": a fresh invitation.
  InvitationInfo shareComputer({required bool protected});

  /// "New QR code": cancel outstanding invitations, issue a fresh one.
  InvitationInfo newQrCode();

  /// Double-click: start `rhydesk connect <name>`.
  void connectComputer(String name);

  /// "Add computer": redeem a pasted invitation with `rhydesk add`.
  void addComputer(String invitation, String? words);

  /// Whether the supervised daemon is running.
  DaemonStatus daemonStatus();

  /// Start the host daemon.
  void startDaemon();

  /// Stop the host daemon.
  void stopDaemon();
}