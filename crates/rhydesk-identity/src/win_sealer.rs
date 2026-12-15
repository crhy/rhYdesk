//! The Windows vault sealer (task rd29): the vault bytes are sealed with
//! DPAPI (`CryptProtectData` / `CryptUnprotectData`) so the stored identity
//! secret is never readable without this machine and this user account
//! (design section 03: "Keep private material in the OS key store or a locally
//! encrypted vault").
//!
//! DPAPI binds the blob to the account that sealed it and to that machine's
//! profile key, so another account, another machine or a copy of the file
//! elsewhere cannot open it. The honest limit: any process running as the same
//! user can unseal it, because DPAPI guards the file and not the account.
//! `docs/WINDOWS.md` states this rather than pretending the store is stronger.
//!
//! Hand-written `extern "system"` declarations, the same style as the session
//! crate's Win32 ffi: no wrapper crate, direct calls into the platform DLL,
//! signatures from the Windows SDK header `wincrypt.h`. Only this module is
//! built for `target_os = "windows"`, so nothing here links anywhere else.

use std::os::raw;

use crate::vault::{Sealer, VaultError};

/// One DPAPI blob (`DATA_BLOB`, wincrypt.h).
#[repr(C)]
struct DataBlob {
    length: u32,
    data: *mut u8,
}

/// Seal without ever showing a credential or unlock prompt
/// (`CRYPTPROTECT_UI_FORBIDDEN`, wincrypt.h). The machine-wide flag is
/// deliberately not set: the default binds the blob to this user account, which
/// is what the vault wants.
const UI_FORBIDDEN: u32 = 0x0001;

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        description: *const u16,
        entropy: *const DataBlob,
        reserved: *mut raw::c_void,
        prompt: *const raw::c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> raw::c_int;
    fn CryptUnprotectData(
        data_in: *const DataBlob,
        description: *mut *mut u16,
        entropy: *const DataBlob,
        reserved: *mut raw::c_void,
        prompt: *const raw::c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> raw::c_int;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(memory: *mut raw::c_void) -> *mut raw::c_void;
    fn GetLastError() -> u32;
}

/// The [`Sealer`] that seals and unseals the vault with DPAPI.
pub struct DpapiSealer;

impl Sealer for DpapiSealer {
    fn seal(&self, contents: &[u8]) -> Result<Vec<u8>, VaultError> {
        let data_in = blob(contents);
        let mut data_out = empty_blob();
        let ok = unsafe {
            CryptProtectData(
                &data_in,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                UI_FORBIDDEN,
                &mut data_out,
            )
        };
        finish("CryptProtectData", ok, &mut data_out)
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
        let data_in = blob(sealed);
        let mut data_out = empty_blob();
        // The description out-parameter is not wanted and stays null.
        let ok = unsafe {
            CryptUnprotectData(
                &data_in,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                UI_FORBIDDEN,
                &mut data_out,
            )
        };
        finish("CryptUnprotectData", ok, &mut data_out)
    }
}

/// The input blob. DPAPI copies the bytes; it never keeps or frees this one.
fn blob(input: &[u8]) -> DataBlob {
    DataBlob {
        length: input.len() as u32,
        data: input.as_ptr().cast_mut(),
    }
}

/// The output blob before the call: Windows allocates it.
fn empty_blob() -> DataBlob {
    DataBlob {
        length: 0,
        data: std::ptr::null_mut(),
    }
}

/// Take the blob a DPAPI call returned and free the memory it allocated. A
/// failure carries the Win32 error code, so the message says what actually
/// happened (no key, no profile, wrong account) instead of a bare "failed".
fn finish(call: &str, ok: raw::c_int, data_out: &mut DataBlob) -> Result<Vec<u8>, VaultError> {
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(VaultError::SecureStorage(format!(
            "{call} failed with Win32 error {code}"
        )));
    }
    if data_out.data.is_null() {
        return Err(VaultError::SecureStorage(format!(
            "{call} returned no blob"
        )));
    }
    let sealed =
        unsafe { std::slice::from_raw_parts(data_out.data, data_out.length as usize).to_vec() };
    unsafe {
        LocalFree(data_out.data.cast::<raw::c_void>());
    }
    Ok(sealed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer the size of the vault file: a version byte and the two secrets.
    fn vault_shaped_bytes() -> Vec<u8> {
        let mut contents = vec![2u8];
        contents.extend((0..64u32).map(|index| index.wrapping_mul(31) as u8));
        contents
    }

    /// Design section 03: the stored secret is kept in the OS key store. DPAPI
    /// round-trips the exact vault bytes.
    #[test]
    fn dpapi_round_trips_the_exact_vault_bytes() {
        let contents = vault_shaped_bytes();
        let sealed = DpapiSealer.seal(&contents).unwrap();
        assert_eq!(DpapiSealer.unseal(&sealed).unwrap(), contents);
    }

    /// The sealed file carries no plaintext: the secrets are not readable in it.
    #[test]
    fn the_sealed_blob_holds_no_plaintext() {
        let contents = vault_shaped_bytes();
        let sealed = DpapiSealer.seal(&contents).unwrap();
        assert!(!sealed
            .windows(contents.len())
            .any(|window| window == contents));
    }

    /// Bytes DPAPI did not produce are refused, never read as a vault: the
    /// install re-initializes rather than pairing on garbage.
    #[test]
    fn bytes_dpapi_did_not_produce_are_refused() {
        assert!(matches!(
            DpapiSealer.unseal(b"not a dpapi blob"),
            Err(VaultError::SecureStorage(_))
        ));
    }
}
