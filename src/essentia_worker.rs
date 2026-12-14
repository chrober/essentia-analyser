//! Read-only, opt-in IPC for a long-lived *native Essentia C++* DSP child.
//! The child owns all Essentia state. Rust keeps ONNX, scheduling and SQLite.
use anyhow::{bail, Context, Result};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use crate::{preprocess, sha256_file};

const MAX_PATH_BYTES: usize = 16_384;
const MAX_STREAM_PATCHES: usize = 1_000_000;
const MAX_PATCHES: usize = 2_048; // about 96 MiB in Float32 payload
const MAX_ERROR_BYTES: usize = 4_096;
const VALUES_PER_PATCH: usize = preprocess::PATCH_FRAMES * preprocess::MEL_BANDS;
pub const CPP_PREPROCESSING: &str = "experimental-essentia-cpp-dsp-v1-unvalidated";
pub const RECOVERY_PREPROCESSING: &str = "experimental-essentia-cpp-dsp-v1-decoder-guard-accept-container-recovery-v1-unvalidated";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecoderPolicy { Reject, Accept }

impl DecoderPolicy {
    pub fn name(self) -> &'static str {
        match self { Self::Reject => "reject", Self::Accept => "accept" }
    }
    fn pcm_stream_preprocessing(self) -> &'static str {
        match self {
            Self::Reject => "experimental-essentia-cpp-dsp-v1-decoder-guard-reject-pcm-stream-v1-unvalidated",
            Self::Accept => "experimental-essentia-cpp-dsp-v1-decoder-guard-accept-pcm-stream-v1-unvalidated",
        }
    }
    fn stream_preprocessing(self) -> &'static str {
        match self {
            Self::Reject => "experimental-essentia-cpp-dsp-v1-decoder-guard-reject-patch-stream-v1-unvalidated",
            Self::Accept => "experimental-essentia-cpp-dsp-v1-decoder-guard-accept-patch-stream-v1-unvalidated",
        }
    }
    fn preprocessing(self) -> &'static str {
        match self {
            Self::Reject => "experimental-essentia-cpp-dsp-v1-decoder-guard-reject-v1-unvalidated",
            Self::Accept => "experimental-essentia-cpp-dsp-v1-decoder-guard-accept-v1-unvalidated",
        }
    }
}

pub fn is_pcm_stream_preprocessing(preprocessing: &str) -> bool {
    [DecoderPolicy::Reject, DecoderPolicy::Accept].into_iter()
        .any(|policy| policy.pcm_stream_preprocessing() == preprocessing)
}

pub fn guarded_policy(preprocessing: &str) -> Option<DecoderPolicy> {
    if preprocessing == RECOVERY_PREPROCESSING { return Some(DecoderPolicy::Accept); }
    [DecoderPolicy::Reject, DecoderPolicy::Accept].into_iter()
        .find(|policy| policy.preprocessing() == preprocessing || policy.stream_preprocessing() == preprocessing || policy.pcm_stream_preprocessing() == preprocessing)
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct DecoderDiagnostics {
    pub policy: DecoderPolicy,
    pub warning_count: u64,
    pub stderr_lines: u64,
    pub warning_messages: Vec<String>,
    pub other_stderr_messages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<crate::container_recovery::Evidence>,
}

const MAX_CAPTURE_MESSAGES: usize = 64;
const MAX_CAPTURE_BYTES: usize = 64 * 1024;

impl DecoderDiagnostics {
    pub fn new(policy: DecoderPolicy) -> Self {
        Self { policy, warning_count: 0, stderr_lines: 0,
            warning_messages: Vec::new(), other_stderr_messages: Vec::new(), recovery: None }
    }

    pub fn warning_messages_omitted(&self) -> u64 {
        self.warning_count.saturating_sub(self.warning_messages.len() as u64)
    }

    pub fn other_stderr_messages_omitted(&self) -> u64 {
        self.stderr_lines.saturating_sub(self.warning_count)
            .saturating_sub(self.other_stderr_messages.len() as u64)
    }

    pub fn valid_capture(&self) -> bool {
        self.warning_count <= self.stderr_lines &&
            self.warning_messages.len() as u64 <= self.warning_count &&
            self.other_stderr_messages.len() as u64 <= self.stderr_lines - self.warning_count &&
            [&self.warning_messages, &self.other_stderr_messages].iter().all(|messages| {
                messages.len() <= MAX_CAPTURE_MESSAGES &&
                    messages.iter().map(|message| message.len()).sum::<usize>() <= MAX_CAPTURE_BYTES
            })
    }

    /// Retain the actual diagnostic text in SQLite/JSON. Escape terminal
    /// control characters only for human-readable output.
    pub fn console_messages(&self) -> String {
        use std::fmt::Write as _;
        let mut output = String::new();
        if let Some(recovery) = &self.recovery {
            let _ = write!(output, "\n  Container recovery: {} ({} bytes; SHA256 {})", recovery.method, recovery.extracted_bytes, recovery.extracted_sha256);
        }
        for (label, messages, omitted) in [
            ("FFmpeg/AudioLoader", &self.warning_messages, self.warning_messages_omitted()),
            ("Native stderr", &self.other_stderr_messages, self.other_stderr_messages_omitted()),
        ] {
            for message in messages {
                let escaped: String = message.chars().flat_map(|ch| {
                    if ch.is_control() { ch.escape_default().collect::<Vec<_>>() }
                    else { vec![ch] }
                }).collect();
                let _ = write!(output, "\n  {label}: {escaped}");
            }
            if omitted > 0 {
                let _ = write!(output, "\n  {label}: {omitted} additional line(s) omitted by capture limit");
            }
        }
        output
    }
}

fn retain_message(messages: &mut Vec<String>, text: &str) {
    if messages.len() < MAX_CAPTURE_MESSAGES &&
        messages.iter().map(|m| m.len()).sum::<usize>() + text.len() <= MAX_CAPTURE_BYTES
    {
        messages.push(text.to_owned());
    }
}

#[derive(Debug)]
pub struct DecoderRejected(pub DecoderDiagnostics);
impl std::fmt::Display for DecoderRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DECODER WARNINGS REJECTED: {} AudioLoader warning/error lines{}", self.0.warning_count, self.0.console_messages())
    }
}
impl std::error::Error for DecoderRejected {}

/// Drain stderr concurrently with binary stdout. Never accumulate an unbounded
/// log. Preserve complete diagnostic lines locally (including repeats);
/// count lines, not pipe chunks. An overlong line makes the observation unusable.
fn collect_decoder_diagnostics(mut input: impl Read, policy: DecoderPolicy) -> Result<DecoderDiagnostics> {
    const MAX_LINE: usize = 8192;
    let mut result = DecoderDiagnostics::new(policy);
    let mut line = Vec::new();
    let mut buf = [0u8; 4096];
    let mut overlong = false;
    fn count(line: &[u8], d: &mut DecoderDiagnostics) {
        d.stderr_lines = d.stderr_lines.saturating_add(1);
        let text = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
        // Essentia's logger prefixes WARNING/ERROR; match AudioLoader, not
        // arbitrary unrelated warnings. Explicit known failure text also
        // covers builds without the standard logger prefix.
        if text.contains("AudioLoader:") &&
            (text.contains("WARNING") || text.contains("ERROR") ||
             text.contains("avcodec_send_packet error") ||
             text.contains("avcodec_receive_frame error") ||
             text.contains("Error reading frame"))
        {
            d.warning_count = d.warning_count.saturating_add(1);
            retain_message(&mut d.warning_messages, &text);
        } else {
            // Raw FFmpeg messages (e.g. "[mp3 @ ...]") are also useful.
            // Separate their quota so startup noise cannot hide AudioLoader warnings.
            retain_message(&mut d.other_stderr_messages, &text);
        }
    }
    loop {
        let n = input.read(&mut buf).context("Cannot read native decoder diagnostics")?;
        if n == 0 { break; }
        for &byte in &buf[..n] {
            if byte == b'\n' {
                count(&line, &mut result);
                line.clear();
            } else if line.len() < MAX_LINE {
                line.push(byte);
            } else {
                overlong = true;
            }
        }
    }
    if !line.is_empty() { count(&line, &mut result); }
    if overlong { bail!("Native decoder diagnostic line exceeds capture bound"); }
    Ok(result)
}

