//! The Android key store sealer (task rd27): the vault bytes are sealed by
//! `KeystoreVault` in the app (Kotlin, `AndroidKeyStore` AES-256-GCM) through
//! JNI, so the stored identity secret is never readable without the key
//! store's non-exportable wrapping key (design section 03).
//!
//! Kotlin's `System.loadLibrary("rhydesk_ffi")` loads this library before Dart
//! runs, so [`JNI_OnLoad`] captures the JavaVM and resolves the keystore class
//! there — the one place `FindClass` sees the app's class loader. Calls on
//! threads attached later reuse the cached class instead of looking it up
//! again, and a failed call clears its pending Java exception so it cannot
//! surface later as a stack-less crash. The plaintext only crosses into the
//! JVM inside the seal call and is never logged or stored by this module.

use std::sync::OnceLock;

use jni::objects::{GlobalRef, JByteArray, JString, JValue, JValueGen};
use jni::sys::{jint, JNI_ERR, JNI_VERSION_1_6};
use jni::{JNIEnv, JavaVM};

use rhydesk_identity::{Sealer, VaultError};

/// The JavaVM captured at load time.
static JAVA_VM: OnceLock<JavaVM> = OnceLock::new();

/// The KeystoreVault class, resolved once at load time and reused by every
/// call; a `GlobalRef` is valid across threads and needs no `FindClass`.
static JAVA_CLASS: OnceLock<GlobalRef> = OnceLock::new();

/// The Kotlin object that seals and unseals the vault.
const KEYSTORE_CLASS: &str = "dev/rhydesk/rhydesk/KeystoreVault";

/// JNI entry point: store the JavaVM and the keystore class, and return
/// `JNI_VERSION_1_6` — Android reads the return value as the library's JNI
/// version, so `JNI_OK` (0) makes `loadLibrary` fail the load.
///
/// # Safety
/// Called by the JVM when `System.loadLibrary` loads this library; `vm` is
/// the process's JavaVM and `reserved` is unused.
#[no_mangle]
pub unsafe extern "system" fn JNI_OnLoad(vm: JavaVM, _reserved: *mut std::ffi::c_void) -> jint {
    let Ok(mut env) = vm.attach_current_thread_permanently() else {
        return JNI_ERR;
    };
    let Ok(class) = env.find_class(KEYSTORE_CLASS) else {
        return JNI_ERR;
    };
    let global = match env.new_global_ref(class) {
        Ok(global) => global,
        Err(_) => return JNI_ERR,
    };
    // `env` is not used again, so its borrow of `vm` has ended and the VM can
    // be moved into the slot.
    if JAVA_VM.set(vm).is_err() {
        return JNI_ERR;
    }
    if JAVA_CLASS.set(global).is_ok() {
        JNI_VERSION_1_6
    } else {
        JNI_ERR
    }
}

/// The [`Sealer`] that calls the Android key store through JNI.
pub struct KeystoreSealer;

impl Sealer for KeystoreSealer {
    fn seal(&self, contents: &[u8]) -> Result<Vec<u8>, VaultError> {
        call_keystore("encrypt", contents)
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
        call_keystore("decrypt", sealed)
    }
}

/// One key store call: attach, call the static method on the cached class,
/// copy the byte array back.
fn call_keystore(method: &str, input: &[u8]) -> Result<Vec<u8>, VaultError> {
    let vm = JAVA_VM.get().ok_or_else(|| {
        VaultError::SecureStorage("the app has not loaded the key store bridge yet".into())
    })?;
    let class = JAVA_CLASS
        .get()
        .ok_or_else(|| VaultError::SecureStorage("the key store class is not loaded yet".into()))?;
    let mut guard = vm
        .attach_current_thread()
        .map_err(|error| VaultError::SecureStorage(error.to_string()))?;
    let env = &mut *guard;

    let arg: JByteArray = env
        .byte_array_from_slice(input)
        .map_err(|error| VaultError::SecureStorage(error.to_string()))?;
    let argument: jni::objects::JObject = arg.into();
    let result = env
        .call_static_method(class, method, "([B)[B", &[JValue::Object(&argument)])
        .map_err(|error| {
            // A failed call leaves its exception pending on the env; carry the
            // message into the error and clear it here so it cannot surface
            // later as a stack-less crash on the next JNI boundary.
            let detail = pending_exception_message(env);
            VaultError::SecureStorage(match detail {
                Some(message) => format!("the key store call failed: {message}"),
                None => error.to_string(),
            })
        })?;

    let JValueGen::Object(array) = result else {
        return Err(VaultError::SecureStorage(
            "the key store returned no value".into(),
        ));
    };
    let bytes: JByteArray = array.into();
    env.convert_byte_array(&bytes)
        .map_err(|error| VaultError::SecureStorage(error.to_string()))
}

/// The message of the pending Java exception, if there is one; the exception
/// is cleared either way so it cannot be delivered later.
fn pending_exception_message(env: &mut JNIEnv) -> Option<String> {
    let throwable = env.exception_occurred().ok()?;
    let message = env
        .call_method(&throwable, "getMessage", "()Ljava/lang/String;", &[])
        .ok()
        .and_then(|value| match value {
            JValueGen::Object(object) => Some(object),
            _ => None,
        })
        .filter(|object| !object.is_null())
        .and_then(|object| {
            let string: JString = object.into();
            env.get_string(&string)
                .ok()
                .map(|text| text.to_string_lossy().into_owned())
        });
    let _ = env.exception_clear();
    message
}
