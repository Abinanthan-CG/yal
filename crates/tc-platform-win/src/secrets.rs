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

/// Securely zero a mutable byte slice using volatile writes and a compiler fence
/// so the optimizer cannot elide the wipe before deallocation.
pub fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf {
        // SAFETY: `b` is a valid mutable reference inside `buf`.
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

/// Securely zero a mutable UTF-16 slice using volatile writes and a compiler fence.
pub fn zeroize_u16_slice(buf: &mut [u16]) {
    for word in buf {
        // SAFETY: `word` is a valid mutable reference inside `buf`.
        unsafe {
            std::ptr::write_volatile(word, 0);
        }
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

/// Securely zero the backing UTF-8 buffer (including spare capacity) of a [`String`]
/// and clear its length.
pub fn zeroize_string(s: &mut String) {
    // SAFETY: `as_mut_vec` exposes the underlying buffer; we volatile-zero all
    // initialized bytes and all spare capacity slots (`MaybeUninit<u8>`) before
    // resetting `len` to 0, leaving a valid empty UTF-8 string.
    unsafe {
        let vec = s.as_mut_vec();
        zeroize_bytes(vec.as_mut_slice());
        for slot in vec.spare_capacity_mut() {
            std::ptr::write_volatile(slot.as_mut_ptr(), 0);
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
        vec.clear();
    }
}

/// RAII guard that removes a temporary file on drop unless explicitly dismissed
/// after an atomic `MoveFileExW` replacement succeeds.
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn dismiss(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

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
                std::sync::atomic::compiler_fence(Ordering::SeqCst);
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
    zeroize_bytes(&mut input_bytes);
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
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(err) => {
            let err_msg = format!("decrypted secret was not valid UTF-8: {}", err.utf8_error());
            let mut raw = err.into_bytes();
            zeroize_bytes(&mut raw);
            Err(err_msg)
        }
    }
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
    let mut tmp_guard = TempFileGuard::new(tmp.clone());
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
        return Err(format!("replace secrets failed: {err}"));
    }
    tmp_guard.dismiss();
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

    #[test]
    fn zeroize_helpers_and_temp_file_guard_wipe_secret_material_and_orphans() {
        let mut secret_str = "sk-live-super-secret-key".to_string();
        let old_addr = secret_str.as_ptr() as usize;
        let old_cap = secret_str.capacity();
        zeroize_string(&mut secret_str);
        assert!(secret_str.is_empty());
        assert_eq!(secret_str.capacity(), old_cap);
        assert_eq!(secret_str.as_ptr() as usize, old_addr);
        // Verify the underlying capacity bytes were zeroed in place using a fresh borrow
        // obtained after `zeroize_string` returns.
        let all_zero = unsafe {
            secret_str
                .as_mut_vec()
                .spare_capacity_mut()
                .iter()
                .all(|slot| slot.assume_init_read() == 0)
        };
        assert!(all_zero);

        let mut wide_buf: Vec<u16> = "secret-utf16".encode_utf16().collect();
        zeroize_u16_slice(&mut wide_buf);
        assert!(wide_buf.iter().all(|&w| w == 0));

        // Armed TempFileGuard removes orphaned temp file on drop; dismissed guard keeps it.
        let dir = std::env::temp_dir().join(format!("yal-tmp-guard-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let orphan_path = dir.join("orphan.tmp");
        std::fs::write(&orphan_path, b"temp").unwrap();
        {
            let _guard = TempFileGuard::new(orphan_path.clone());
        }
        assert!(!orphan_path.exists());

        let kept_path = dir.join("kept.tmp");
        std::fs::write(&kept_path, b"temp").unwrap();
        {
            let mut guard = TempFileGuard::new(kept_path.clone());
            guard.dismiss();
        }
        assert!(kept_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    mod prop_tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig {
                failure_persistence: None,
                cases: 256,
                ..ProptestConfig::default()
            })]

            #[test]
            fn prop_zeroize_wipes_bytes_u16s_and_strings(
                mut bytes in proptest::collection::vec(any::<u8>(), 0..=256),
                mut words in proptest::collection::vec(any::<u16>(), 0..=256),
                text in proptest::collection::vec(any::<char>(), 0..=128)
                    .prop_map(|cs| cs.into_iter().collect::<String>()),
                extra_cap in 0usize..=64,
                truncate_chars in 0usize..=64,
            ) {
                let bytes_len = bytes.len();
                zeroize_bytes(&mut bytes);
                prop_assert_eq!(bytes.len(), bytes_len);
                prop_assert!(bytes.iter().all(|&b| b == 0));

                let words_len = words.len();
                zeroize_u16_slice(&mut words);
                prop_assert_eq!(words.len(), words_len);
                prop_assert!(words.iter().all(|&w| w == 0));

                // Exercise both full strings and strings with residual non-zero tails
                // in spare capacity (after reserving extra capacity and/or truncating).
                let mut s = String::with_capacity(text.len() + extra_cap);
                s.push_str(&text);
                let byte_cut = s
                    .char_indices()
                    .nth(truncate_chars)
                    .map(|(idx, _)| idx)
                    .unwrap_or(s.len());
                s.truncate(byte_cut);

                let cap = s.capacity();
                let old_addr = s.as_ptr() as usize;
                zeroize_string(&mut s);
                prop_assert!(s.is_empty());
                prop_assert_eq!(s.capacity(), cap);
                prop_assert_eq!(s.as_ptr() as usize, old_addr);

                // SAFETY: `zeroize_string` volatile-wrote `0u8` across `0..cap`, and
                // `clear()` preserves the allocation without freeing or moving it.
                // Re-borrowing via `as_mut_vec().spare_capacity_mut()` after the mutable
                // call preserves valid pointer provenance.
                let all_zero = unsafe {
                    s.as_mut_vec()
                        .spare_capacity_mut()
                        .iter()
                        .all(|slot| slot.assume_init_read() == 0)
                };
                prop_assert!(all_zero);
            }
        }
    }
}
