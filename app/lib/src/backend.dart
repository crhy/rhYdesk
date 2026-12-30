import 'dart:typed_data';

import 'native/api.dart';
import 'native/flows.dart';
import 'native/session.dart';
import 'native/startup.dart';
import 'native/wallet.dart';

/// The bridge the UI talks to. The real implementation loads the Rust library
/// ([FfiBackend]); widget tests and screenshots use the in-memory [FakeBackend].
/// No logic lives in Dart: every list, rename, revoke and connection goes
/// through the backend into the same crates the CLI and the gate use.
abstract class Backend {
  /// True until first run has created the identity vault.
  bool firstRunNeeded();

  /// Whether this machine itself holds an address in the owner's Headscale
  /// mesh (the 100.64.0.0/10 range), rd57: the phone's join flow reads this
  /// to decide whether a failed link is the phone's missing mesh address or
  /// simply an unreachable host.
  bool deviceOnMesh();

  /// This phone's embedded mesh client state (task rd58b): "not joined" until
  /// a version-3 share QR has joined the owner's mesh, "connecting" while the
  /// join runs, then "joined" with the phone's own 100.64 address. The
  /// membership record lives in the app's private files dir, so the state
  /// survives restarts; the phone's home screen names it.
  MeshStatus meshStatus();

  /// This machine's record, null before first run.
  MachineInfo? machineInfo();

  /// First run: create the identity, keep the display name.
  MachineInfo completeFirstRun(String displayName);

  /// The persistent theme override: "system", "light" or "dark".
  void setTheme(String theme);

  /// The incoming policy of the bottom strip.
  void setIncomingEnabled(bool enabled);

  /// The host's "show when someone is connected" notifications (task rd44):
  /// whether a session start or end announces itself on the desktop. The
  /// persistent indicator is the one thing this never turns off.
  void setNotifyConnected(bool enabled);

  /// The sign-in startup registration (issue #7): the effective setting, the
  /// registration that was read back, the mechanism and a limitation note.
  StartupStatus startupStatus();

  /// Set the sign-in startup preference: the platform mechanism is updated
  /// and read back before this returns; the daemon process is never spawned
  /// or stopped here.
  void setStartupEnabled(bool enabled);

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

  /// Revoke the phone and every client it passed on (issue #39); returns
  /// the device IDs whose sessions close.
  List<String> revokePhoneAccess(String deviceId);

  /// Revoke every client now; returns the device IDs whose sessions close.
  List<String> revokeAllAccess();

  /// Allow or withdraw unattended access for one controller (design 06,
  /// issue #16): `days` null asks again for every session, otherwise the
  /// window is 1-366 days and never open-ended. A window written while a
  /// remote session is live is withdrawn by the daemon.
  void setUnattended(String deviceId, int? days);

  /// Switch clipboard text on or off for one already-approved controller
  /// (issue #20): the owner can allow clipboard for a device approved for
  /// view/control without re-prompting.
  void setClipboard(String deviceId, bool enabled);

  /// "Share this computer": a fresh invitation.
  InvitationInfo shareComputer({required bool protected});

  /// "New QR code": cancel outstanding invitations, issue a fresh one.
  InvitationInfo newQrCode();

  /// Double-click or Connect: open the in-app session screen for `name`
  /// (task rd26). Returns the initial state; the app polls [sessionStatus]
  /// for the Connecting -> Waiting for host approval -> Viewing flow.
  SessionState connectComputer(String name);

  /// "Update address" (task rd28): store the reachable manual route the user
  /// supplies after a route loss, and return the stored form ("ip:port").
  String updateComputerRoute({required String deviceId, required String route});

  /// The session's current state (the app polls this while it is live).
  SessionState sessionStatus();

  /// Clear the session's red warning (qr4b step 5): the banner's one
  /// Dismiss. The warning is the session's own state.
  void sessionDismissWarning();

  /// The newest decoded frame, once per frame; null when no new frame has
  /// arrived since the last call (task rd26). Its pixels may be lent by the
  /// session and are valid only until the next call: upload them at once.
  SessionFrame? sessionFrame();

  /// Move the pointer in host pixels while viewing (task rd26).
  void sessionPointerMove({required int x, required int y});

  /// Press or release a mouse button: "left", "right" or "middle" (task rd26).
  void sessionButton({required String button, required bool down});

  /// Scroll the wheel; positive scrolls down, one wheel click per unit
  /// (task rd26).
  void sessionScroll({required int delta});

  /// Press or release a key: the keysym code (task rd26).
  void sessionKey({required int keysym, required bool down});

  /// Send text, bounded before send as the wire enforces (task rd26).
  void sessionText({required String text});

  /// Switch the viewer's clipboard sharing on or off during a session
  /// (task rk3b, issue #20): starts or stops the clipboard worker for this
  /// viewer. The host's grant ([SessionState.clipboard]) decides whether it
  /// can run at all.
  void sessionClipboardSet({required bool enabled});

  /// The newest text the host copied, for the phone to put on its own
  /// clipboard while the app is in front (task rk3b step 4); null when there
  /// is none. On desktop the worker puts host text on the X11 clipboard itself.
  String? sessionClipboardTakeRemote();

  /// The text the phone copied while the app is in front, for the host
  /// (task rk3b step 4). Text over the 1 MB total is noted, not sent.
  void sessionClipboardSendLocal({required String text});

  /// One clear Disconnect: end the session now (task rd26).
  void disconnectSession();

  /// "Add computer": redeem a pasted invitation with `rhydesk add`.
  void addComputer(String invitation, String? words);

