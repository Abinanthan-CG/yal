//! Per-user Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) secret store.
//!
//! Stores optional BYOK API keys encrypted with the current Windows user's DPAPI key
//! in `%LOCALAPPDATA%\yal\secrets.dpapi` — strictly outside `settings.json` and
//! `tc-backup`'s allowlist so credentials are never written in plaintext or exported.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

/// Process-wide lock serializing read-modify-write operations on `secrets.dpapi`.
static SECRETS_LOCK: Mutex<()> = Mutex::new(());
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII guard that securely zeros and frees buffers allocated by `CryptProtectData` /
/// `CryptUnprotectData`.
struct OwnedLocalBlob {
    blob: CRYPT_INTEGER_BLOB,
    wipe_on_drop: bool,
}

impl Drop for OwnedLocalBlob {
    fn drop(&mut self) {
        if !self.blob.pbData.is_null() {
            if self.wipe_on_drop && self.blob.cbData > 0 {
                // SAFETY: `pbData` is valid and writable for `cbData` bytes; volatile writes
                // prevent the optimizer from eliding zeroing of decrypted secret material.
                unsafe {
                    for i in 0..(self.blob.cbData as usize) {
                        std::ptr::write_volatile(self.blob.pbData.add(i), 0);
                    }
                }
            }
            // SAFETY: `pbData` was allocated by `CryptProtectData` or `CryptUnprotectData`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.blob.pbData.cast())));
            }
        }
    }
}

/// Encrypt a UTF-8 string using the current Windows user's DPAPI key.
pub fn protect_string(plaintext: &str) -> Result<Vec<u8>, String> {
    let mut input_bytes = plaintext.as_bytes().to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input_bytes.len())
            .map_err(|_| "secret exceeds DPAPI size limit".to_string())?,
        pbData: input_bytes.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `in_blob` points to valid bytes for the duration of the call; `out_blob` receives
    // a `LocalAlloc`-owned buffer wrapped in `OwnedLocalBlob` immediately after success.
    let res = unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    // Zero our temporary plaintext copy regardless of success.
    for b in &mut input_bytes {
        // SAFETY: `b` is a valid mutable reference inside `input_bytes`.
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    res.map_err(|e| format!("CryptProtectData failed: {e}"))?;

    let guard = OwnedLocalBlob {
        blob: out_blob,
        wipe_on_drop: false,
    };
    let len = guard.blob.cbData as usize;
    if guard.blob.pbData.is_null() || len == 0 {
        return Err("CryptProtectData returned an empty buffer".to_string());
    }
    // SAFETY: `guard.blob.pbData` is non-null and initialized for `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(guard.blob.pbData, len) }.to_vec();
    Ok(bytes)
}

/// Decrypt a DPAPI ciphertext blob previously created by [`protect_string`].
pub fn unprotect_string(ciphertext: &[u8]) -> Result<String, String> {
    if ciphertext.is_empty() {
        return Err("DPAPI ciphertext is empty".to_string());
    }
    let mut input_bytes = ciphertext.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input_bytes.len())
            .map_err(|_| "ciphertext exceeds DPAPI size limit".to_string())?,
        pbData: input_bytes.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `in_blob` points to valid bytes; `out_blob` is immediately wrapped in `OwnedLocalBlob`.
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;
    }
    let guard = OwnedLocalBlob {
        blob: out_blob,
        wipe_on_drop: true,
    };
    let len = guard.blob.cbData as usize;
    if guard.blob.pbData.is_null() {
        return Ok(String::new());
    }
    // SAFETY: `guard.blob.pbData` is non-null and valid for `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(guard.blob.pbData, len) }.to_vec();
    String::from_utf8(bytes).map_err(|e| format!("decrypted secret was not valid UTF-8: {e}"))
}

/// Default per-machine/per-user local secrets file (`%LOCALAPPDATA%\yal\secrets.dpapi`).
pub fn default_secrets_path() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(base) => PathBuf::from(base).join("yal").join("secrets.dpapi"),
        // `cache_dir` already ends with `yal` (or `yal\cache`).
        None => crate::paths::windows_paths()
            .cache_dir
            .join("secrets.dpapi"),
    }
}

