//! The Flutter FFI bridge (task rd14): the desktop app talks to the same
//! backend the CLI and the two-VM gate exercise — [`rhydesk_directory`],
//! [`rhydesk_status`], [`rhydesk_invite`], [`rhydesk_identity`] and the
//! `rhydesk`/`rhydeskd` binaries — with no logic in Dart.
//!
//! Every exported function is a synchronous [`flutter_rust_bridge`] call. The
//! data directory defaults to the daemon's ([`rhydesk_daemon::data_dir`]);
//! tests call the `_in` variants against throwaway directories, so no test
//! touches the real install or sleeps.

mod api;
mod flows;
mod frb_generated; /* AUTO INJECTED BY flutter_rust_bridge. */
#[cfg(target_os = "android")]
mod keystore;
mod machine;
// The enrollment integration test (issue #27) drives the wallet join flow and
// the mesh-join client against a real loopback owner, so both are reachable.
pub mod meshjoin;
mod session;
mod spawn;
mod startup;
mod viewerlog;
pub mod wallet;

#[cfg(test)]
pub(crate) use viewerlog::viewerlog_test_device_id;

pub use api::{
    add_computer, cancel_mesh_invite, complete_first_run, complete_first_run_in, connect_computer,
    daemon_status, first_run_needed, forget_computer, list_access, list_computers,
    list_mesh_phones, machine_info, mesh_status, new_qr_code, rename_computer, revoke_access,
    revoke_all_access, revoke_mesh_phone, search_computers, set_android_data_dir,
    set_incoming_enabled, set_notify_connected, set_pinned, set_theme, set_unattended,
    share_computer, start_daemon, stop_daemon, update_computer_route, AccessRow, ComputerRow,
    DaemonStatus, FfiError, InvitationInfo, MachineInfo, MeshPhoneRow, MeshStatus,
};
pub use flows::{
    answer_sharing, cancel_pairing, daemon_ui_answer, daemon_ui_state, daemon_ui_stop_sharing,
    pair_status, share_status, start_pairing, start_sharing, ClaimInfo, ConsentPrompt, PairState,
    ShareState, StripInfo, UiState,
};
pub use machine::{MachineConfig, ThemeChoice};
pub use session::{
    disconnect_session, session_button, session_clipboard_send_local, session_clipboard_set,
    session_clipboard_take_remote, session_frame, session_key, session_pointer_move,
    session_scroll, session_status, session_text, FrameImage, SessionState,
};
pub use startup::{set_startup_enabled, startup_status, StartupStatus};
pub use viewerlog::{viewer_heartbeat, viewer_init, viewer_log, viewer_log_path};
pub use wallet::{
    forward_invitation, wallet_add_file, wallet_add_qr, wallet_import_file, wallet_import_qr,
    wallet_link_approve, wallet_link_cancel, wallet_link_join, wallet_link_start,
    wallet_link_status, wallet_list, wallet_remove, wallet_rename, wallet_send, wallet_wipe,
    ImportInfo, LinkState, SendInfo, WalletAdded, WalletRow, WalletSendRequest,
};

/// Tests only: point every data-directory call at a throwaway directory.
#[doc(hidden)]
pub fn set_data_dir_override(path: Option<std::path::PathBuf>) {
    machine::set_data_dir_override(path);
}
