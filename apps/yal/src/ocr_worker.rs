//! Ephemeral `yal.exe --ocr-worker` subprocess and warm IPC client for pure-Rust `PP-OCRv6 Small`.
//!
//! Running neural OCR inference inside a dedicated child process bound to a
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Win32 Job Object guarantees:
//! - **0.0 MiB idle tray RAM** in the resident `yal.exe` daemon (worker stays warm ~25 s for
//!   consecutive captures, then exits so Windows reclaims 100% of inference memory and threads).
//! - **Zero orphaned processes** if YAL quits or restarts while a worker is warm.
//! - **Zero temp image files on disk** — raw RGBA frames stream directly over anonymous pipes.

use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tc_ocr::{ensure_models_with, ModelPaths, NeuralOcrEngine};
use tc_platform_win::ChildJobGuard;

/// Win32 `CREATE_NO_WINDOW` creation flag so the worker subprocess never flashes a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Maximum raw RGBA payload accepted over the pipe (64 MiB — e.g. 4096×4096).
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
/// Maximum JSON response payload accepted over the pipe (4 MiB).
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// How long an idle worker stays warm for rapid back-to-back captures before exiting.
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(25);
/// Timeout per file when downloading ONNX model weights via WinHTTP.
const MODEL_DOWNLOAD_TIMEOUT_MS: i32 = 90_000;

/// Serialized per-line bounding box returned by `--ocr-worker` alongside plain text lines.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrBoxWire {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
    pub score: f32,
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkerResponse {
    ok: bool,
    #[serde(default)]
    lines: Vec<String>,
    #[serde(default)]
    boxes: Vec<OcrBoxWire>,
    #[serde(default)]
    error: Option<String>,
}

struct WarmWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    _job: Option<ChildJobGuard>,
    last_used: Instant,
    generation: u64,
}

impl Drop for WarmWorker {
    fn drop(&mut self) {
        // Close stdin first so `--ocr-worker` observes EOF and exits cleanly.
        let _ = self.stdin.take();
        // Give the worker a brief moment to exit cleanly; otherwise kill it.
        for _ in 0..10 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static WARM_WORKER: OnceLock<Mutex<Option<WarmWorker>>> = OnceLock::new();
static WORKER_GENERATION: AtomicU64 = AtomicU64::new(0);
static DOWNLOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn worker_slot() -> &'static Mutex<Option<WarmWorker>> {
    WARM_WORKER.get_or_init(|| Mutex::new(None))
}

fn download_lock() -> &'static Mutex<()> {
    DOWNLOAD_LOCK.get_or_init(|| Mutex::new(()))
}

/// Directory storing YAL's on-demand neural OCR model weights (`%APPDATA%\yal\models`).
pub fn models_dir() -> PathBuf {
    tc_platform_win::windows_paths().data_dir.join("models")
}

/// Fast non-network check confirming all three `PP-OCRv6 Small` files are present on disk.
pub fn neural_models_ready() -> bool {
    ModelPaths::in_dir(&models_dir()).is_ready()
}

/// Download (if missing/corrupt) and SHA-256 verify all `PP-OCRv6 Small` artifacts into `models_dir()`.
pub fn ensure_neural_models() -> Result<ModelPaths, String> {
    let _guard = download_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = models_dir();
    ensure_models_with(&dir, |url, tmp_path, max_bytes| {
        tc_platform_win::https_download_to_file(url, tmp_path, max_bytes, MODEL_DOWNLOAD_TIMEOUT_MS)
            .map(|_| ())
    })
    .map_err(|err| err.to_string())
}

/// Drop any warm `--ocr-worker` subprocess immediately (called on YAL shutdown).
pub fn shutdown_warm_worker() {
    if let Some(slot) = WARM_WORKER.get() {
        let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = guard.take();
    }
}

/// Recognize text lines from tightly-packed RGBA pixels via the ephemeral `yal.exe --ocr-worker`.
pub fn recognize_rgba_neural(
    models_dir: &Path,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<String>, String> {
    let resp = send_worker_request(models_dir, rgba, width, height)?;
    Ok(resp.lines)
}

/// Recognize text lines together with pixel bounding boxes via the ephemeral `yal.exe --ocr-worker`.
pub fn recognize_rgba_neural_boxes(
    models_dir: &Path,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<OcrBoxWire>, String> {
    let resp = send_worker_request(models_dir, rgba, width, height)?;
    Ok(resp.boxes)
}

fn send_worker_request(
    models_dir: &Path,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<WorkerResponse, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "image dimensions overflowed".to_string())?;
    if expected == 0 || rgba.len() != expected || expected > MAX_FRAME_BYTES {
        return Err("invalid RGBA frame for neural OCR".to_string());
    }

    // Retry once if a previously warm worker exited right before our request.
    for attempt in 0..2 {
        let mut guard = worker_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard = Some(spawn_worker(models_dir)?);
        }
        let worker = guard
            .as_mut()
            .ok_or_else(|| "OCR worker slot unexpectedly empty".to_string())?;
        match exchange_frame(worker, width, height, rgba) {
            Ok(response) => {
                worker.last_used = Instant::now();
                if response.ok {
                    return Ok(response);
                }
                return Err(response
                    .error
                    .unwrap_or_else(|| "neural OCR worker returned an error".to_string()));
            }
            Err(err) => {
                // Drop broken/stale worker and retry once on a fresh child.
                let _ = guard.take();
                if attempt == 1 {
                    return Err(err);
                }
            }
        }
    }

    Err("neural OCR worker failed after retry".to_string())
}

