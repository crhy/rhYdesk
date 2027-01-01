import 'dart:ffi' as ffi;
import 'dart:io';

import 'package:flutter/services.dart';

import 'backend.dart';
import 'native/api.dart' as api;
import 'native/api.dart'
    show
        AccessRow,
        ComputerRow,
        DaemonStatus,
        FfiError,
        InvitationInfo,
        MachineInfo,
        MeshPhoneRow,
        MeshStatus;
import 'native/flows.dart' as flows;
import 'native/flows.dart'
    show PairState, ShareState, UiState;
import 'native/frb_generated.dart';
import 'native/session.dart' as session;
import 'native/session.dart' show SessionState;
import 'native/startup.dart' as startup;
import 'native/startup.dart' show StartupStatus;
import 'native/viewerlog.dart' as viewerlog;
import 'native/wallet.dart' as wallet;
import 'native/wallet.dart'
    show ImportInfo, LinkState, SendInfo, WalletAdded, WalletRow, WalletSendRequest;

/// The real bridge: loads `librhydesk_ffi.so` and calls the generated code.
///
/// The loader looks in `FRB_DART_LOAD_EXTERNAL_LIBRARY_NATIVE_LIB_DIR`, or
/// next to the executable; `scripts/build-app.sh` builds the library and
/// puts it where the bundle finds it. On Android the library sits in the
/// APK's `jniLibs`, and the app's private directory plus the key store
/// sealer are installed before any identity call (task rd27).
class FfiBackend implements Backend {
  /// Load the native library; on Android, point the bridge at the app's
  /// private directory and install the key store sealer.
  Future<void> init() async {
    await RustLib.init();
    if (Platform.isAndroid) {
      const storage = MethodChannel('rhydesk/storage');
      final path = await storage.invokeMethod<String>('dataDirectory');
      if (path == null || path.isEmpty) {
        throw const FfiError(
          message: 'the app could not find its private directory',
        );
      }
      api.setAndroidDataDir(path: path);
    }
  }

  @override
  bool firstRunNeeded() => api.firstRunNeeded();

  @override
  bool deviceOnMesh() => api.deviceOnMesh();

  @override
  MeshStatus meshStatus() => api.meshStatus();

  @override
  MachineInfo? machineInfo() => api.machineInfo();

  @override
  MachineInfo completeFirstRun(String displayName) =>
      api.completeFirstRun(displayName: displayName);

  @override
  void setTheme(String theme) => api.setTheme(theme: theme);

  @override
  void setIncomingEnabled(bool enabled) =>
      api.setIncomingEnabled(enabled: enabled);

  @override
  void setNotifyConnected(bool enabled) =>
      api.setNotifyConnected(enabled: enabled);

  @override
  StartupStatus startupStatus() => startup.startupStatus();

  @override
  void setStartupEnabled(bool enabled) =>
      startup.setStartupEnabled(enabled: enabled);

  @override
  List<ComputerRow> listComputers() => api.listComputers();

  @override
  List<ComputerRow> searchComputers(String query) =>
      api.searchComputers(query: query);

  @override
  void renameComputer(String deviceId, String name) =>
      api.renameComputer(deviceId: deviceId, name: name);

  @override
  void setPinned(String deviceId, bool pinned) =>
      api.setPinned(deviceId: deviceId, pinned: pinned);

  @override
  void forgetComputer(String deviceId) =>
      api.forgetComputer(deviceId: deviceId);

  @override
  List<AccessRow> listAccess() => api.listAccess();

  @override
  List<String> revokeAccess(String deviceId) =>
      api.revokeAccess(deviceId: deviceId);

  @override
  List<String> revokePhoneAccess(String deviceId) =>
      api.revokePhoneAccess(deviceId: deviceId);

  @override
  List<String> revokeAllAccess() => api.revokeAllAccess();

  @override
  void setUnattended(String deviceId, int? days) =>
      api.setUnattended(deviceId: deviceId, days: days);

  @override
  void setClipboard(String deviceId, bool enabled) =>
      api.setClipboard(deviceId: deviceId, enabled: enabled);

  @override
  InvitationInfo shareComputer({required bool protected}) =>
      api.shareComputer(protected: protected);

  @override
  InvitationInfo newQrCode() => api.newQrCode();

  @override
  SessionState connectComputer(String name) => api.connectComputer(name: name);

  @override
  String updateComputerRoute({required String deviceId, required String route}) =>
      api.updateComputerRoute(deviceId: deviceId, route: route);

  @override
  SessionState sessionStatus() => session.sessionStatus();

  @override
  void sessionDismissWarning() => session.sessionDismissWarning();

  @override
  SessionFrame? sessionFrame() {
    final lent = session.sessionFrame();
    if (lent == null) return null;
    // The session lends its buffer until the next call; the controller
    // uploads it before then, so this view is never read after that.
    final bytes = ffi.Pointer<ffi.Uint8>.fromAddress(lent.address.toInt())
        .asTypedList(lent.len.toInt());
    return SessionFrame(
      seq: lent.seq.toInt(),
      width: lent.width,
      height: lent.height,
      bgra: bytes,
    );
  }

