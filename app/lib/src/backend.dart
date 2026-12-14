import 'native/api.dart';
import 'native/flows.dart';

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

  /// "Share this computer": spawn the real host flow (design 03). `protected`
  /// seals the invitation into an envelope and shows the twelve words.
  ShareState startSharing({required bool protected});

  /// The share window's current state (the app polls this).
  ShareState shareStatus();

  /// Answer the open pairing prompt: "y" allows control, "view" is view only,
  /// anything else denies.
  void answerSharing({required String answer});

  /// Close the share window now; killing the program cancels every outstanding
  /// invitation at once (design 08, "Instant revoke and new QR").
  void stopSharing();

  /// "Add computer": spawn the real pairing flow (design 02).
  PairState startPairing({required String invitation, String? words});

  /// The pairing flow's current state (the app polls this).
  PairState pairStatus();

  /// Cancel the pairing flow and forget its result.
  void cancelPairing();

  /// What the daemon is asking and showing right now (the app polls this).
  UiState daemonUiState();

  /// Answer the daemon's consent prompt: "control", "view" or anything else
  /// denies.
  void daemonUiAnswer({required BigInt id, required String answer});

  /// Press the host strip's "Stop sharing": close the active session now.
  void daemonUiStopSharing();
}