fn spawn_worker(models_dir: &Path) -> Result<WarmWorker, String> {
    let exe = std::env::current_exe()
        .map_err(|err| format!("failed to locate yal.exe for OCR worker: {err}"))?;
    let mut child = Command::new(exe)
        .arg("--ocr-worker")
        .arg("--models-dir")
        .arg(models_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|err| format!("failed to spawn OCR worker: {err}"))?;

    let job = ChildJobGuard::attach(child.as_raw_handle());
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "OCR worker stdin pipe unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "OCR worker stdout pipe unavailable".to_string())?;

    let generation = WORKER_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    spawn_idle_reaper(generation);

    Ok(WarmWorker {
        child,
        stdin: Some(stdin),
        stdout,
        _job: job,
        last_used: Instant::now(),
        generation,
    })
}

fn spawn_idle_reaper(generation: u64) {
    let _ = std::thread::Builder::new()
        .name("yal-ocr-reaper".to_string())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            let mut guard = worker_slot()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(worker) = guard.as_ref() else {
                return;
            };
            if worker.generation != generation {
                return;
            }
            if worker.last_used.elapsed() >= WORKER_IDLE_TIMEOUT {
                let _ = guard.take();
                return;
            }
        });
}

fn exchange_frame(
    worker: &mut WarmWorker,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<WorkerResponse, String> {
    let stdin = worker
        .stdin
        .as_mut()
        .ok_or_else(|| "OCR worker stdin already closed".to_string())?;

    let len = u32::try_from(rgba.len()).map_err(|_| "RGBA frame exceeds u32".to_string())?;
    let mut header = [0u8; 12];
    header[0..4].copy_from_slice(&width.to_le_bytes());
    header[4..8].copy_from_slice(&height.to_le_bytes());
    header[8..12].copy_from_slice(&len.to_le_bytes());

    stdin
        .write_all(&header)
        .and_then(|()| stdin.write_all(rgba))
        .and_then(|()| stdin.flush())
        .map_err(|err| format!("failed to send frame to OCR worker: {err}"))?;

    let mut resp_len_buf = [0u8; 4];
    worker
        .stdout
        .read_exact(&mut resp_len_buf)
        .map_err(|err| format!("failed to read OCR worker response length: {err}"))?;
    let resp_len = u32::from_le_bytes(resp_len_buf) as usize;
    if resp_len == 0 || resp_len > MAX_RESPONSE_BYTES {
        return Err(format!("invalid OCR worker response size: {resp_len}"));
    }

    let mut resp_buf = vec![0u8; resp_len];
    worker
        .stdout
        .read_exact(&mut resp_buf)
        .map_err(|err| format!("failed to read OCR worker response body: {err}"))?;

    serde_json::from_slice::<WorkerResponse>(&resp_buf)
        .map_err(|err| format!("malformed OCR worker response JSON: {err}"))
}

/// Entry point for the `yal.exe --ocr-worker` subprocess.
///
/// Loads `PP-OCRv6 Small` once, serves framed RGBA requests from `stdin` -> `stdout`,
/// and exits cleanly on stdin EOF.
pub fn run_worker(arguments: &[String]) -> ExitCode {
    let dir = arguments
        .iter()
        .position(|arg| arg == "--models-dir")
        .and_then(|idx| arguments.get(idx + 1))
        .map(PathBuf::from)
        .unwrap_or_else(models_dir);

    let paths = ModelPaths::in_dir(&dir);
    let engine = match NeuralOcrEngine::load(&paths) {
        Ok(engine) => Ok(engine),
        Err(err) => Err(err.to_string()),
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    let mut header = [0u8; 12];
    loop {
        match read_exact_or_eof(&mut reader, &mut header) {
            Ok(false) => return ExitCode::SUCCESS,
            Ok(true) => {}
            Err(_) => return ExitCode::FAILURE,
        }

        let width = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let height = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;

        if len == 0 || len > MAX_FRAME_BYTES {
            let _ = write_response(
                &mut writer,
                &WorkerResponse {
                    ok: false,
                    lines: Vec::new(),
                    boxes: Vec::new(),
                    error: Some(format!("invalid RGBA frame length: {len}")),
                },
            );
            return ExitCode::FAILURE;
        }

        let mut rgba = vec![0u8; len];
        if reader.read_exact(&mut rgba).is_err() {
            return ExitCode::FAILURE;
        }

        let response = match &engine {
            Ok(eng) => match eng.recognize_rgba_boxes(&rgba, width, height) {
                Ok(raw_boxes) => {
                    let lines = raw_boxes.iter().map(|b| b.text.clone()).collect();
                    let boxes = raw_boxes
                        .into_iter()
                        .map(|b| OcrBoxWire {
                            x0: b.x0,
                            y0: b.y0,
                            x1: b.x1,
                            y1: b.y1,
                            text: b.text,
                            score: b.score,
                        })
                        .collect();
                    WorkerResponse {
                        ok: true,
                        lines,
                        boxes,
                        error: None,
                    }
                }
                Err(err) => WorkerResponse {
                    ok: false,
                    lines: Vec::new(),
                    boxes: Vec::new(),
                    error: Some(err.to_string()),
                },
            },
            Err(load_err) => WorkerResponse {
                ok: false,
                lines: Vec::new(),
                boxes: Vec::new(),
                error: Some(load_err.clone()),
            },
        };

        if write_response(&mut writer, &response).is_err() {
            return ExitCode::FAILURE;
        }
    }
}

fn read_exact_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(false);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated frame header",
                ));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

fn write_response(writer: &mut impl Write, resp: &WorkerResponse) -> io::Result<()> {
    let payload = serde_json::to_vec(resp).map_err(io::Error::other)?;
    let len = u32::try_from(payload.len()).map_err(|_| io::Error::other("response too large"))?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()
}
