//! Launching the existing `rhydesk` and `rhydeskd` binaries. The app never
//! reimplements pairing, connecting or hosting: it spawns the same programs
//! the gate and the CLI use. Resolution order: `$RHYDESK_BIN_DIR/<name>`,
//! then the `bin` directory beside the running executable (`<exe_dir>/bin`,
//! `<exe_dir>/../bin`), then `<name>` on `PATH` (task rd46d).

#[cfg(not(target_os = "android"))]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use crate::FfiError;

/// Windows gives every console program it starts a terminal window of its
/// own. The app starts `rhydesk` (Share, Add) and `rhydeskd` in the background,
/// so it asks for no window (issue #18: a blank terminal opened beside the QR).
/// Everywhere else this does nothing.
pub(crate) fn no_console(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// CREATE_NO_WINDOW from the Win32 process-creation flags.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// The environment variable naming a directory that holds the binaries.
#[cfg(not(target_os = "android"))]
pub const BIN_DIR_VAR: &str = "RHYDESK_BIN_DIR";

/// The shape of the process spawner, overridable in tests.
pub type Spawner = dyn Fn(PathBuf, Vec<String>) -> std::io::Result<Child> + Send + Sync;

/// A spawned program with its stdio piped to the app (task rd15): the app
/// reads the flow's lines from stdout, writes the host's answer to stdin and
/// kills the process to cancel every outstanding invitation at once.
pub struct PipedChild {
    /// The running process.
    pub child: Child,
    /// The program's stdin.
    pub stdin: ChildStdin,
    /// The program's stdout.
    pub stdout: ChildStdout,
    /// The program's stderr, where `error: <msg>` lands.
    pub stderr: ChildStderr,
}

/// The shape of the piped spawner, overridable in tests.
pub type PipedSpawner = dyn Fn(PathBuf, Vec<String>) -> std::io::Result<PipedChild> + Send + Sync;

/// Serializes the tests that read or write the process environment.
#[cfg(test)]
pub static ENV_LOCK: Mutex<()> = Mutex::new(());

static SPAWN_OVERRIDE: Mutex<Option<Box<Spawner>>> = Mutex::new(None);
static PIPED_OVERRIDE: Mutex<Option<Box<PipedSpawner>>> = Mutex::new(None);

/// Tests only: replace the real process spawn with a recorder. The recorders
/// live in the Unix-only tests (they drive fake /bin/sh binaries), so on other
/// platforms the setter would be dead code.
#[cfg(all(test, unix))]
pub fn set_spawn_override(override_fn: Option<Box<Spawner>>) {
    *SPAWN_OVERRIDE.lock().unwrap() = override_fn;
}

/// Tests only: replace the real piped spawn with a recorder. Unix-only for the
/// same reason as [`set_spawn_override`].
#[cfg(all(test, unix))]
pub fn set_piped_override(override_fn: Option<Box<PipedSpawner>>) {
    *PIPED_OVERRIDE.lock().unwrap() = override_fn;
}

/// Resolve one binary: `$RHYDESK_BIN_DIR/<name>` first, then the `bin`
/// directory beside the running executable, then `PATH`. Windows
/// executables carry `.exe` and `PATH` separates on `;`, so the name is
/// spelled for the platform and the list is split on its separator (task
/// rd29). On Android there are no rhYdesk programs to resolve: the phone
/// does everything in-process, and a spawn-based call names that plainly.
pub(crate) fn resolve_binary(name: &str) -> Result<PathBuf, FfiError> {
    #[cfg(target_os = "android")]
    {
        let _ = name;
        return Err(FfiError::new(
            "this action runs on the computer; the phone does it in the app",
        ));
    }
    #[cfg(not(target_os = "android"))]
    {
        // A failed current_exe() leaves no exe-adjacent candidates; the
        // environment variable and PATH still work.
        let current_exe = std::env::current_exe().unwrap_or_default();
        resolve_binary_from(name, &current_exe)
    }
}

/// The program name as this platform spells it: `.exe` on Windows, no suffix
/// anywhere else.
#[cfg(not(target_os = "android"))]
fn program_name(name: &str) -> String {
    #[cfg(target_os = "windows")]
    let program = format!("{name}.exe");
    #[cfg(not(target_os = "windows"))]
    let program = name.to_string();
    program
}

/// Resolve one binary relative to the running executable:
/// `$RHYDESK_BIN_DIR/<name>` first, then `<exe_dir>/bin/<name>` and
/// `<exe_dir>/../bin/<name>` - the bundle's layout, where the CLI and the
/// daemon ship in a `bin` directory beside the app (the installer puts the
/// app in `<root>` and the zip in `<root>/app`, so both shapes are covered)
/// - then `<name>` on `PATH` (task rd46d, issue #4: the installed app found
///   nothing when `RHYDESK_BIN_DIR` never reached its shell).
///
/// A candidate that is the running executable itself is skipped: the Flutter
/// app and the CLI share the name `rhydesk.exe`, and the lookup must never
/// resolve to the app. The running executable's path is a parameter, so the
/// rule is testable without touching what `current_exe()` reports.
#[cfg(not(target_os = "android"))]
fn resolve_binary_from(name: &str, current_exe: &Path) -> Result<PathBuf, FfiError> {
    let program = program_name(name);
    let running = std::fs::canonicalize(current_exe).ok();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = std::env::var(BIN_DIR_VAR) {
        if !dir.is_empty() {
            candidates.push(Path::new(&dir).join(&program));
        }
    }
    if let Some(exe_dir) = current_exe.parent() {
        candidates.push(exe_dir.join("bin").join(&program));
        if let Some(grandparent) = exe_dir.parent() {
            candidates.push(grandparent.join("bin").join(&program));
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        #[cfg(target_os = "windows")]
        let separator = ';';
        #[cfg(not(target_os = "windows"))]
        let separator = ':';
        for dir in path.split(separator) {
            if dir.is_empty() {
                continue;
            }
            candidates.push(Path::new(dir).join(&program));
        }
    }
    for candidate in candidates {
        if !is_executable(&candidate) {
            continue;
        }
        if let Some(running) = &running {
            if std::fs::canonicalize(&candidate).ok().as_ref() == Some(running) {
                continue;
            }
        }
        return Ok(candidate);
    }
    Err(FfiError::new(format!(
        "{name} not found: set {BIN_DIR_VAR} to the directory with the rhYdesk binaries"
    )))
}

#[cfg(not(target_os = "android"))]
fn is_executable(path: &Path) -> bool {
    path.is_file() && {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path)
                .map(|meta| meta.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}

/// Spawn `program` with `args`, honouring the test override.
pub(crate) fn spawn(program: PathBuf, args: Vec<String>) -> Result<Child, FfiError> {
    if let Some(custom) = SPAWN_OVERRIDE.lock().unwrap().as_ref() {
        return custom(program, args).map_err(FfiError::new);
    }
    no_console(Command::new(program).args(args))
        .spawn()
        .map_err(FfiError::new)
}

/// Spawn `program` with `args` and every stream piped, honouring the test
/// override. The app drives the live flows through this: it reads the CLI's
/// lines, answers the host prompt on stdin and kills the process to cancel.
pub(crate) fn spawn_piped(program: PathBuf, args: Vec<String>) -> Result<PipedChild, FfiError> {
    if let Some(custom) = PIPED_OVERRIDE.lock().unwrap().as_ref() {
        return custom(program, args).map_err(FfiError::new);
    }
    let mut child = no_console(Command::new(program).args(args))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(FfiError::new)?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| FfiError::new("no stdin pipe"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FfiError::new("no stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FfiError::new("no stderr pipe"))?;
    Ok(PipedChild {
        child,
        stdin,
        stdout,
        stderr,
    })
}

// Unix-only like the spawn recorders above: the harness writes its fake
// binary through /bin/sh and checks the plain name. The Windows spelling
// of the same rule has its own test in `windows_tests`.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn resolution_prefers_the_bin_dir_then_path() {
        let _lock = super::ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("rhydesk-ffi-bin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("rhydesk-fake");
        // Written through a short-lived /bin/sh subprocess (task rd40b): a
        // parallel test's fork inherits every open fd (CLOEXEC only applies
        // at execve), and execve of a file a process still holds open for
        // writing fails with ETXTBSY. The write, sync, chmod and rename all
        // happen in the subprocess, so the test process never holds a write
        // fd on the fake binary.
        let staging = dir.join("rhydesk-fake.staging");
        {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let mut child = Command::new("/bin/sh")
                .arg("-c")
                .arg(r#"cat > "$1" && sync "$1" && chmod 755 "$1" && mv "$1" "$2""#)
                .arg("sh")
                .arg(&staging)
                .arg(&program)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
            drop(stdin);
            assert!(
                child.wait().unwrap().success(),
                "writing the fake binary {} failed",
                program.display()
            );
        }
        std::env::set_var(BIN_DIR_VAR, &dir);
        assert_eq!(resolve_binary("rhydesk-fake").unwrap(), program);
        std::env::remove_var(BIN_DIR_VAR);
        assert!(resolve_binary("rhydesk-fake").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// The resolution rule shared by every platform (task rd46d, issue #4): the
/// installed app must find the CLI and the daemon beside itself - the zip
/// layout and the installer layout - with no `RHYDESK_BIN_DIR` and an empty
/// `PATH`, and a candidate that is the running app itself is never the
/// answer (the app and the CLI share the name `rhydesk.exe`). The resolution
/// takes the running executable's path as an argument, so these tests never
/// mutate what `current_exe()` reports; only `RHYDESK_BIN_DIR`/`PATH` are
/// touched, under [`ENV_LOCK`] like every other env test here.
#[cfg(all(test, not(target_os = "android")))]
mod resolution_tests {
    use super::*;

    /// A fake program file: executable on every platform (a mode bit on
    /// Unix, the file itself on Windows, where executability is the
    /// extension).
    fn write_program(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn resolve_finds_the_cli_beside_the_app_without_the_env_var() {
        let _lock = ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("rhydesk-ffi-resolve-{}", std::process::id()));
        let saved_path = std::env::var("PATH").ok();
        std::env::remove_var(BIN_DIR_VAR);
        std::env::set_var("PATH", "");

        // The zip layout: the app exe lives in <root>/app, the CLI in
        // <root>/bin. With no environment variable and an empty PATH, the
        // app still finds the CLI beside itself.
        let zip_app = root.join("app").join(program_name("rhydesk"));
        write_program(&zip_app);
        let zip_cli = root.join("bin").join(program_name("rhydesk"));
        write_program(&zip_cli);
        assert_eq!(
            resolve_binary_from("rhydesk", &zip_app).unwrap(),
            zip_cli,
            "the zip layout must resolve the CLI in <root>/bin"
        );

        // The installer layout: the app exe lives in <root>, the CLI in
        // <root>/bin.
        let inst_app = root.join(program_name("rhydesk"));
        write_program(&inst_app);
        let inst_cli = root.join("bin").join(program_name("rhydesk"));
        write_program(&inst_cli);
        assert_eq!(
            resolve_binary_from("rhydesk", &inst_app).unwrap(),
            inst_cli,
            "the installer layout must resolve the CLI in <root>/bin"
        );

        if let Some(path) = saved_path {
            std::env::set_var("PATH", path);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resolve_never_returns_the_running_app() {
        let _lock = ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("rhydesk-ffi-selfexe-{}", std::process::id()));
        let saved_path = std::env::var("PATH").ok();
        std::env::remove_var(BIN_DIR_VAR);
        // The app exe itself, named rhydesk, is the only program and its
        // directory is on PATH: the answer must never be the running app.
        let app = root.join(program_name("rhydesk"));
        write_program(&app);
        std::env::set_var("PATH", &root);
        assert!(
            resolve_binary_from("rhydesk", &app).is_err(),
            "the running app itself is never the answer"
        );

        // With the real CLI beside it (the installer layout, same name),
        // the answer is the CLI in bin/, still never the app.
        let cli = root.join("bin").join(program_name("rhydesk"));
        write_program(&cli);
        assert_eq!(resolve_binary_from("rhydesk", &app).unwrap(), cli);

        if let Some(path) = saved_path {
            std::env::set_var("PATH", path);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// The Windows shape of the resolution rule (task rd29): the program name
/// carries `.exe`, the bin dir still wins over `PATH`, and `PATH` splits on
/// `;`. The fake program is a plain file here - Windows executability is
/// the extension, not a mode bit, and there is no ETXTBSY to write around.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn resolution_prefers_the_bin_dir_exe_then_path() {
        let _lock = super::ENV_LOCK.lock().unwrap();
        assert_eq!(program_name("rhydesk-fake"), "rhydesk-fake.exe");
        let dir = std::env::temp_dir().join(format!("rhydesk-ffi-bin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("rhydesk-fake.exe");
        std::fs::write(&program, b"").unwrap();
        std::env::set_var(BIN_DIR_VAR, &dir);
        assert_eq!(resolve_binary("rhydesk-fake").unwrap(), program);
        std::env::remove_var(BIN_DIR_VAR);
        let saved_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{};{saved_path}", dir.display()));
        assert_eq!(resolve_binary("rhydesk-fake").unwrap(), program);
        std::env::set_var("PATH", saved_path);
        assert!(resolve_binary("rhydesk-fake").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
