//! Password protection with Windows DPAPI (machine scope).
//!
//! The panel encrypts, the service (LocalSystem) decrypts. Machine scope means
//! any process on this computer can decrypt, but the blob is useless if the
//! config file is copied to another machine. The config file itself is only
//! writable by administrators.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

/// Extra entropy so blobs from other apps cannot be swapped in.
#[cfg_attr(not(windows), allow(dead_code))]
const ENTROPY: &[u8] = b"WatchDogPro.v1";

#[cfg(windows)]
mod dpapi {
    use super::ENTROPY;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE,
        CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe { LocalFree(Some(HLOCAL(out.pbData as _))) };
        v
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| format!("CryptProtectData: {e}"))?;
            Ok(take(out))
        }
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
            .map_err(|e| format!("CryptUnprotectData: {e}"))?;
            Ok(take(out))
        }
    }
}

/// Encrypts a password and returns the base64 blob stored in config.json.
pub fn encrypt(plain: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        Ok(B64.encode(dpapi::protect(plain.as_bytes())?))
    }
    #[cfg(not(windows))]
    {
        let _ = plain;
        Err("password encryption is only available on Windows".into())
    }
}

/// Decrypts a blob produced by [`encrypt`].
pub fn decrypt(encoded: &str) -> Result<String, String> {
    let raw = B64
        .decode(encoded.trim())
        .map_err(|e| format!("invalid password blob: {e}"))?;
    #[cfg(windows)]
    {
        let plain = dpapi::unprotect(&raw)?;
        String::from_utf8(plain).map_err(|_| "password is not valid UTF-8".to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = raw;
        Err("password decryption is only available on Windows".into())
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn roundtrip() {
        let enc = super::encrypt("pässwörd").unwrap();
        assert_ne!(enc, "pässwörd");
        assert_eq!(super::decrypt(&enc).unwrap(), "pässwörd");
    }
}