#[derive(Clone, Debug)]
pub enum BackendChoice {
    Rust,
    Essentia {
        executable: PathBuf,
        worker_sha256: String,
        deployment_sha256: Option<String>,
        timeout_seconds: u64,
        decoder_policy: Option<DecoderPolicy>,
        container_recovery: bool,
        patch_streaming: bool,
        pcm_streaming: bool,
    },
}


/// Prevent Windows DLL changes from silently reusing an older feature cache.
/// The mandatory generated manifest lists EVERY explicitly bundled native
/// dependency and its checksum, not just the worker executable.
#[cfg(windows)]
fn verify_windows_deployment(exe: &Path) -> Result<String> {
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Deserialize)]
    struct BundleFile {
        sha256: String,
        size_bytes: u64,
    }
    #[derive(Deserialize)]
    struct Bundle {
        schema_version: u32,
        platform: String,
        worker_executable: String,
        files: BTreeMap<String, BundleFile>,
    }
    let dir = exe.parent().context("Worker directory missing")?;
    let file = dir.join("worker-dependencies.json");
    if !file.is_file() {
        bail!("Native Essentia C++ Windows backend requires a complete worker-dependencies.json beside the EXE; run scripts/package_essentia_worker_windows.py");
    }
    let content = fs::read(&file)
        .with_context(|| format!("Cannot read native deployment manifest {}", file.display()))?;
    if content.len() > 512 * 1024 { bail!("Native manifest exceeds size limit"); }
    let bundle: Bundle = serde_json::from_slice(&content)
        .context("Invalid native Essentia Windows deployment manifest")?;
    if bundle.schema_version != 1 || bundle.platform != "windows-x86_64-mingw64" {
        bail!("Unsupported Essentia Windows native bundle identity");
    }
    let actual_exe = exe.file_name().and_then(|x| x.to_str())
        .context("Worker filename must be UTF-8")?.to_ascii_lowercase();
    if bundle.worker_executable != actual_exe ||
        bundle.files.len() > 256 || !bundle.files.contains_key(&actual_exe)
    {
        bail!("Worker EXE is not correctly identified in the native bundle");
    }
    for (name, entry) in &bundle.files {
        if name.is_empty() || name.contains('/') || name.contains('\\') ||
            name.contains("..") || name != &name.to_ascii_lowercase() ||
            !(name.ends_with(".dll") || name.ends_with(".exe"))
        {
            bail!("Invalid DLL/EXE name in native bundle manifest");
        }
        let path = dir.join(name);
        if !path.is_file() || fs::canonicalize(&path)?.parent() != Some(dir) {
            bail!("Native library missing or outside checked bundle: {name}");
        }
        let on_disk = fs::metadata(&path)?.len();
        if on_disk != entry.size_bytes ||
            !sha256_file(&path)?.eq_ignore_ascii_case(&entry.sha256)
        {
            bail!("Native dependency changed since packaging: {name}");
        }
    }
    // Cache provenance includes the manifest's SHA256 as a *separate* hash,
    // preserving the existing independently hashed native executable entry.
    sha256_file(&file)
}

impl BackendChoice {
    pub fn from_cli(name: &str, worker_path: Option<&Path>, timeout_seconds: u64) -> Result<Self> {
        if timeout_seconds == 0 || timeout_seconds > 7200 {
            bail!("--essentia-timeout-seconds must be within 1..=7200");
        }
        match (name, worker_path) {
            ("rust", None) => Ok(Self::Rust),
            ("essentia", Some(path)) => {
                if !path.is_file() {
                    bail!("Essentia worker executable not found: {}", path.display());
                }
                // This fingerprint prevents cache aliasing across different native workers.
                let executable = fs::canonicalize(path)
                    .with_context(|| format!("Invalid Essentia worker path {}", path.display()))?;
                let worker_sha256 = sha256_file(&executable)?;
                #[cfg(windows)]
                let deployment_sha256 = Some(verify_windows_deployment(&executable)?);
                #[cfg(target_os = "linux")]
                let deployment_sha256 = crate::linux_deployment::optional_deployment_hash(&executable)?;
                #[cfg(not(any(windows, target_os = "linux")))]
                let deployment_sha256 = None;
                Ok(Self::Essentia {
                    executable, worker_sha256, deployment_sha256, timeout_seconds,
                    decoder_policy: None, container_recovery: false, patch_streaming: false, pcm_streaming: false,
                })
            }
            ("rust", Some(_)) => bail!("--essentia-worker requires --audio-backend essentia"),
            ("essentia", None) => bail!("--audio-backend essentia requires --essentia-worker"),
            _ => bail!("--audio-backend must be rust or essentia"),
        }
    }

    pub fn with_decoder_policy(mut self, policy: Option<&str>) -> Result<Self> {
        if let Some(policy) = policy {
            let parsed = match policy {
                "reject" => DecoderPolicy::Reject,
                "accept" => DecoderPolicy::Accept,
                _ => bail!("Unsupported decoder warning policy"),
            };
            match &mut self {
                Self::Essentia { decoder_policy, .. } => *decoder_policy = Some(parsed),
                Self::Rust => bail!("--decoder-warning-policy requires --audio-backend essentia"),
            }
        }
        Ok(self)
    }
    pub fn with_container_recovery(mut self, enabled: bool) -> Result<Self> {
        if enabled && (self.patch_streaming() || self.pcm_streaming()) { bail!("Container recovery and patch streaming are mutually exclusive"); }
        if enabled {
            match &mut self {
                Self::Essentia { decoder_policy: Some(DecoderPolicy::Accept), container_recovery, .. } => *container_recovery = true,
                _ => bail!("--container-recovery requires --audio-backend essentia and --decoder-warning-policy accept"),
            }
        }
        Ok(self)
    }
    pub fn recovery_enabled(&self) -> bool {
        matches!(self, Self::Essentia { container_recovery: true, .. })
    }
    pub fn with_patch_streaming(mut self, enabled: bool) -> Result<Self> {
        if enabled && (self.recovery_enabled() || self.pcm_streaming()) { bail!("Native improvement modes are mutually exclusive"); }
        if enabled {
            match &mut self {
                Self::Essentia { decoder_policy: Some(_), patch_streaming, .. } => *patch_streaming = true,
                _ => bail!("--native-patch-streaming requires native Essentia with explicit decoder warning policy"),
            }
        }
        Ok(self)
    }
    pub fn patch_streaming(&self) -> bool {
        matches!(self, Self::Essentia { patch_streaming: true, .. })
    }
    pub fn with_pcm_streaming(mut self, enabled: bool) -> Result<Self> {
        if enabled && (self.recovery_enabled() || self.patch_streaming()) {
            bail!("Native improvement modes are mutually exclusive");
        }
        if enabled {
            match &mut self {
                Self::Essentia { decoder_policy: Some(_), pcm_streaming, .. } => *pcm_streaming = true,
                _ => bail!("--native-pcm-streaming requires native Essentia with explicit decoder warning policy"),
            }
        }
        Ok(self)
    }
    pub fn pcm_streaming(&self) -> bool {
        matches!(self, Self::Essentia { pcm_streaming: true, .. })
    }
    pub fn preprocessing(&self) -> &'static str {
        match self {
            Self::Rust => crate::audio_decode::RUST_PREPROCESSING,
            Self::Essentia { container_recovery: true, .. } => RECOVERY_PREPROCESSING,
            Self::Essentia { decoder_policy: Some(policy), pcm_streaming: true, .. } => policy.pcm_stream_preprocessing(),
            Self::Essentia { decoder_policy: Some(policy), patch_streaming: true, .. } => policy.stream_preprocessing(),
            Self::Essentia { decoder_policy: Some(policy), .. } => policy.preprocessing(),
            Self::Essentia { .. } => CPP_PREPROCESSING,
        }
    }
    pub fn worker_hash(&self) -> Option<&str> {
        match self { Self::Rust => None, Self::Essentia { worker_sha256, .. } => Some(worker_sha256) }
    }
    pub fn deployment_hash(&self) -> Option<&str> {
        match self {
            Self::Rust => None,
            Self::Essentia { deployment_sha256, .. } => deployment_sha256.as_deref(),
        }
    }
}

