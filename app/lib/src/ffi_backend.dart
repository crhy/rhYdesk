import 'backend.dart';
import 'native/api.dart' as api;
import 'native/api.dart'
    show AccessRow, ComputerRow, DaemonStatus, InvitationInfo, MachineInfo;
import 'native/frb_generated.dart';

/// The real bridge: loads `librhydesk_ffi.so` and calls the generated code.
///
/// The loader looks in `FRB_DART_LOAD_EXTERNAL_LIBRARY_NATIVE_LIB_DIR`, or
/// next to the executable; `scripts/build-app.sh` builds the library and
/// puts it where the bundle finds it.
class FfiBackend implements Backend {
  /// Load the native library. Throws when it is not installed yet.
  Future<void> init() => RustLib.init();

  @override
  bool firstRunNeeded() => api.firstRunNeeded();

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
  List<String> revokeAllAccess() => api.revokeAllAccess();

  @override
  InvitationInfo shareComputer({required bool protected}) =>
      api.shareComputer(protected: protected);

  @override
  InvitationInfo newQrCode() => api.newQrCode();

  @override
  void connectComputer(String name) => api.connectComputer(name: name);

  @override
  void addComputer(String invitation, String? words) =>
      api.addComputer(invitation: invitation, words: words);

  @override
  DaemonStatus daemonStatus() => api.daemonStatus();

  @override
  void startDaemon() => api.startDaemon();

  @override
  void stopDaemon() => api.stopDaemon();
}