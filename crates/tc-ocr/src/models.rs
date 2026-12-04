//! Pinned Apache-2.0 `PP-OCRv6 Small` ONNX artifact descriptors and SHA-256 verification.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// One pinned model artifact downloaded on demand into YAL's local models directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelArtifact {
    pub file_name: &'static str,
    pub expected_bytes: u64,
    pub sha256: &'static str,
    pub urls: &'static [&'static str],
}

/// Official Apache-2.0 `PP-OCRv6 Small` text detection model (`9.4 MiB`).
pub const DET_ARTIFACT: ModelArtifact = ModelArtifact {
    file_name: "pp-ocrv6_small_det.onnx",
    expected_bytes: 9_880_512,
    sha256: "d73e0058b7a8086bbd57f3d10b8bcd4ff95363f67e06e2762b5e814fe9c9410e",
    urls: &[
        "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_det_onnx/resolve/main/inference.onnx",
        "https://github.com/GreatV/oar-ocr/releases/download/v0.7.0/pp-ocrv6_small_det.onnx",
    ],
};

/// Official Apache-2.0 `PP-OCRv6 Small` text recognition model (`20.2 MiB`, 50 languages).
pub const REC_ARTIFACT: ModelArtifact = ModelArtifact {
    file_name: "pp-ocrv6_small_rec.onnx",
    expected_bytes: 21_159_378,
    sha256: "5435fd747c9e0efe15a96d0b378d5bd157e9492ed8fd80edf08f30d02fa24634",
    urls: &[
        "https://huggingface.co/PaddlePaddle/PP-OCRv6_small_rec_onnx/resolve/main/inference.onnx",
        "https://github.com/GreatV/oar-ocr/releases/download/v0.7.0/pp-ocrv6_small_rec.onnx",
    ],
};

/// Matching `PP-OCRv6 Small` 18,708-character dictionary (`73 KiB`).
pub const DICT_ARTIFACT: ModelArtifact = ModelArtifact {
    file_name: "ppocrv6_dict.txt",
    expected_bytes: 74_947,
    sha256: "b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d",
    urls: &["https://github.com/GreatV/oar-ocr/releases/download/v0.7.0/ppocrv6_dict.txt"],
};

/// All required artifacts for `PP-OCRv6 Small`.
pub const PP_OCRV6_SMALL_ARTIFACTS: [ModelArtifact; 3] =
    [DET_ARTIFACT, REC_ARTIFACT, DICT_ARTIFACT];

/// Resolved local paths for the `PP-OCRv6 Small` detector, recognizer, and dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPaths {
    pub det: PathBuf,
    pub rec: PathBuf,
    pub dict: PathBuf,
}

impl ModelPaths {
    /// Resolve all three artifact paths inside `models_dir`.
    pub fn in_dir(models_dir: &Path) -> Self {
        Self {
            det: models_dir.join(DET_ARTIFACT.file_name),
            rec: models_dir.join(REC_ARTIFACT.file_name),
            dict: models_dir.join(DICT_ARTIFACT.file_name),
        }
    }

    /// Fast metadata check confirming all three model files exist with their exact expected byte sizes.
    pub fn is_ready(&self) -> bool {
        let checks = [
            (&self.det, DET_ARTIFACT.expected_bytes),
            (&self.rec, REC_ARTIFACT.expected_bytes),
            (&self.dict, DICT_ARTIFACT.expected_bytes),
        ];
        checks.iter().all(|(path, expected)| {
            std::fs::metadata(path)
                .map(|meta| meta.is_file() && meta.len() == *expected)
                .unwrap_or(false)
        })
    }
}

/// Errors encountered while verifying or fetching local OCR model weights.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("failed to create models directory: {0}")]
    CreateDir(String),
    #[error("failed to download `{file}`: {reason}")]
    Download { file: String, reason: String },
    #[error("size mismatch for `{file}`: expected {expected} bytes, got {actual}")]
    SizeMismatch {
        file: String,
        expected: u64,
        actual: u64,
    },
    #[error("SHA-256 mismatch for `{file}`: expected {expected}, got {actual}")]
    DigestMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    #[error("I/O error for `{file}`: {reason}")]
    Io { file: String, reason: String },
}

/// Verify that `path` exists, has exact length `expected_bytes`, and matches `expected_sha256`
/// (lowercase hex) using a streaming 64 KiB read buffer.
pub fn verify_file_sha256(
    path: &Path,
    expected_bytes: u64,
    expected_sha256: &str,
) -> Result<(), ModelError> {
    let file_label = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let meta = std::fs::metadata(path).map_err(|err| ModelError::Io {
        file: file_label.clone(),
        reason: err.to_string(),
    })?;
    if meta.len() != expected_bytes {
        return Err(ModelError::SizeMismatch {
            file: file_label,
            expected: expected_bytes,
            actual: meta.len(),
        });
    }

    let mut file = File::open(path).map_err(|err| ModelError::Io {
        file: file_label.clone(),
        reason: err.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|err| ModelError::Io {
            file: file_label.clone(),
            reason: err.to_string(),
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(ModelError::DigestMismatch {
            file: file_label,
            expected: expected_sha256.to_ascii_lowercase(),
            actual,
        });
    }
    Ok(())
}

/// Ensure all three `PP-OCRv6 Small` artifacts exist and pass exact SHA-256 verification inside
/// `models_dir`, invoking `download(url, tmp_path, max_bytes)` for any missing or corrupt file.
pub fn ensure_models_with<F>(models_dir: &Path, mut download: F) -> Result<ModelPaths, ModelError>
where
    F: FnMut(&str, &Path, usize) -> Result<(), String>,
{
    std::fs::create_dir_all(models_dir).map_err(|err| ModelError::CreateDir(err.to_string()))?;

    for artifact in PP_OCRV6_SMALL_ARTIFACTS {
        let dest = models_dir.join(artifact.file_name);
        if dest.is_file()
            && verify_file_sha256(&dest, artifact.expected_bytes, artifact.sha256).is_ok()
        {
            continue;
        }
        // Remove any corrupt or truncated leftover before fetching cleanly.
        let _ = std::fs::remove_file(&dest);

        let max_bytes = (artifact.expected_bytes as usize).saturating_add(1024 * 1024);
        let tmp = models_dir.join(format!("{}.download", artifact.file_name));
        let mut last_err: Option<ModelError> = None;
        let mut downloaded_ok = false;

        for &url in artifact.urls {
            let _ = std::fs::remove_file(&tmp);
            match download(url, &tmp, max_bytes) {
                Ok(()) => {
                    match verify_file_sha256(&tmp, artifact.expected_bytes, artifact.sha256) {
                        Ok(()) => {
                            if let Err(err) = std::fs::rename(&tmp, &dest) {
                                let _ = std::fs::remove_file(&tmp);
                                last_err = Some(ModelError::Io {
                                    file: artifact.file_name.to_string(),
                                    reason: err.to_string(),
                                });
                                continue;
                            }
                            downloaded_ok = true;
                            break;
                        }
                        Err(verify_err) => {
                            let _ = std::fs::remove_file(&tmp);
                            last_err = Some(verify_err);
                        }
                    }
                }
                Err(reason) => {
                    let _ = std::fs::remove_file(&tmp);
                    last_err = Some(ModelError::Download {
                        file: artifact.file_name.to_string(),
                        reason,
                    });
                }
            }
        }

        if !downloaded_ok {
            return Err(last_err.unwrap_or_else(|| ModelError::Download {
                file: artifact.file_name.to_string(),
                reason: "no download URLs configured".to_string(),
            }));
        }
    }

    Ok(ModelPaths::in_dir(models_dir))
}