pub struct NativePatches {
    pub patches: Vec<Vec<f32>>,
    pub decode_seconds: f64,
    pub features_seconds: f64,
    pub decoder_diagnostics: Option<DecoderDiagnostics>,
}

pub struct StreamResult {
    pub count: usize,
    pub decode_seconds: f64,
    pub features_seconds: f64,
    pub decoder_diagnostics: DecoderDiagnostics,
}

struct ChildIo {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
    hello_pending: bool,
}

impl Drop for ChildIo {
    fn drop(&mut self) {
        // On timeout or native failure, close/kill and reap before next song.
        let pid = self.child.id();
        let _ = self.child.kill();
        let _ = self.child.wait();
        crate::resources::unregister_native_child(pid);
    }
}

/// One Rust worker thread owns one long-lived *process*, never shared Essentia
/// objects. Blocking native pipe I/O runs on a short-lived transport thread:
/// the caller owns Child and can forcibly terminate an unresponsive native
/// process, releasing a hung read or handshake on every supported platform.
pub struct EssentiaWorker {
    executable: PathBuf,
    verified_deployment: bool,
    child: Option<ChildIo>,
    timeout: Duration,
    decoder_policy: Option<DecoderPolicy>,
    container_recovery: bool,
    patch_streaming: bool,
    pcm_streaming: bool,
}

impl EssentiaWorker {
    #[cfg(test)]
    pub fn new(executable: PathBuf) -> Self {
        Self::with_timeout(executable, Duration::from_secs(900))
    }

    pub fn with_timeout(executable: PathBuf, timeout: Duration) -> Self {
        Self { executable, verified_deployment: false, child: None, timeout, decoder_policy: None, container_recovery: false, patch_streaming: false, pcm_streaming: false }
    }

    pub fn with_verified_deployment(mut self, verified: bool) -> Self {
        self.verified_deployment = verified;
        self
    }

    fn native_command(&self) -> Result<Command> {
        if self.verified_deployment {
            #[cfg(target_os = "linux")]
            return crate::linux_deployment::command(&self.executable);
        }
        Ok(Command::new(&self.executable))
    }

    pub fn with_decoder_policy(mut self, policy: Option<DecoderPolicy>) -> Self {
        self.decoder_policy = policy;
        self
    }

    pub fn with_container_recovery(mut self, enabled: bool) -> Self {
        self.container_recovery = enabled;
        self
    }

    pub fn with_patch_streaming(mut self, enabled: bool) -> Self {
        self.patch_streaming = enabled;
        self
    }
    pub fn with_pcm_streaming(mut self, enabled: bool) -> Self {
        self.pcm_streaming = enabled;
        self
    }
    pub fn streams_patches(&self) -> bool { self.patch_streaming || self.pcm_streaming }

    /// One song, bounded queue, no publication until terminal/EOF/exit and
    /// decoder diagnostics all validate. Consumer errors kill/reap the child.
    pub fn analyze_stream(&mut self, path: &Path, max_patches: Option<usize>,
                          mut consume: impl FnMut(Vec<f32>) -> Result<()>) -> Result<StreamResult> {
        let policy = self.decoder_policy.context("Patch streaming requires guarded diagnostics")?;
        if !self.streams_patches() { bail!("Patch streaming not enabled"); }
        if self.patch_streaming && self.pcm_streaming { bail!("Native improvement modes are mutually exclusive"); }
        if self.container_recovery { bail!("Container recovery and patch streaming are mutually exclusive"); }
        let path = path.to_str().context("Native path must be UTF-8")?;
        if path.is_empty() || path.contains('\0') || path.len() > MAX_PATH_BYTES {
            bail!("Native worker source path invalid or too long");
        }
        let cap = max_patches.unwrap_or(0);
        if cap > MAX_STREAM_PATCHES || max_patches == Some(0) { bail!("Invalid streaming patch cap"); }
        let path = path.as_bytes().to_vec();
        let started = Instant::now();
        let mut command = self.native_command()?;
        command.arg(if self.pcm_streaming { "--stream-audio" } else { "--stream-patches" }).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        crate::parallel::configure_native_child_command(&mut command);
        let child = command.spawn().context("Failed to launch EFW2 worker")?;
        let mut io = ChildIo { child, input: None, output: None, hello_pending: false };
        crate::resources::register_native_child(io.child.id());
        crate::parallel::verify_native_child_priority(&io.child)?;
        crate::cpu_budget::verify_child(&io.child)?;
        crate::resources::record_native_child_priority(&io.child);
        let mut input = io.child.stdin.take().context("Native worker stdin missing")?;
        let mut output = io.child.stdout.take().context("Native worker stdout missing")?;
        let stderr = io.child.stderr.take().context("Native worker stderr missing")?;
        let (diagnostic_tx, diagnostic_rx) = mpsc::sync_channel(1);
        let diagnostic_thread = std::thread::spawn(move || {
            let _ = diagnostic_tx.send(collect_decoder_diagnostics(stderr, policy));
        });
        enum Message { Patch(Vec<f32>), Terminal(Result<(usize,f64,f64)>) }
        // Exactly two queued patches; backpressure instead of a whole-song Vec.
        let (tx,rx) = mpsc::sync_channel(2);
        let transport_thread = std::thread::spawn(move || {
            let result = (|| {
                let mut hello=[0;4];
                output.read_exact(&mut hello).context("EFW2 handshake failed")?;
                if &hello != b"EFW2" { bail!("Expected EFW2 worker, no automatic downgrade"); }
                input.write_all(b"REQ2")?;
                input.write_all(&(path.len() as u32).to_le_bytes())?;
                input.write_all(&(cap as u32).to_le_bytes())?;
                input.write_all(&path)?;
                input.flush()?;
                drop(input);
                let result = read_stream_response(&mut output,max_patches,|patch| {
                    tx.send(Message::Patch(patch)).map_err(|_| anyhow::anyhow!("Stream consumer closed"))
                });
                // Only complete success or typed error may be followed by EOF.
                // On invalid protocol do not wait on arbitrary trailing bytes.
                if result.as_ref().err().is_some_and(|e| e.downcast_ref::<StreamFrontendError>().is_none()) { return result; }
                let mut extra=[0;1];
                if output.read(&mut extra)? != 0 { bail!("Unexpected trailing EFW2 bytes"); }
                result
            })();
            let _ = tx.send(Message::Terminal(result));
        });
        let remaining = || self.timeout.saturating_sub(started.elapsed());
        let result = (|| -> Result<StreamResult> {
            let mut consumed=0;
            let response = loop {
                if remaining().is_zero() { bail!("EFW2 analysis deadline exceeded"); }
                match rx.recv_timeout(remaining()).context("EFW2 response deadline or transport failure")? {
                    Message::Patch(patch) => { consume(patch)?; consumed+=1; }
                    Message::Terminal(result) => break result,
                }
            };
            if response.as_ref().err().is_some_and(|e| e.downcast_ref::<StreamFrontendError>().is_none()) {
                return Err(response.err().expect("checked error"));
            }
            let diagnostics = diagnostic_rx.recv_timeout(remaining())
                .context("EFW2 diagnostic deadline or transport failure")??;
            let status = loop {
                if let Some(status) = io.child.try_wait()? { break status; }
                if remaining().is_zero() { bail!("EFW2 exit deadline exceeded"); }
                std::thread::sleep(remaining().min(Duration::from_millis(5)));
            };
            if remaining().is_zero() { bail!("EFW2 analysis deadline exceeded"); }
            if policy == DecoderPolicy::Reject && diagnostics.warning_count != 0 {
                return Err(anyhow::Error::new(DecoderRejected(diagnostics)));
            }
            if !status.success() { bail!("EFW2 worker exited unsuccessfully: {status}{}", diagnostics.console_messages()); }
            let (count,decode_seconds,features_seconds)=response.with_context(|| format!("Native response failed{}",diagnostics.console_messages()))?;
            if consumed != count { bail!("EFW2 consumer count mismatch"); }
            Ok(StreamResult { count,decode_seconds,features_seconds,decoder_diagnostics:diagnostics })
        })();
        // Receiver first: a producer blocked on a full queue must be released.
        drop(rx);
        drop(io);
        let _ = transport_thread.join();
        let _ = diagnostic_thread.join();
        result
    }

