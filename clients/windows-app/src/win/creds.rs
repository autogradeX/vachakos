//! API keys in Windows Credential Manager (generic credentials named
//! `VachakOS/<ACCOUNT>`, this user only). The app never writes a key to a
//! file, a log or the registry.

use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{PCWSTR, PWSTR};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn target(account: &str) -> Vec<u16> {
    wide(&format!("VachakOS/{account}"))
}

/// The saved key, or None.
pub fn read(account: &str) -> Option<String> {
    let name = target(account);
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `cred` is filled by the system and freed with CredFree below;
    // the blob is read within its reported size.
    unsafe {
        CredReadW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred).ok()?;
        if cred.is_null() {
            return None;
        }
        let c = &*cred;
        let bytes = if c.CredentialBlob.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
        };
        let key = String::from_utf8_lossy(bytes).trim().to_string();
        CredFree(cred as *const _);
        (!key.is_empty()).then_some(key)
    }
}

pub fn saved(account: &str) -> bool {
    read(account).is_some()
}

/// Save a key; an empty one removes the entry.
pub fn write(account: &str, key: &str) -> Result<(), String> {
    let key = key.trim();
    let mut name = target(account);
    if key.is_empty() {
        // SAFETY: a null-terminated name of our own entry.
        unsafe {
            let _ = CredDeleteW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None);
        }
        return Ok(());
    }
    let mut user = wide("VachakOS");
    let mut blob = key.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: every pointer in `cred` outlives the call.
    unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("could not save the key: {e}"))
}