  /// Whether this platform supervises a host daemon process. The phone has
  /// none - it runs the host in process (design 08) - so its first app start
  /// skips starting one instead of asking for a program it cannot spawn.
  bool daemonSupervised();

  /// Whether the supervised daemon is running.
  DaemonStatus daemonStatus();

  /// Start the host daemon.
  void startDaemon();

  /// Stop the host daemon.
  void stopDaemon();

  /// "Share this computer": spawn the real host flow (design 03). `protected`
  /// seals the invitation into an envelope and shows the twelve words.
  /// `meshInvite` is the owner's "Let a phone join my mesh" consent (task
  /// rd58c): it asks the CLI to carry the owner's Headscale login server and a
  /// single-use preauth key in the QR, and only the mesh owner can honour it.
  /// `clipboard` switches copy and paste off in the new QR's grant (issue #39).
  ShareState startSharing({required bool protected, required bool meshInvite, bool clipboard = true});

  /// The share window's current state (the app polls this).
  ShareState shareStatus();

  /// Answer the open pairing prompt: "y" allows control, "view" is view only,
  /// anything else denies.
  void answerSharing({required String answer});

  /// Close the share window now; killing the program cancels every outstanding
  /// invitation at once (design 08, "Instant revoke and new QR").
  void stopSharing();

  /// The phones that joined the owner's mesh (task rd58c): the host UI lists
  /// them with a Revoke. A plain refusal - never a silent empty list - when
  /// this machine is not the mesh owner.
  List<MeshPhoneRow> listMeshPhones();

  /// Cancel the pending phone invite now (task rd58c): expires its single-use
  /// preauth key by id, closing the fifteen-minute window early.
  void cancelMeshInvite({required BigInt keyId});

  /// Revoke one joined phone now (task rd58c): expires its node, so the phone
  /// is off the mesh.
  void revokeMeshPhone({required BigInt nodeId});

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

  /// Press the red warning's "Revoke this device" (issue #40): the named
  /// device loses its grant now.
  void daemonUiRevokeDevice({required String device});

  /// Press the red warning's "Block this address" (issue #40): the address is
  /// blocked for twenty-four hours.
  void daemonUiBlockAddress({required String address});

  /// Press the red warning's "Block this device" for a mesh visitor (qr4b step 1):
  /// the device is blocked for twenty-four hours; its address is the loopback
  /// sentinel every mesh device shares.
  void daemonUiBlockDevice({required String device});

  /// Dismiss the red warning without acting on it.
  void daemonUiDismissWarning();

  /// Answer the calm "wants to connect too" line (task qr4c step 2): "let_in"
  /// ends the running session and serves the newcomer, anything else keeps it.
  void daemonUiAnswerReplace({required BigInt id, required String answer});

  /// The desktops in the wallet: their public cards only (design 08).
  List<WalletRow> walletList();

  /// Add a desktop from its Show QR, a transfer QR or a protected envelope.
  WalletAdded walletAddQr({required String qrText, String? words});

  /// Add a desktop from an invitation file (design 08).
  WalletAdded walletAddFile({required String path, String? words});

  /// Rename a desktop in the wallet.
  void walletRename({required String deviceId, required String name});

  /// Remove one desktop from the wallet.
  void walletRemove({required String deviceId});

  /// Wipe the wallet: every desktop card is gone (design 08).
  void walletWipe();

  /// Send one, a selection or all desktops to any rhYdesk client (design 08).
  Future<void> forwardInvitation({required String target, required String qr});

  SendInfo walletSend({required WalletSendRequest request});

  /// Import a bundle QR on this machine: Pending, never approved (design 08).
  ImportInfo walletImportQr({required String qrText});

  /// Import a bundle file on this machine.
  ImportInfo walletImportFile({required String path});

  /// Start the one-time link to a phone (design 08): a single-use
  /// invitation, a temporary code and a QR, and the local approval prompt.
  LinkState walletLinkStart();

  /// Join a link: the phone scans the computer's QR and proves the secret.
  LinkState walletLinkJoin({required String qrText, String? words});

  /// The link's current state (the app polls this while it is live).
  LinkState walletLinkStatus();

  /// Answer the computer's pending link prompt: "yes" links, anything else
  /// denies.
  void walletLinkApprove({required String answer});

  /// Cancel the link; the state goes back to idle.
  void walletLinkCancel();

  /// Start the viewer log (task rd54): installs the panic hook, reports what
  /// the previous run left behind, starts the watchdog and registers the
  /// clean-exit marker - then returns the log folder's path.
  String viewerInit();

  /// Write one line to the viewer log (task rd54): uncaught errors ride
  /// here; the Rust side redacts secret material before it reaches the file.
  void viewerLog(String message);

  /// Tell the watchdog the UI thread is alive (task rd54): the app's timer
  /// calls this once a second; five silent seconds and the log reports the
  /// stall.
  void viewerHeartbeat();
}

/// One decoded frame from the in-app session (task rd26): packed top-down
/// BGRA, `width * 4` bytes a row, alpha 0xFF. [bgra] may be a view of memory
/// the session owns, valid only until the next [Backend.sessionFrame] call,
/// so the taker uploads it straight away and never keeps it.
class SessionFrame {
  const SessionFrame({
    required this.seq,
    required this.width,
    required this.height,
    required this.bgra,
  });

  /// The frame's sequence number from the host.
  final int seq;

  /// The frame size in pixels.
  final int width;
  final int height;

  /// The pixels (see the class note on how long they stay valid).
  final Uint8List bgra;
}