    /// The historical EFW1 protocol has no stderr end-of-request barrier.
    /// Use exactly one song per child and wait for both pipes and process
    /// exit. This works with the existing verified C++/DLL bundle, without
    /// guessing how asynchronous stderr relates to a persistent request.
    fn analyze_guarded(&mut self, path: Vec<u8>, cap: usize,
                       max_patches: Option<usize>, policy: DecoderPolicy) -> Result<NativePatches> {
        let started = Instant::now();
        let mut command = self.native_command()?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        crate::parallel::configure_native_child_command(&mut command);
        let child = command.spawn().context("Failed to launch guarded native Essentia worker")?;
        let mut io = ChildIo { child, input: None, output: None, hello_pending: false };
        crate::resources::register_native_child(io.child.id());
        crate::parallel::verify_native_child_priority(&io.child)?;
        crate::cpu_budget::verify_child(&io.child)?;
        crate::resources::record_native_child_priority(&io.child);
        let mut input = io.child.stdin.take().context("Native worker stdin missing")?;
        let mut output = io.child.stdout.take().context("Native worker stdout missing")?;
        let stderr = io.child.stderr.take().context("Native worker stderr missing")?;
        let (diagnostic_tx, diagnostic_rx) = mpsc::sync_channel(1);
        let diagnostic_thread = std::thread::spawn(move || {
            let _ = diagnostic_tx.send(collect_decoder_diagnostics(stderr, policy));
        });
        let (tx, rx) = mpsc::sync_channel(1);
        let transport_thread = std::thread::spawn(move || {
            let result = (|| -> Result<NativePatches> {
                let mut hello = [0u8; 4];
                output.read_exact(&mut hello).context("Native worker handshake failed")?;
                if &hello != b"EFW1" { bail!("Native worker protocol mismatch"); }
                input.write_all(b"REQ1")?;
                input.write_all(&(path.len() as u32).to_le_bytes())?;
                input.write_all(&(cap as u32).to_le_bytes())?;
                input.write_all(&path)?;
                input.flush()?;
                // EOF terminates the worker after the sole request.
                drop(input);
                let result = read_response(&mut output, max_patches);
                // A well-formed status-1 response must also be followed by EOF.
                if result.as_ref().err().is_some_and(|e| e.downcast_ref::<NativeFrontendError>().is_none()) { return result; }
                let mut extra = [0u8; 1];
                if output.read(&mut extra)? != 0 { bail!("Unexpected trailing native response bytes"); }
                result
            })();
            let _ = tx.send(result);
        });
        let remaining = || self.timeout.saturating_sub(started.elapsed());
        let result = (|| -> Result<NativePatches> {
            let response = rx.recv_timeout(remaining())
                .context("Guarded native worker response deadline or transport failure")?;
            let diagnostics = diagnostic_rx.recv_timeout(remaining())
                .context("Guarded native decoder diagnostics deadline or transport failure")??;
            let status = loop {
                if let Some(status) = io.child.try_wait()? { break status; }
                if remaining().is_zero() { bail!("Guarded native worker exit deadline exceeded{}", diagnostics.console_messages()); }
                std::thread::sleep(remaining().min(Duration::from_millis(5)));
            };
            // Keep the original text even if a completed worker response
            // reports an error. Rejection remains typed for the scan writer.
            if policy == DecoderPolicy::Reject && diagnostics.warning_count != 0 {
                let rejection = anyhow::Error::new(DecoderRejected(diagnostics));
                if !status.success() {
                    return Err(rejection.context(format!("Guarded native worker exited unsuccessfully: {status}")));
                }
                if let Err(error) = response {
                    return Err(rejection.context(format!("Native response failed: {error:#}")));
                }
                return Err(rejection);
            }
            if !status.success() {
                bail!("Guarded native worker exited unsuccessfully: {status}{}", diagnostics.console_messages());
            }
            let mut patches = response.with_context(|| format!("Native response failed{}", diagnostics.console_messages()))?;
            patches.decoder_diagnostics = Some(diagnostics);
            Ok(patches)
        })();
        // On any failure terminate/reap before joining pipe readers.
        drop(io);
        let _ = transport_thread.join();
        let _ = diagnostic_thread.join();
        result
    }

    fn start(&mut self) -> Result<()> {
        if self.child.is_some() { return Ok(()); }
        let mut command = self.native_command()?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        crate::parallel::configure_native_child_command(&mut command);
        let mut child = command.spawn().with_context(|| format!(
            "Failed to launch native Essentia worker {}", self.executable.display()
        ))?;
        if let Err(err) = crate::parallel::verify_native_child_priority(&child)
            .and_then(|_|crate::cpu_budget::verify_child(&child)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let input = child.stdin.take().context("Native worker stdin missing")?;
        let output = child.stdout.take().context("Native worker stdout missing")?;
        // Handshake occurs *under the same hard deadline* as the first request.
        crate::resources::register_native_child(child.id());
        crate::resources::record_native_child_priority(&child);
        self.child = Some(ChildIo {
            child, input: Some(input), output: Some(output), hello_pending: true,
        });
        Ok(())
    }

    pub fn analyze(&mut self, path: &Path, max_patches: Option<usize>) -> Result<NativePatches> {
        let source = path;
        if self.streams_patches() { bail!("Streaming profile must use incremental consumer"); }
        let path = path.to_str().context("Essentia worker needs a UTF-8 source path")?;
        if path.is_empty() || path.contains('\0') || path.len() > MAX_PATH_BYTES {
            bail!("Native worker source path invalid or too long");
        }
        let cap = max_patches.unwrap_or(0);
        if cap > MAX_PATCHES || max_patches == Some(0) {
            bail!("Essentia patch limit must be between 1 and {MAX_PATCHES}, or omitted");
        }
        if let Some(policy) = self.decoder_policy {
            let first = self.analyze_guarded(path.as_bytes().to_vec(), cap, max_patches, policy);
            let error = match first {
                Err(error) if self.container_recovery && policy == DecoderPolicy::Accept
                    && is_decoder_open_failure(&error) => error,
                other => return other,
            };
            let original_error = format!("{error:#}");
            let recovery = crate::container_recovery::extract(source, original_error.clone())
                .with_context(|| format!("Container recovery extraction failed after {original_error}"))?;
            let Some(recovery) = recovery else { return Err(error); };
            let recovered_path = recovery.path.to_str().context("Recovery path is not UTF-8")?;
            if recovered_path.is_empty() || recovered_path.len() > MAX_PATH_BYTES || recovered_path.contains('\0') {
                bail!("Recovery path invalid");
            }
            // One fresh guarded worker, same native build and DSP. No recursion.
            let mut result = self.analyze_guarded(recovered_path.as_bytes().to_vec(), cap, max_patches, policy)
                .with_context(|| format!("Container recovery retry failed after {original_error}"))?;
            result.decoder_diagnostics.as_mut().context("Missing recovery diagnostics")?
                .recovery = Some(recovery.evidence.clone());
            return Ok(result);
        }
        self.start()?;
        let mut io = self.child.take().context("Missing Essentia worker")?;
        crate::cpu_budget::verify_child(&io.child)?;
        let input = io.input.take().context("Native worker input missing")?;
        let output = io.output.take().context("Native worker output missing")?;
        let initial = io.hello_pending;
        let path = path.as_bytes().to_vec();
        let (tx, rx) = mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            let mut input = input;
            let mut output = output;
            let result = (|| -> Result<NativePatches> {
                if initial {
                    let mut hello = [0u8; 4];
                    output.read_exact(&mut hello)
                        .context("Native Essentia worker handshake failed")?;
                    if &hello != b"EFW1" {
                        bail!("Native Essentia worker protocol mismatch: expected EFW1");
                    }
                }
                input.write_all(b"REQ1")?;
                input.write_all(&(path.len() as u32).to_le_bytes())?;
                input.write_all(&(cap as u32).to_le_bytes())?;
                input.write_all(&path)?;
                input.flush()?;
                read_response(&mut output, max_patches)
            })();
            let _ = tx.send((result, input, output));
        });
        match rx.recv_timeout(self.timeout) {
            Ok((result, input, output)) => {
                let _ = handle.join();
                if result.is_ok() {
                    io.input = Some(input);
                    io.output = Some(output);
                    io.hello_pending = false;
                    self.child = Some(io);
                }
                // Errors retire the process; never silently mix a Rust fallback.
                result
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // io still owns Child, so dropping it kills the blocked C++
                // process, releases the pipe reads and reaps the child.
                drop(io);
                let _ = handle.join();
                bail!("Native Essentia worker exceeded {}-second deadline", self.timeout.as_secs());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                drop(io);
                let _ = handle.join();
                bail!("Native Essentia worker transport thread exited unexpectedly");
            }
        }
    }
}

