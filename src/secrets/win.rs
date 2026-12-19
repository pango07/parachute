//! The key in Windows Credential Manager, as a generic credential for this
//! user on this PC.

use anyhow::Context;
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW};
use windows::core::{HSTRING, PWSTR};

const TARGET: &str = "Parachute/OpenAI";
const USER: &str = "openai";

pub const LOCATION: &str = "Windows Credential Manager (generic credential “Parachute/OpenAI”)";

pub fn load() -> Option<String> {
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    if let Err(e) = unsafe { CredReadW(&HSTRING::from(TARGET), CRED_TYPE_GENERIC, None, &mut credential) } {
        if e.code() != ERROR_NOT_FOUND.to_hresult() {
            tracing::warn!("could not read the key from Credential Manager: {e}");
        }
        return None;
    }
    let blob = unsafe {
        let c = &*credential;
        let blob = if c.CredentialBlob.is_null() { Vec::new() } else { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec() };
        CredFree(credential.cast());
        blob
    };
    decode(&blob)
}

pub fn save(key: &str) -> anyhow::Result<()> {
    let mut target = wide(TARGET);
    let mut user = wide(USER);
    let mut blob = encode(key.trim());
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        UserName: PWSTR(user.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    unsafe { CredWriteW(&credential, 0) }.context("save to Credential Manager")
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// UTF-16, as Credential Manager and `cmdkey` store a password, so a key
/// entered there by hand reads back the same.
fn encode(key: &str) -> Vec<u8> {
    key.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Reads UTF-16 and, for a credential some other tool wrote, UTF-8: an API
/// key is ASCII, so only UTF-16 has zero bytes in it.
fn decode(blob: &[u8]) -> Option<String> {
    let text = if blob.contains(&0) && blob.len().is_multiple_of(2) {
        let units: Vec<u16> = blob.as_chunks::<2>().0.iter().map(|&b| u16::from_le_bytes(b)).collect();
        String::from_utf16(&units).ok()?
    } else {
        String::from_utf8(blob.to_vec()).ok()?
    };
    let key = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!key.is_empty()).then(|| key.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_reads_back_as_it_was_stored() {
        let key = "sk-proj-AbC123_xyz";
        assert_eq!(decode(&encode(key)).as_deref(), Some(key));
    }

    #[test]
    fn a_key_stored_as_utf8_or_with_a_terminator_still_reads() {
        assert_eq!(decode(b"sk-abc").as_deref(), Some("sk-abc"));
        let mut terminated = encode("sk-abc");
        terminated.extend([0, 0]);
        assert_eq!(decode(&terminated).as_deref(), Some("sk-abc"));
    }

    #[test]
    fn an_empty_credential_is_no_key() {
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&encode("  ")), None);
    }
}