fn read_secret_map_strict(path: &Path) -> Result<BTreeMap<String, String>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<BTreeMap<String, String>>(&raw)
            .map_err(|e| format!("secrets store is corrupted: {e}")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(err) => Err(format!("could not read secrets store: {err}")),
    }
}

fn read_secret_map_best_effort(path: &Path) -> BTreeMap<String, String> {
    read_secret_map_strict(path).unwrap_or_default()
}

fn write_secret_map(path: &Path, map: &BTreeMap<String, String>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create secrets directory: {e}"))?;
    }
    let json =
        serde_json::to_string_pretty(map).map_err(|e| format!("serialize secrets failed: {e}"))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("dpapi.{}.{seq}.tmp", std::process::id()));
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|e| format!("create temp secrets failed: {e}"))?;
        file.write_all(json.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("write temp secrets failed: {e}"))?;
    }

    let wide_src: Vec<u16> = tmp
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let wide_dst: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Both paths are valid null-terminated UTF-16 strings; `MOVEFILE_REPLACE_EXISTING`
    // atomically replaces `path` without a delete-then-rename window.
    let res = unsafe {
        MoveFileExW(
            PCWSTR(wide_src.as_ptr()),
            PCWSTR(wide_dst.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(err) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("replace secrets failed: {err}"));
    }
    Ok(())
}

/// Save a DPAPI-encrypted secret under `key` inside `path`. Passing an empty string deletes `key`.
pub fn set_secret_at(path: &Path, key: &str, value: &str) -> Result<(), String> {
    let _guard = SECRETS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut map = read_secret_map_strict(path)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        map.remove(key);
    } else {
        let protected = protect_string(trimmed)?;
        map.insert(key.to_string(), BASE64.encode(protected));
    }
    write_secret_map(path, &map)
}

/// Read and decrypt a DPAPI-protected secret for `key` from `path`.
pub fn get_secret_at(path: &Path, key: &str) -> Option<String> {
    let _guard = SECRETS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = read_secret_map_best_effort(path);
    let encoded = map.get(key)?;
    let bytes = BASE64.decode(encoded).ok()?;
    unprotect_string(&bytes).ok().filter(|s| !s.is_empty())
}

/// Check whether a non-empty secret entry exists for `key` without decrypting it.
pub fn has_secret_at(path: &Path, key: &str) -> bool {
    let _guard = SECRETS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = read_secret_map_best_effort(path);
    map.get(key).is_some_and(|v| !v.trim().is_empty())
}

/// Save a DPAPI-encrypted secret in YAL's default `%LOCALAPPDATA%\yal\secrets.dpapi`.
pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
    set_secret_at(&default_secrets_path(), key, value)
}

/// Read and decrypt a DPAPI-protected secret from YAL's default `%LOCALAPPDATA%\yal\secrets.dpapi`.
pub fn get_secret(key: &str) -> Option<String> {
    get_secret_at(&default_secrets_path(), key)
}

/// Return `true` when `key` has a saved secret in YAL's default `%LOCALAPPDATA%\yal\secrets.dpapi`.
pub fn has_secret(key: &str) -> bool {
    has_secret_at(&default_secrets_path(), key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_secret_store_round_trips_and_never_writes_plaintext() {
        let dir = std::env::temp_dir().join(format!("yal-dpapi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("secrets.dpapi");

        let secret = "sk-test-yal-secret-987654321:fx";
        set_secret_at(&path, "translate.deepl.apiKey", secret).unwrap();
        assert!(has_secret_at(&path, "translate.deepl.apiKey"));

        // Raw file on disk must never contain the plaintext key.
        let disk = std::fs::read_to_string(&path).unwrap();
        assert!(!disk.contains(secret));

        // Round-trip decrypt recovers the exact key.
        assert_eq!(
            get_secret_at(&path, "translate.deepl.apiKey").as_deref(),
            Some(secret)
        );

        // Clearing with empty value deletes the entry.
        set_secret_at(&path, "translate.deepl.apiKey", "").unwrap();
        assert!(!has_secret_at(&path, "translate.deepl.apiKey"));
        assert!(get_secret_at(&path, "translate.deepl.apiKey").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