fn u32le(input: &mut impl Read) -> Result<u32> {
    let mut buf = [0u8; 4];
    input.read_exact(&mut buf).context("Truncated native worker response")?;
    Ok(u32::from_le_bytes(buf))
}
fn u64le(input: &mut impl Read) -> Result<u64> {
    let mut buf = [0u8; 8];
    input.read_exact(&mut buf).context("Truncated native worker timing")?;
    Ok(u64::from_le_bytes(buf))
}

#[derive(Debug)]
struct NativeFrontendError(String);
impl std::fmt::Display for NativeFrontendError {
    fn fmt(&self, f:&mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f,"Essentia C++ frontend error: {}",self.0)
    }
}
impl std::error::Error for NativeFrontendError {}
fn is_decoder_open_failure(error:&anyhow::Error)->bool {
    error.downcast_ref::<NativeFrontendError>()
        .is_some_and(|e| e.0.starts_with("AudioLoader: Could not open file "))
}

#[derive(Debug)]
struct StreamFrontendError(String);
impl std::fmt::Display for StreamFrontendError {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
        write!(f,"Essentia C++ frontend error: {}",self.0)
    }
}
impl std::error::Error for StreamFrontendError {}

/// Records have no variable patch sizes; terminal count must match observed
/// patches. A finite safety ceiling is an error, never implicit truncation.
fn read_stream_response(input:&mut impl Read, requested_cap:Option<usize>,
                        mut consume:impl FnMut(Vec<f32>)->Result<()>) -> Result<(usize,f64,f64)> {
    let mut count=0usize;
    loop {
        let mut tag=[0;4];
        input.read_exact(&mut tag).context("Truncated EFW2 record")?;
        match &tag {
            b"PAT2" => {
                if count >= MAX_STREAM_PATCHES || requested_cap.is_some_and(|c| count>=c) {
                    bail!("EFW2 patch count exceeds bound");
                }
                let mut bytes=vec![0;VALUES_PER_PATCH*4];
                input.read_exact(&mut bytes).context("Truncated EFW2 patch")?;
                let mut patch=Vec::with_capacity(VALUES_PER_PATCH);
                for chunk in bytes.as_chunks::<4>().0 {
                    let v=f32::from_le_bytes(*chunk);
                    if !v.is_finite() || v<0.0 { bail!("Invalid EFW2 Mel coefficient"); }
                    patch.push(v);
                }
                consume(patch)?;
                count+=1;
            }
            b"END2" => {
                let terminal=u32le(input)? as usize;
                let decode=u64le(input)? as f64/1e9;
                let features=u64le(input)? as f64/1e9;
                if count==0 || terminal!=count { bail!("Invalid EFW2 terminal count"); }
                return Ok((count,decode,features));
            }
            b"ERR2" => {
                let n=u32le(input)? as usize;
                if n>MAX_ERROR_BYTES { bail!("EFW2 error length exceeds bound"); }
                let mut msg=vec![0;n];
                input.read_exact(&mut msg)?;
                return Err(StreamFrontendError(String::from_utf8(msg)?).into());
            }
            _ => bail!("Invalid EFW2 record magic"),
        }
    }
}