  @override
  void sessionPointerMove({required int x, required int y}) =>
      session.sessionPointerMove(x: x, y: y);

  @override
  void sessionButton({required String button, required bool down}) =>
      session.sessionButton(button: button, down: down);

  @override
  void sessionScroll({required int delta}) =>
      session.sessionScroll(delta: delta);

  @override
  void sessionKey({required int keysym, required bool down}) =>
      session.sessionKey(keysym: keysym, down: down);

  @override
  void sessionText({required String text}) =>
      session.sessionText(text: text);

  @override
  void sessionClipboardSet({required bool enabled}) =>
      session.sessionClipboardSet(enabled: enabled);

  @override
  String? sessionClipboardTakeRemote() => session.sessionClipboardTakeRemote();

  @override
  void sessionClipboardSendLocal({required String text}) =>
      session.sessionClipboardSendLocal(text: text);

  @override
  void disconnectSession() => session.disconnectSession();

  @override
  void addComputer(String invitation, String? words) =>
      api.addComputer(invitation: invitation, words: words);

  @override
  bool daemonSupervised() => !Platform.isAndroid;

  @override
  DaemonStatus daemonStatus() => api.daemonStatus();

  @override
  void startDaemon() => api.startDaemon();

  @override
  void stopDaemon() => api.stopDaemon();

  @override
  ShareState startSharing({required bool protected, required bool meshInvite, bool clipboard = true}) =>
      flows.startSharing(protected: protected, meshInvite: meshInvite, clipboard: clipboard);

  @override
  ShareState shareStatus() => flows.shareStatus();

  @override
  void answerSharing({required String answer}) =>
      flows.answerSharing(answer: answer);

  @override
  void stopSharing() => flows.stopSharing();

  @override
  List<MeshPhoneRow> listMeshPhones() => api.listMeshPhones();

  @override
  void cancelMeshInvite({required BigInt keyId}) =>
      api.cancelMeshInvite(keyId: keyId);

  @override
  void revokeMeshPhone({required BigInt nodeId}) =>
      api.revokeMeshPhone(nodeId: nodeId);

  @override
  PairState startPairing({required String invitation, String? words}) =>
      flows.startPairing(invitation: invitation, words: words);

  @override
  PairState pairStatus() => flows.pairStatus();

  @override
  void cancelPairing() => flows.cancelPairing();

  @override
  UiState daemonUiState() => flows.daemonUiState();

  @override
  void daemonUiAnswer({required BigInt id, required String answer}) =>
      flows.daemonUiAnswer(id: id, answer: answer);

  @override
  void daemonUiStopSharing() => flows.daemonUiStopSharing();

  @override
  void daemonUiRevokeDevice({required String device}) =>
      flows.daemonUiRevokeDevice(device: device);

  @override
  void daemonUiBlockAddress({required String address}) =>
      flows.daemonUiBlockAddress(address: address);

  @override
  void daemonUiBlockDevice({required String device}) =>
      flows.daemonUiBlockDevice(device: device);

  @override
  void daemonUiDismissWarning() => flows.daemonUiDismissWarning();

  @override
  void daemonUiAnswerReplace({required BigInt id, required String answer}) =>
      flows.daemonUiAnswerReplace(id: id, answer: answer);

  @override
  List<WalletRow> walletList() => wallet.walletList();

  @override
  WalletAdded walletAddQr({required String qrText, String? words}) =>
      wallet.walletAddQr(qrText: qrText, words: words);

  @override
  WalletAdded walletAddFile({required String path, String? words}) =>
      wallet.walletAddFile(path: path, words: words);

  @override
  void walletRename({required String deviceId, required String name}) =>
      wallet.walletRename(deviceId: deviceId, name: name);

  @override
  void walletRemove({required String deviceId}) =>
      wallet.walletRemove(deviceId: deviceId);

  @override
  void walletWipe() => wallet.walletWipe();

  @override
  Future<void> forwardInvitation({required String target, required String qr}) =>
      wallet.forwardInvitation(target: target, qr: qr);

  @override
  SendInfo walletSend({required WalletSendRequest request}) =>
      wallet.walletSend(request: request);

  @override
  ImportInfo walletImportQr({required String qrText}) =>
      wallet.walletImportQr(qrText: qrText);

  @override
  ImportInfo walletImportFile({required String path}) =>
      wallet.walletImportFile(path: path);

  @override
  LinkState walletLinkStart() => wallet.walletLinkStart();

  @override
  LinkState walletLinkJoin({required String qrText, String? words}) =>
      wallet.walletLinkJoin(qrText: qrText, words: words);

  @override
  LinkState walletLinkStatus() => wallet.walletLinkStatus();

  @override
  void walletLinkApprove({required String answer}) =>
      wallet.walletLinkApprove(answer: answer);

  @override
  void walletLinkCancel() => wallet.walletLinkCancel();

  @override
  String viewerInit() => viewerlog.viewerInit();

  @override
  void viewerLog(String message) => viewerlog.viewerLog(message: message);

  @override
  void viewerHeartbeat() => viewerlog.viewerHeartbeat();
}