fn read_response(input: &mut impl Read, requested_cap: Option<usize>) -> Result<NativePatches> {
    let mut header = [0u8; 5];
    input.read_exact(&mut header).context("Truncated Essentia response header")?;
    if &header[..4] != b"RES1" { bail!("Native worker returned invalid response magic"); }
    let count = u32le(input)? as usize;
    let decode_seconds = u64le(input)? as f64 / 1e9;
    let features_seconds = u64le(input)? as f64 / 1e9;
    match header[4] {
        1 => {
            if count > MAX_ERROR_BYTES { bail!("Native worker error message exceeds protocol limit"); }
            let mut error = vec![0u8; count];
            input.read_exact(&mut error).context("Truncated native worker error")?;
            let message = String::from_utf8(error).context("Invalid worker error UTF-8")?;
            return Err(NativeFrontendError(message).into());
        }
        0 => {
            if count == 0 || count > MAX_PATCHES || requested_cap.is_some_and(|c| count > c) {
                bail!("Essentia worker patch count out of bounds");
            }
            let mut patches = Vec::with_capacity(count);
            for _ in 0..count {
                let mut bytes = vec![0u8; VALUES_PER_PATCH * 4];
                input.read_exact(&mut bytes).context("Truncated native worker patch")?;
                let mut patch = Vec::with_capacity(VALUES_PER_PATCH);
                for chunk in bytes.as_chunks::<4>().0 {
                    let v = f32::from_le_bytes(*chunk);
                    if !v.is_finite() || v < 0.0 {
                        bail!("Native worker returned invalid Mel coefficient");
                    }
                    patch.push(v);
                }
                patches.push(patch);
            }
            Ok(NativePatches { patches, decode_seconds, features_seconds, decoder_diagnostics: None })
        }
        _ => bail!("Native worker response status invalid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn response(status: u8, count: u32, body: &[u8]) -> Vec<u8> {
        let mut v = b"RES1".to_vec();
        v.push(status);
        v.extend_from_slice(&count.to_le_bytes());
        v.extend_from_slice(&9u64.to_le_bytes());
        v.extend_from_slice(&27u64.to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn rejects_corrupt_and_oversized_protocol() {
        assert!(read_response(&mut Cursor::new(b"GARBAGE"), None).is_err());
        assert!(read_response(&mut Cursor::new(response(0, 2049, &[])), None).is_err());
        assert!(read_response(&mut Cursor::new(response(0, 2, &[])), Some(1)).is_err());
        assert!(read_response(&mut Cursor::new(response(0, 1, &[])), None).is_err());
        assert!(read_response(&mut Cursor::new(response(3, 0, &[])), None).is_err());
        assert!(read_response(&mut Cursor::new(response(1, 4097, &[])), None).is_err());
    }

    #[test]
    fn parses_bounded_error_without_confusing_it_with_success() {
        let data = response(1, 4, b"oops");
        let err = read_response(&mut Cursor::new(data), None).err().unwrap();
        assert!(format!("{err:#}").contains("oops"));
    }

    #[test]
    fn validates_exact_float_payload_and_stage_timing() {
        let patch = vec![0.5_f32; VALUES_PER_PATCH];
        let body: Vec<u8> = patch.iter().flat_map(|v| v.to_le_bytes()).collect();
        let p = read_response(&mut Cursor::new(response(0, 1, &body)), Some(1)).unwrap();
        assert_eq!(p.patches.len(), 1);
        assert_eq!(p.patches[0].len(), VALUES_PER_PATCH);
        assert_eq!(p.patches[0][0], 0.5);
        assert!((p.decode_seconds - 9e-9).abs() < 1e-12);
        let mut bad = body.clone();
        bad[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(read_response(&mut Cursor::new(response(0, 1, &bad)), None).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn verified_linux_bundle_uses_checked_loader_for_all_native_modes() {
        let Some(exe) = std::env::var_os("ESSENTIA_LINUX_DEPLOYMENT_FIXTURE") else { return };
        let exe = PathBuf::from(exe).canonicalize().unwrap();
        let checked = BackendChoice::from_cli("essentia", Some(&exe), 900).unwrap();
        let observed = crate::linux_deployment::verify(&exe).unwrap();
        assert_eq!(checked.deployment_hash(),
            observed["observed_deployment_sha256"].as_str());
        let make = || EssentiaWorker::with_timeout(exe.clone(), Duration::from_secs(10))
            .with_verified_deployment(true);
        let mut buffered = make();
        assert_eq!(buffered.analyze(Path::new("good-one.wav"), None).unwrap().patches.len(), 1);
        let mut guarded = make().with_decoder_policy(Some(DecoderPolicy::Accept));
        assert_eq!(guarded.analyze(Path::new("good-one.wav"), None).unwrap().patches.len(), 1);
        for pcm in [false, true] {
            let mut stream = make().with_decoder_policy(Some(DecoderPolicy::Accept))
                .with_patch_streaming(!pcm).with_pcm_streaming(pcm);
            assert_eq!(stream.analyze_stream(Path::new("ok.wav"), Some(1), |_| Ok(())).unwrap().count, 1);
        }
    }

    #[test]
    fn child_protocol_reuses_and_restarts_real_process() {
        let Some(exe) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else {
            // Native fixture is built in the Rust CI job; local builds do
            // not require any native C++ toolchain or Essentia install.
            return;
        };
        let mut worker = EssentiaWorker::new(PathBuf::from(exe));
        let first = worker.analyze(Path::new("good-one.wav"), None).unwrap();
        assert_eq!(first.patches.len(), 1);
        assert_eq!(first.patches[0][0], 0.25);
        let raw = worker.analyze(Path::new("binary-bytes.wav"), None).unwrap();
        assert_eq!(raw.patches[0][0].to_bits(), 0x3f1a0a0d,
            "Native IPC must preserve CR/LF/CTRL-Z bytes on Windows");
        assert!((first.decode_seconds - 0.001).abs() < 1e-6);
        let first_pid = worker.child.as_ref().unwrap().child.id();
        let second = worker.analyze(Path::new("good-two.flac"), Some(1)).unwrap();
        assert_eq!(second.patches[0][0], 0.25);
        assert_eq!(worker.child.as_ref().unwrap().child.id(), first_pid,
                   "C++ worker must be reused across consecutive songs");
        assert!(worker.analyze(Path::new("fail.flac"), None).is_err());
        assert!(worker.child.is_none(), "native errors retire the process");
        let after = worker.analyze(Path::new("good-after-error.flac"), None).unwrap();
        assert_eq!(after.patches.len(), 1);
        assert!(worker.analyze(Path::new("crash.flac"), None).is_err());
        assert!(worker.child.is_none(), "native crashes must not poison future jobs");
        assert_eq!(worker.analyze(Path::new("good-restarted.flac"), None)
            .unwrap().patches.len(), 1);
    }

    #[test]
    fn hard_deadline_kills_hung_worker_and_allows_restart() {
        let Some(exe) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return };
        let mut worker = EssentiaWorker::with_timeout(
            PathBuf::from(exe), Duration::from_millis(250),
        );
        let started = std::time::Instant::now();
        let failure = worker.analyze(Path::new("hang.flac"), None)
            .err().expect("hung native worker must time out");
        assert!(format!("{failure:#}").contains("deadline"));
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(worker.child.is_none());
        assert_eq!(worker.analyze(Path::new("recovered.wav"), Some(1))
            .unwrap().patches.len(), 1);
    }

    #[test]
    fn independent_cpp_processes_support_parallel_rust_workers() {
        let Some(exe) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return };
        let participants = 4usize;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(participants + 1));
        let mut handles = Vec::new();
        for worker_id in 0..participants {
            let exe = PathBuf::from(&exe);
            let gate = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let mut worker = EssentiaWorker::with_timeout(
                    exe, Duration::from_secs(10),
                );
                let first = format!("parallel-first-{worker_id}.flac");
                let second = format!("parallel-second-{worker_id}.flac");
                let a = worker.analyze(Path::new(&first), Some(1)).unwrap();
                assert_eq!(a.patches.len(), 1);
                let pid = worker.child.as_ref().unwrap().child.id();
                // All processes are alive together, ruling out PID reuse.
                gate.wait();
                // Keep the native process alive while the parent samples
                // combined Rust + native child resident/private memory.
                gate.wait();
                let b = worker.analyze(Path::new(&second), None).unwrap();
                assert_eq!(b.patches[0][0], 0.25);
                assert_eq!(worker.child.as_ref().unwrap().child.id(), pid);
                pid
            }));
        }
        barrier.wait();
        let concurrent_tree = crate::resources::process_tree_memory_diagnostics();
        // Always release the test worker threads before assertions; otherwise
        // a failed RSS check would strand all four threads on their barrier.
        barrier.wait();
        let mut pids = std::collections::HashSet::new();
        for handle in handles {
            assert!(pids.insert(handle.join().unwrap()),
                "Parallel Rust workers must each own a distinct native process");
        }
        assert_eq!(pids.len(), participants);
        if let Some(tree) = concurrent_tree {
            assert!(tree.registered_children >= participants);
            if tree.complete {
                assert!(tree.observed_children >= participants);
                assert!(tree.child_working_set_mib > 0.0);
                assert!(tree.total_working_set_mib >= tree.child_working_set_mib);
            }
        }
        if let Some(tree) = crate::resources::process_tree_memory_diagnostics() {
            // All test-owned workers have exited. Other tests may have
            // concurrently spawned their own worker processes.
            assert!(tree.registered_children < participants);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_manifest_guards_actual_worker_and_dependency_bytes() {
        let Some(fixture) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else {
            return; // CI supplies MSVC-compiled native protocol fixture.
        };
        let exe = PathBuf::from(fixture);
        let dir = std::env::temp_dir().join(format!(
            "bliss-native-bundle-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let target = dir.join("essentia-protocol-fixture.exe");
        let dll = dir.join("synthetic-dependency.dll");
        std::fs::copy(&exe, &target).unwrap();
        std::fs::copy(&exe, &dll).unwrap();
        assert!(BackendChoice::from_cli("essentia", Some(&target), 900).is_err(),
                "Windows native C++ executable without DLL manifest is not safe");
        let manifest = serde_json::json!({
            "schema_version": 1,
            "platform": "windows-x86_64-mingw64",
            "worker_executable": "essentia-protocol-fixture.exe",
            "files": {
                "essentia-protocol-fixture.exe": {
                    "size_bytes": std::fs::metadata(&target).unwrap().len(),
                    "sha256": sha256_file(&target).unwrap()
                },
                "synthetic-dependency.dll": {
                    "size_bytes": std::fs::metadata(&dll).unwrap().len(),
                    "sha256": sha256_file(&dll).unwrap()
                }
            }
        });
        std::fs::write(dir.join("worker-dependencies.json"), manifest.to_string()).unwrap();
        let checked = BackendChoice::from_cli("essentia", Some(&target), 900).unwrap();
        assert_eq!(checked.worker_hash(), Some(sha256_file(&target).unwrap().as_str()));
        assert_eq!(
            checked.deployment_hash(),
            Some(sha256_file(&dir.join("worker-dependencies.json")).unwrap().as_str())
        );
        std::fs::write(&dll, b"tampered after packaging").unwrap();
        assert!(BackendChoice::from_cli("essentia", Some(&target), 900).is_err(),
                "Changing a bundled DLL must invalidate the entire native backend");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn guarded_diagnostics_count_lines_not_chunks_and_reject_overflow() {
        let input = b"[ WARNING  ] AudioLoader: avcodec_send_packet error: Invalid data\r\n\
[ WARNING  ] unrelated\nAudioLoader: Error reading frame: I/O error";
        let d = collect_decoder_diagnostics(Cursor::new(input), DecoderPolicy::Reject).unwrap();
        assert_eq!(d.warning_count, 2);
        assert_eq!(d.stderr_lines, 3);
        assert_eq!(d.warning_messages, [
            "[ WARNING  ] AudioLoader: avcodec_send_packet error: Invalid data",
            "AudioLoader: Error reading frame: I/O error",
        ]);
        assert_eq!(d.other_stderr_messages, ["[ WARNING  ] unrelated"]);
        assert!(d.valid_capture());
        assert_eq!(d.warning_messages_omitted(), 0);
        assert!(collect_decoder_diagnostics(Cursor::new(vec![b'x'; 8193]), DecoderPolicy::Accept).is_err());
    }

    #[test]
    fn guarded_diagnostics_preserve_repeated_messages_and_bound_each_category() {
        let warning = "[ WARNING  ] AudioLoader: avcodec_send_packet error: Invalid data";
        let noise = "[mp3 @ 0x1234] decoder detail";
        let input = format!("{}{}", format!("{noise}\n").repeat(100), format!("{warning}\n").repeat(100));
        let d = collect_decoder_diagnostics(Cursor::new(input), DecoderPolicy::Accept).unwrap();
        assert_eq!(d.warning_count, 100);
        assert_eq!(d.stderr_lines, 200);
        assert_eq!(d.warning_messages, vec![warning.to_owned(); 64]);
        assert_eq!(d.other_stderr_messages, vec![noise.to_owned(); 64]);
        assert_eq!(d.warning_messages_omitted(), 36);
        assert_eq!(d.other_stderr_messages_omitted(), 36);
        assert!(d.valid_capture());
        assert!(d.console_messages().contains("36 additional line(s) omitted"));
        let long = format!("{warning} {}\n", "x".repeat(7000));
        let d = collect_decoder_diagnostics(Cursor::new(long.repeat(20)), DecoderPolicy::Reject).unwrap();
        assert_eq!(d.warning_count, 20);
        assert!(d.warning_messages.len() < 20);
        assert!(d.valid_capture());
    }

    #[test]
    fn guarded_worker_attributes_late_stderr_and_rejects_before_return() {
        let Some(exe) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return };
        let mut worker = EssentiaWorker::new(PathBuf::from(&exe))
            .with_decoder_policy(Some(DecoderPolicy::Reject));
        let bad = worker.analyze(Path::new("decode-warning.wav"), Some(1)).err().unwrap();
        let diagnostic = &bad.downcast_ref::<DecoderRejected>().unwrap().0;
        assert_eq!(diagnostic.warning_count, 2);
        assert!(diagnostic.warning_messages[0].contains("avcodec_send_packet error"));
        assert!(diagnostic.warning_messages[1].contains("avcodec_receive_frame error"));
        assert_eq!(diagnostic.other_stderr_messages, ["[mp3 @ fixture] original FFmpeg detail"]);
        assert!(format!("{bad:#}").contains("[mp3 @ fixture] original FFmpeg detail"));
        let good = worker.analyze(Path::new("good.wav"), Some(1)).unwrap();
        assert_eq!(good.decoder_diagnostics.unwrap().warning_count, 0);
        let mut accept = EssentiaWorker::new(PathBuf::from(exe))
            .with_decoder_policy(Some(DecoderPolicy::Accept));
        let degraded = accept.analyze(Path::new("decode-warning.wav"), Some(1)).unwrap();
        let diagnostic = degraded.decoder_diagnostics.unwrap();
        assert_eq!(diagnostic.warning_count, 2);
        assert_eq!(diagnostic.warning_messages.len(), 2);
        assert_eq!(diagnostic.other_stderr_messages.len(), 1);
        assert_eq!(degraded.patches.len(), 1);
    }

    #[test]
    fn guarded_worker_respects_deadline_and_abnormal_exit() {
        let Some(exe) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return };
        let mut worker = EssentiaWorker::with_timeout(PathBuf::from(exe), Duration::from_secs(2))
            .with_decoder_policy(Some(DecoderPolicy::Reject));
        assert!(worker.analyze(Path::new("hang.wav"), None).is_err());
        assert!(worker.analyze(Path::new("crash.wav"), None).is_err());
        assert!(worker.analyze(Path::new("good.wav"), None).is_ok());
    }

    #[test]
    fn guarded_recovery_is_opt_in_narrow_and_requires_complete_open_failure() {
        let Some(exe) = std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return; };
        let dir = tempfile::tempdir().unwrap();
        let bytes = crate::container_recovery::tests::fixture();
        let path = dir.path().join("container-open.mp3");
        std::fs::write(&path,&bytes).unwrap();
        let worker = || EssentiaWorker::with_timeout(PathBuf::from(&exe), Duration::from_secs(10))
            .with_decoder_policy(Some(DecoderPolicy::Accept));
        let err = worker().analyze(&path,Some(1)).err().unwrap();
        assert!(is_decoder_open_failure(&err));
        let mut enabled = worker().with_container_recovery(true);
        let recovered = enabled.analyze(&path,Some(1)).unwrap();
        let evidence = recovered.decoder_diagnostics.unwrap().recovery.unwrap();
        assert_eq!(evidence.improvement_id,crate::container_recovery::ID);
        assert_eq!(evidence.source_offset,12);
        assert_eq!(evidence.extracted_bytes,(bytes.len()-12) as u64);
        assert_eq!(std::fs::read(&path).unwrap(),bytes);
        assert_eq!(recovered.patches.len(),1);
        for name in ["container-open-trailing.mp3","container-open-abnormal.mp3","fail.mp3"] {
            let p = dir.path().join(name);
            std::fs::write(&p,&bytes).unwrap();
            assert!(enabled.analyze(&p,Some(1)).is_err(),"{name}");
        }
        let invalid = dir.path().join("container-open-invalid.mp3");
        std::fs::write(&invalid,b"not a container").unwrap();
        assert!(enabled.analyze(&invalid,Some(1)).is_err());
        let ordinary = dir.path().join("ordinary.mp3");
        std::fs::write(&ordinary,&bytes).unwrap();
        assert!(enabled.analyze(&ordinary,Some(1)).unwrap().decoder_diagnostics.unwrap().recovery.is_none());
        let mut reject = EssentiaWorker::with_timeout(PathBuf::from(&exe), Duration::from_secs(10))
            .with_decoder_policy(Some(DecoderPolicy::Reject)).with_container_recovery(true);
        assert!(reject.analyze(&path,Some(1)).is_err());
    }

    #[test]
    fn recovery_profile_remains_distinct_and_never_implicit() {
        let base = BackendChoice::Essentia { executable:PathBuf::new(),worker_sha256:"a".repeat(64),
            deployment_sha256:None,timeout_seconds:900,decoder_policy:None,container_recovery:false,patch_streaming:false,pcm_streaming:false };
        assert!(base.clone().with_container_recovery(true).is_err());
        assert!(base.clone().with_decoder_policy(Some("reject")).unwrap().with_container_recovery(true).is_err());
        assert!(BackendChoice::Rust.with_container_recovery(true).is_err());
        let accept = base.with_decoder_policy(Some("accept")).unwrap();
        let enabled = accept.clone().with_container_recovery(true).unwrap();
        assert!(enabled.clone().with_patch_streaming(true).is_err());
        assert!(accept.clone().with_patch_streaming(true).unwrap().with_container_recovery(true).is_err());
        assert!(!accept.recovery_enabled());
        assert!(enabled.recovery_enabled());
        assert_ne!(accept.preprocessing(),enabled.preprocessing());
        assert_eq!(guarded_policy(enabled.preprocessing()),Some(DecoderPolicy::Accept));
    }

    #[test]
    fn streaming_fixture_proves_ring_order_and_crosses_legacy_limit() {
        let Some(exe)=std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return; };
        assert!(Command::new(&exe).arg("--test-patch-ring").status().unwrap().success());
        let mut worker=EssentiaWorker::with_timeout(PathBuf::from(&exe),Duration::from_secs(60))
            .with_decoder_policy(Some(DecoderPolicy::Accept)).with_patch_streaming(true);
        let mut count=0;
        let result=worker.analyze_stream(Path::new("long.wav"),None,|p| {
            assert_eq!(p.len(),VALUES_PER_PATCH);
            assert!(p.iter().all(|v| *v==0.25));
            count+=1;
            Ok(())
        }).unwrap();
        assert_eq!(result.count,2051);
        assert_eq!(count,2051);
        assert_eq!(result.decode_seconds,0.001);
        assert_eq!(result.features_seconds,0.002);
        let r=worker.analyze_stream(Path::new("long.wav"),Some(4),|_|Ok(())).unwrap();
        assert_eq!(r.count,4);
    }

    #[test]
    fn streaming_fixture_rejects_late_failure_and_releases_blocked_producer() {
        let Some(exe)=std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return; };
        let mut worker=EssentiaWorker::with_timeout(PathBuf::from(&exe),Duration::from_secs(10))
            .with_decoder_policy(Some(DecoderPolicy::Accept)).with_patch_streaming(true);
        for name in ["late-error.wav","missing-terminal.wav","bad-count.wav","trailing.wav","crash.wav"] {
            let mut observed=0;
            assert!(worker.analyze_stream(Path::new(name),None,|_|{observed+=1;Ok(())}).is_err(),"{name}");
            assert!(observed>0,"{name}");
        }
        assert!(worker.analyze_stream(Path::new("long.wav"),None,|_|bail!("consumer failed")).is_err());
        assert_eq!(worker.analyze_stream(Path::new("ok.wav"),None,|_|Ok(())).unwrap().count,3);
        let mut short=EssentiaWorker::with_timeout(PathBuf::from(&exe),Duration::from_secs(1))
            .with_decoder_policy(Some(DecoderPolicy::Accept)).with_patch_streaming(true);
        assert!(short.analyze_stream(Path::new("hang.wav"),None,|_|Ok(())).is_err());
        let mut strict=EssentiaWorker::with_timeout(PathBuf::from(&exe),Duration::from_secs(10))
            .with_decoder_policy(Some(DecoderPolicy::Reject)).with_patch_streaming(true);
        let err=strict.analyze_stream(Path::new("decode-warning.wav"),None,|_|Ok(())).err().unwrap();
        assert!(err.downcast_ref::<DecoderRejected>().is_some());
        let accepted=worker.analyze_stream(Path::new("decode-warning.wav"),None,|_|Ok(())).unwrap();
        assert!(accepted.decoder_diagnostics.warning_count>0);
    }

    #[test]
    fn stream_parser_rejects_invalid_coefficients_caps_and_terminal_counts() {
        let mut stream=b"PAT2".to_vec();
        stream.extend(vec![0u8;VALUES_PER_PATCH*4]);
        let mut invalid=stream.clone();
        invalid[4..8].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(read_stream_response(&mut Cursor::new(invalid),None,|_|Ok(())).is_err());
        let mut extra=stream.clone();
        extra.extend(&stream);
        assert!(read_stream_response(&mut Cursor::new(extra),Some(1),|_|Ok(())).is_err());
        assert!(read_stream_response(&mut Cursor::new(&stream[..stream.len()-1]),None,|_|Ok(())).is_err());
        stream.extend(b"END2");
        stream.extend(2u32.to_le_bytes());
        stream.extend([0u8;16]);
        assert!(read_stream_response(&mut Cursor::new(stream),None,|_|Ok(())).is_err());
    }

    #[test]
    fn pcm_streaming_selects_native_mode_and_guarded_terminal() {
        let Some(exe)=std::env::var_os("ESSENTIA_IPC_FIXTURE_EXE") else { return; };
        let worker=|policy| EssentiaWorker::with_timeout(PathBuf::from(&exe),Duration::from_secs(30))
            .with_decoder_policy(Some(policy)).with_pcm_streaming(true);
        let mut accept=worker(DecoderPolicy::Accept);
        let mut count=0;
        let result=accept.analyze_stream(Path::new("require-pcm-long.wav"),None,|p| {
            assert_eq!(p.len(),VALUES_PER_PATCH);
            count+=1;
            Ok(())
        }).unwrap();
        assert_eq!(count,2051);
        assert_eq!(result.count,count);
        assert_eq!(accept.analyze_stream(Path::new("require-pcm-long.wav"),Some(4),|_|Ok(())).unwrap().count,4);
        let result=accept.analyze_stream(Path::new("require-pcm-decode-warning.wav"),None,|_|Ok(())).unwrap();
        assert!(result.decoder_diagnostics.warning_count>0);
        let err=worker(DecoderPolicy::Reject).analyze_stream(Path::new("require-pcm-decode-warning.wav"),None,|_|Ok(())).err().unwrap();
        assert!(err.downcast_ref::<DecoderRejected>().is_some());
        assert!(accept.analyze_stream(Path::new("require-pcm-late-error.wav"),None,|_|Ok(())).is_err());
        assert!(accept.analyze(Path::new("require-pcm.wav"),None).is_err());
        let mut buffered=EssentiaWorker::with_timeout(PathBuf::from(&exe),Duration::from_secs(10))
            .with_decoder_policy(Some(DecoderPolicy::Accept)).with_patch_streaming(true);
        assert!(buffered.analyze_stream(Path::new("require-pcm.wav"),None,|_|Ok(())).is_err());
        assert!(accept.analyze_stream(Path::new("require-pcm.wav"),None,|_|Ok(())).is_ok());
    }

    #[test]
    fn pcm_profile_is_distinct_and_combination_is_rejected() {
        let base=BackendChoice::Essentia { executable:PathBuf::new(),worker_sha256:"a".repeat(64),
            deployment_sha256:None,timeout_seconds:900,decoder_policy:None,
            patch_streaming:false,container_recovery:false,pcm_streaming:false };
        assert!(base.clone().with_pcm_streaming(true).is_err());
        assert!(BackendChoice::Rust.with_pcm_streaming(true).is_err());
        for policy in ["accept","reject"] {
            let legacy=base.clone().with_decoder_policy(Some(policy)).unwrap();
            let patch=legacy.clone().with_patch_streaming(true).unwrap();
            let pcm=legacy.clone().with_pcm_streaming(true).unwrap();
            assert!(pcm.pcm_streaming() && !pcm.patch_streaming());
            assert_ne!(legacy.preprocessing(),pcm.preprocessing());
            assert_ne!(patch.preprocessing(),pcm.preprocessing());
            assert_eq!(guarded_policy(legacy.preprocessing()),guarded_policy(pcm.preprocessing()));
            assert!(patch.with_pcm_streaming(true).is_err());
            assert!(pcm.clone().with_patch_streaming(true).is_err());
            assert!(pcm.clone().with_container_recovery(true).is_err());
        }
        let recovered=base.with_decoder_policy(Some("accept")).unwrap().with_container_recovery(true).unwrap();
        assert!(recovered.with_pcm_streaming(true).is_err());
    }

    #[test]
    fn stream_profile_is_explicit_and_policy_specific() {
        let base=BackendChoice::Essentia { executable:PathBuf::new(),worker_sha256:"a".repeat(64),
            deployment_sha256:None,timeout_seconds:900,decoder_policy:None,patch_streaming:false,container_recovery:false,pcm_streaming:false };
        assert!(base.clone().with_patch_streaming(true).is_err());
        assert!(BackendChoice::Rust.with_patch_streaming(true).is_err());
        for policy in ["accept","reject"] {
            let legacy=base.clone().with_decoder_policy(Some(policy)).unwrap();
            let stream=legacy.clone().with_patch_streaming(true).unwrap();
            assert!(!legacy.patch_streaming());
            assert!(stream.patch_streaming());
            assert_ne!(legacy.preprocessing(),stream.preprocessing());
            assert_eq!(guarded_policy(legacy.preprocessing()),guarded_policy(stream.preprocessing()));
        }
    }

    #[test]
    fn backend_selection_is_explicit() {
        assert!(matches!(BackendChoice::from_cli("rust", None, 900), Ok(BackendChoice::Rust)));
        assert!(BackendChoice::from_cli("unknown", None, 900).is_err());
        assert!(BackendChoice::from_cli("essentia", None, 900).is_err());
        assert!(BackendChoice::from_cli("rust", Some(Path::new("worker")), 900).is_err());
        assert!(BackendChoice::from_cli("rust", None, 0).is_err());
        assert!(BackendChoice::from_cli("rust", None, 7201).is_err());
    }
}
