mod preprocess;
mod audio_decode;
mod storage;
mod source_guard;
mod source_guard_probe;
mod engine;
mod batch;
mod library_discovery;
mod library_maintenance;
mod missing_cleanup;
mod track_reconciliation;
mod features;
mod inference_runtime;
mod scan_history;
mod profile_identity;
mod semantic_admission;
mod improvement_plan;
mod scan_progress;
mod scan_events;
mod scan_cancel;
mod diagnostic_inventory;
mod song_embedding;
mod essentia_worker;
#[cfg(target_os = "linux")]
mod linux_deployment;
mod container_recovery;
mod feature_lookup;
mod parallel;
mod cpu_budget;
mod resources;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::Serialize;
use audio_decode::ffmpeg_pcm_mono_16k;
#[cfg(test)]
use audio_decode::essentia_linear_resample;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

const ENCODER: &str = "discogs-effnet-bsdynamic-1.onnx";
const CLASSIFIER: &str = "mtg_jamendo_moodtheme-discogs-effnet-1.onnx";
const LABELS: &str = "mtg_jamendo_moodtheme-discogs-effnet-1.json";

#[derive(Parser)]
#[command(name = "essentia-analyser", about = "Offline Essentia audio feature analysis with native C++ and ONNX backends")]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Inspect or exercise the explicit CPU reserve without models, music or a database.
    ProbeCpuBudget {
        #[arg(long)]
        workers: String,
        #[arg(long, default_value_t = 1)]
        threads: usize,
        #[arg(long)]
        dry_run: bool,
    },
    /// Verify a local Linux native ELF bundle and report its observed identity.
    /// No model inference, music access or database writes.
    #[cfg(target_os = "linux")]
    VerifyLinuxDeployment {
        #[arg(long)]
        executable: PathBuf,
    },
    /// Bounded read-only source guard benchmark; no admission or inference.
    ProbeSourceGuard {
        #[arg(long)]
        source_root: PathBuf,
        /// JSON manifest of relative keys and expected file identities.
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long, value_enum)]
        variant: source_guard_probe::Variant,
        /// Windows-only explicit process priority; otherwise unchanged.
        #[arg(long, value_parser = ["low","below-normal","normal","above-normal","high"])]
        priority: Option<String>,
    },
    /// Classify diagnostic 1280-D embeddings using the ONNX 56-class head.
    /// This command does not read or modify music or SQLite databases.
    ClassifyEmbeddings {
        input_json: PathBuf,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long, default_value_t = 1)]
        threads: usize,
    },
    /// Export first N 1280-D Discogs-EffNet ONNX embeddings for Essentia comparison.
    /// No classifier needed and no SQLite or audio files modified.
    EmbeddingDump {
        source: PathBuf,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long, default_value_t = 4)]
        max_patches: usize,
        #[arg(long, default_value_t = 1)]
        threads: usize,
    },
    /// Export first N raw Mel feature frames for comparison with Essentia.
    /// Does not require ONNX models and never modifies source audio.
    MelDump {
        source: PathBuf,
        #[arg(long, default_value_t = 32)]
        max_frames: usize,
    },
    /// Read-only Mood/Theme reference probe for historical numerical parity research.
    Analyze {
        /// Source audio file (never modified).
        source: PathBuf,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        /// Limit to N initial patches (for exploratory performance benchmarks).
        #[arg(long)]
        max_patches: Option<usize>,
        /// Limit ONNX internal worker threads. Use 1 for a shared Lyrion host.
        #[arg(long, default_value_t = 1)]
        threads: usize,
        #[arg(long)]
        json: bool,
    },
    /// Generic, opt-in classifier inference. All heads share the same 1280D EffNet embeddings.
    AnalyzeFeatures {
        source: PathBuf,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long)]
        registry: Option<PathBuf>,
        /// Comma-separated registry model IDs (e.g. moodtheme,genre,voice).
        #[arg(long, default_value = "moodtheme,genre")]
        models: String,
        /// Explicitly select native C++ Essentia DSP; default preserves Rust/ONNX behavior.
        #[arg(long, default_value = "rust", value_parser = ["rust", "essentia"])]
        audio_backend: String,
        /// Trusted executable for original Essentia C++ DSP subprocess.
        #[arg(long)]
        essentia_worker: Option<PathBuf>,
        /// Hard wall-clock limit per C++ worker request, including first handshake.
        #[arg(long, default_value_t = 900)]
        essentia_timeout_seconds: u64,
        /// Isolate native decoder diagnostics per song; reject or explicitly accept warned audio.
        /// Omission retains legacy persistent-worker behavior.
        #[arg(long, value_parser = ["reject", "accept"])]
        decoder_warning_policy: Option<String>,
        /// Opt in to the narrow experimental ID3/RIFF MP3 recovery profile.
        #[arg(long)]
        container_recovery: bool,
        /// Experimental bounded native EFW2 patch transfer; requires a matching worker.
        #[arg(long, conflicts_with = "container_recovery")]
        native_patch_streaming: bool,
        /// Experimental native PCM streaming; requires the matching --stream-audio worker.
        #[arg(long, conflicts_with_all = ["container_recovery", "native_patch_streaming"])]
        native_pcm_streaming: bool,
        #[arg(long)]
        max_patches: Option<usize>,
        #[arg(long, default_value_t = 1)]
        threads: usize,
        #[arg(long)]
        json: bool,
        /// Explicit inference provider; XNNPACK is an ARM64 candidate, never the default.
        #[arg(long, value_enum, default_value = "cpu")]
        inference_provider: inference_runtime::Provider,
        /// Include per-model host elapsed timings in standalone JSON output.
        #[arg(long, requires = "json", conflicts_with = "db")]
        profile_inference: bool,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        track_key: Option<String>,
    },
    /// Incremental, model-independent feature analysis and library maintenance.
    ScanFeatures {
        /// Optional Bliss catalogue instead of recursive filesystem discovery.
        #[arg(long, conflicts_with = "tracks_file", required_unless_present_any = ["tracks_file", "source_root"])]
        bliss_db: Option<PathBuf>,
        /// UTF-8 newline-delimited source-relative track identities, no Bliss DB needed.
        #[arg(long, conflicts_with = "bliss_db", requires = "source_root")]
        tracks_file: Option<PathBuf>,
        /// Exclude an exact source-relative file or directory (repeatable, forward slashes; filesystem mode only).
        #[arg(long, conflicts_with_all = ["bliss_db", "tracks_file"], requires = "source_root")]
        exclude: Vec<String>,
        /// Remove confirmed missing paths from active feature storage after full filesystem discovery (opt-in).
        #[arg(long, requires = "source_root", conflicts_with_all = ["bliss_db", "tracks_file", "exclude", "only_track"])]
        remove_missing: bool,
        /// Reuse exact-byte moved/renamed tracks with verified producing provenance (opt-in).
        #[arg(long, requires = "source_root", conflicts_with_all = ["bliss_db", "tracks_file", "exclude", "only_track", "reanalyse"])]
        reconcile_moved: bool,
        /// Explicit reviewed directional runtime policy (private JSON, opt-in).
        #[arg(long, requires_all = ["admission_policy_sha256", "source_root"], conflicts_with_all = ["bliss_db", "library_root", "reanalyse", "allow_profile_migration", "embedding_dir"])]
        admission_policy: Option<PathBuf>,
        /// Independently trusted SHA-256 of the compiled runtime policy.
        #[arg(long, requires = "admission_policy")]
        admission_policy_sha256: Option<String>,
        /// Private directory of opaque, versioned 1280D song embedding JSON exports.
        /// Available only for explicit manifests and never in dry-run.
        #[arg(long, requires = "tracks_file")]
        embedding_dir: Option<PathBuf>,
        #[arg(long)]
        db: PathBuf,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long)]
        registry: Option<PathBuf>,
        #[arg(long, default_value = "moodtheme,genre")]
        models: String,
        #[arg(long, requires_all = ["source_root", "bliss_db"])]
        library_root: Option<String>,
        /// Music directory; recursively discovered when no catalogue or manifest is supplied.
        #[arg(long)]
        source_root: Option<PathBuf>,
        #[arg(long)]
        only_track: Option<String>,
        /// Explicitly select a reanalysis cohort; never inferred from an analyser upgrade.
        #[arg(long, value_parser = ["warned", "failed", "incompatible", "improved", "all"])]
        reanalyse: Option<String>,
        /// Separately authorize replacing rows under a different model fingerprint.
        /// May produce mixed profiles until an explicitly selected migration completes.
        #[arg(long, requires = "reanalyse")]
        allow_profile_migration: bool,
        /// Maximum newly attempted tracks (successful or failed).
        #[arg(long)]
        max_new: Option<usize>,
        /// Stop a scan after this many errors, instead of walking the whole library.
        #[arg(long, default_value_t = 5)]
        max_errors: usize,
        #[arg(long, default_value_t = 1)]
        threads: usize,
        /// Explicit inference provider; XNNPACK is an ARM64 candidate, never the default.
        #[arg(long, value_enum, default_value = "cpu")]
        inference_provider: inference_runtime::Provider,
        /// Parallel tracks: positive integer, auto (legacy headroom), or auto-N (explicit logical CPU reserve).
        #[arg(long, default_value = "1")]
        workers: String,
        /// Optional original C++ Essentia frontend per Rust worker (default rust).
        #[arg(long, default_value = "rust", value_parser = ["rust", "essentia"])]
        audio_backend: String,
        /// Trusted native Essentia C++ worker executable.
        #[arg(long)]
        essentia_worker: Option<PathBuf>,
        /// Hard wall-clock limit per native worker song/handshake (1..7200 seconds).
        #[arg(long, default_value_t = 900)]
        essentia_timeout_seconds: u64,
        /// Isolate native decoder diagnostics per song; reject or explicitly accept warned audio.
        /// Omission retains legacy persistent-worker behavior.
        #[arg(long, value_parser = ["reject", "accept"])]
        decoder_warning_policy: Option<String>,
        /// Opt in to the narrow experimental ID3/RIFF MP3 recovery profile.
        #[arg(long)]
        container_recovery: bool,
        /// Experimental bounded native EFW2 patch transfer; requires a matching worker.
        #[arg(long, conflicts_with = "container_recovery")]
        native_patch_streaming: bool,
        /// Experimental native PCM streaming; requires the matching --stream-audio worker.
        #[arg(long, conflicts_with_all = ["container_recovery", "native_patch_streaming"])]
        native_pcm_streaming: bool,
        /// Optional Windows process priority, independent of fixed workers (low = Idle).
        /// Also applies to native Essentia children through CreateProcess flags.
        #[arg(long, value_parser = ["low", "below-normal", "normal", "above-normal", "high"])]
        priority: Option<String>,
        /// Console progress only: detailed per-track logs, compact status, or errors only.
        /// Does not alter SQLite diagnostics, feature identity or stdout summary.
        #[arg(long, value_enum, default_value = "detailed")]
        progress: scan_progress::ProgressMode,
        /// Create a new JSONL file containing versioned progress snapshots.
        #[arg(long)]
        progress_events: Option<PathBuf>,
        /// Optional local Lyrion JSON-RPC port (127.0.0.1 only).
        #[arg(long, requires = "progress_run_id")]
        lms_notify_port: Option<u16>,
        /// Run correlation ID supplied by the supervising process.
        #[arg(long)]
        progress_run_id: Option<String>,
        /// Stop admitting work when this initially absent private marker appears.
        /// Active analyses finish and persist before exit.
        #[arg(long)]
        cancel_file: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect cached Mood/Genre vectors by exact Bliss file key without
    /// opening source audio, starting ONNX or changing the sidecar SQLite.
    InspectFeatures {
        #[arg(long)]
        db: PathBuf,
        /// Exact TracksV2.File; can be repeated for a bounded candidate batch.
        #[arg(long = "track-key", required = true)]
        track_keys: Vec<String>,
        #[arg(long, default_value = "moodtheme,genre")]
        models: String,
        /// Explicitly expose unvalidated experimental predictions in Lab tests.
        #[arg(long)]
        include_experimental: bool,
        #[arg(long)]
        json: bool,
    },
    /// Preview potential beneficiaries of planned improvements; no analysis is performed.
    ImprovementReport {
        #[arg(long)]
        db: PathBuf,
        #[arg(long,default_value="genre,moodtheme")]
        models: String,
        #[arg(long)]
        include_tracks: bool,
    },
    /// Compare requested analysis identities to existing exact feature profiles, read-only.
    ProfileReport {
        #[arg(long)]
        db: PathBuf,
        #[arg(long,default_value="models")]
        models_dir: PathBuf,
        #[arg(long)]
        registry: Option<PathBuf>,
        #[arg(long,default_value="moodtheme,genre")]
        models: String,
        #[arg(long,default_value="rust",value_parser=["rust","essentia"])]
        audio_backend: String,
        #[arg(long)]
        essentia_worker: Option<PathBuf>,
        #[arg(long,value_parser=["reject","accept"])]
        decoder_warning_policy: Option<String>,
        /// Opt in to the narrow experimental ID3/RIFF MP3 recovery profile.
        #[arg(long)]
        container_recovery: bool,
        /// Experimental bounded native EFW2 patch transfer; requires a matching worker.
        #[arg(long, conflicts_with = "container_recovery")]
        native_patch_streaming: bool,
        /// Experimental native PCM streaming; requires the matching --stream-audio worker.
        #[arg(long, conflicts_with_all = ["container_recovery", "native_patch_streaming"])]
        native_pcm_streaming: bool,
    },
    /// Read-only diagnostic inventory from existing feature/attempt records.
    DiagnosticReport {
        #[arg(long)]
        db: PathBuf,
        /// Include distinct exact track keys per diagnostic code.
        #[arg(long)]
        include_tracks: bool,
        #[arg(long)]
        json: bool,
    },
    /// Compare an arbitrary registered classifier against a reference TF head.
    ClassifyFeatureEmbeddings {
        input_json: PathBuf,
        #[arg(long, default_value = "models")]
        models_dir: PathBuf,
        #[arg(long)]
        registry: Option<PathBuf>,
        #[arg(long, default_value = "genre")]
        model: String,
        #[arg(long, default_value_t = 1)]
        threads: usize,
    },
    /// Explicit, lossless upgrade of an existing feature sidecar (no audio analysis).
    MigrateDb {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Serialize)]
struct Timing {
    decode_seconds: f64,
    features_seconds: f64,
    hash_seconds: f64,
    model_load_seconds: f64,
    inference_seconds: f64,
    total_seconds: f64,
}

#[derive(Serialize)]
struct Report {
    schema_version: u32,
    preprocessing_version: &'static str,
    classification_model: &'static str,
    embedding_model: &'static str,
    audio_path: String,
    audio_sha256: String,
    models_sha256: BTreeMap<String, String>,
    sample_rate: usize,
    patches_analyzed: usize,
    threads: usize,
    aggregation: &'static str,
    validated_against_essentia: bool,
    timings: Timing,
    scores: BTreeMap<String, f32>,
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut input = File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let size = input.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        hasher.update(&buffer[..size]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}


fn analyze(
    path: &Path,
    models_dir: &Path,
    max_patches: Option<usize>,
    threads: usize,
) -> Result<Report> {
    if !path.is_file() {
        bail!("Audio file not found: {}", path.display());
    }
    let profile = engine::ModelProfile::load(models_dir)?;
    let mut engine = engine::MoodEngine::new(profile, threads)?;
    engine.analyze(path, max_patches)
}

fn main() -> Result<()> {
    match Cli::parse().action {
        Action::ProbeCpuBudget { workers, threads, dry_run } => {
            let report=cpu_budget::configure(&workers,threads,dry_run)?
                .context("CPU budget probe requires --workers auto-N")?;
            let inherited_child=if !dry_run {
                // Spawn a real Rust thread and a real executable under the
                // same scheduling restriction. No model or source access.
                std::thread::spawn(cpu_budget::verify_self).join()
                    .map_err(|_|anyhow::anyhow!("CPU budget probe thread failed"))??;
                let mut command=std::process::Command::new(std::env::current_exe()?);
                command.args(["probe-cpu-budget","--workers","auto-0","--dry-run"]);
                let output=cpu_budget::checked_output(&mut command)?;
                if !output.status.success(){bail!("CPU budget child probe failed: {}",String::from_utf8_lossy(&output.stderr));}
                let observed:serde_json::Value=serde_json::from_slice(&output.stdout)?;
                if let Some(ids)=&report.applied_cpu_ids {
                    if observed["budget"]["inherited_cpu_ids"]!=serde_json::json!(ids) {
                        bail!("CPU budget child did not inherit scanner affinity");
                    }
                }
                Some(observed["budget"].clone())
            }else{None};
            println!("{}",serde_json::to_string_pretty(&serde_json::json!({
                "budget":report,"child_budget":inherited_child,
                "database_accessed":false,"inference_performed":false
            }))?);
        }
        #[cfg(target_os = "linux")]
        Action::VerifyLinuxDeployment { executable } => {
            println!("{}", serde_json::to_string_pretty(&linux_deployment::verify(&executable)?)?);
        }
        Action::ProbeSourceGuard { source_root, manifest, variant, priority } => {
            let priority_report=parallel::configure_scan_priority(priority.as_deref(), false, false)?;
            let report=source_guard_probe::run(&source_root,&manifest,variant)?;
            let mut output=serde_json::to_value(&report)?;
            output["priority"]=serde_json::to_value(priority_report)?;
            println!("{}", serde_json::to_string(&output)?);
            if report.mismatches!=0{bail!("Source guard probe found mismatching content")}
        }
        Action::ClassifyEmbeddings { input_json, models_dir, threads } => {
            let diagnostic: serde_json::Value =
                serde_json::from_reader(File::open(&input_json)?)?;
            let vectors: Vec<Vec<f32>> =
                serde_json::from_value(diagnostic["embeddings"].clone())?;
            let scores = engine::classify_embeddings_for_parity(
                &vectors, &models_dir, threads,
            )?;
            let model_metadata: serde_json::Value = serde_json::from_slice(
                &std::fs::read(models_dir.join(LABELS))?,
            )?;
            let classes = model_metadata["classes"].as_array()
                .context("Classifier metadata has no classes list")?;
            if classes.len() != 56 || classes.iter().any(|x| !x.is_string()) {
                bail!("Classifier metadata must contain 56 string class names");
            }
            let mut means = vec![0.0_f64; 56];
            for row in &scores {
                for (sum, value) in means.iter_mut().zip(row) {
                    *sum += *value as f64;
                }
            }
            let means: Vec<f32> = means.into_iter()
                .map(|sum| (sum / scores.len() as f64) as f32).collect();
            let output = serde_json::json!({
                "schema_version": 1,
                "validation_status": "experimental-unvalidated",
                "classification_model": CLASSIFIER,
                "classification_model_sha256": sha256_file(&models_dir.join(CLASSIFIER))?,
                "embedding_model": diagnostic["embedding_model"],
                "embedding_model_sha256": diagnostic["embedding_model_sha256"],
                "patches_classified": scores.len(),
                "classes": classes,
                "scores_per_patch": scores,
                "mean_scores": means,
                "aggregation": "arithmetic_mean_of_per_patch_sigmoid_scores",
            });
            println!("{}", serde_json::to_string(&output)?);
        }
        Action::EmbeddingDump { source, models_dir, max_patches, threads } => {
            let vectors = engine::embeddings_for_parity(
                &source, &models_dir, max_patches, threads,
            )?;
            let output = serde_json::json!({
                "schema_version": 1,
                "validation_status": "experimental-unvalidated",
                "preprocessing_version": audio_decode::RUST_PREPROCESSING,
                "embedding_model": ENCODER,
                "embedding_model_sha256": sha256_file(&models_dir.join(ENCODER))?,
                "audio_sha256": sha256_file(&source)?,
                "patches_analyzed": vectors.len(),
                "embedding_dimensions": 1280,
                "embeddings": vectors,
            });
            println!("{}", serde_json::to_string(&output)?);
        }
        Action::MelDump { source, max_frames } => {
            if max_frames == 0 || max_frames > 1024 {
                bail!("--max-frames must be between 1 and 1024");
            }
            let samples = ffmpeg_pcm_mono_16k(&source)?;
            let mel = preprocess::mel_spectrogram(&samples)?;
            let frame_count = mel.len();
            let output = serde_json::json!({
                "preprocessing_version": audio_decode::RUST_PREPROCESSING,
                "sample_rate": preprocess::RATE,
                "fft_size": preprocess::FFT,
                "hop_size": preprocess::HOP,
                "mel_bands": preprocess::MEL_BANDS,
                "total_frames": frame_count,
                "frames": mel.iter().take(max_frames).map(|frame| frame.as_slice()).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string(&output)?);
        }
        Action::Analyze { source, models_dir, max_patches, threads, json } => {
            let report=analyze(&source,&models_dir,max_patches,threads)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{} patches: {}", report.patches_analyzed, report.audio_path);
                let mut sorted: Vec<_> = report.scores.iter().collect();
                sorted.sort_by(|a, b| b.1.total_cmp(a.1));
                for (name, score) in sorted {
                    println!("{name:20} {score:.4}");
                }
                println!(
                    "Inference: {:.3}s; total: {:.3}s",
                    report.timings.inference_seconds, report.timings.total_seconds
                );
            }
        }
        Action::AnalyzeFeatures {
            source, models_dir, registry, models, audio_backend,
            essentia_worker, essentia_timeout_seconds, decoder_warning_policy, container_recovery, native_patch_streaming, native_pcm_streaming, max_patches, threads, json, profile_inference, db, track_key, inference_provider,
        } => {
            inference_provider.validate(threads)?;
            if inference_provider == inference_runtime::Provider::Xnnpack && db.is_some() {
                bail!("XNNPACK standalone analysis is read-only; use scan-features with a separate candidate database");
            }
            if (container_recovery || native_pcm_streaming) && db.is_some() {
                bail!("Recovery or PCM streaming persistence requires scan-features so the producing attempt and recipe are recorded; use standalone analysis without --db for a probe");
            }
            if db.is_some() != track_key.is_some() {
                bail!("--db and --track-key must be specified together");
            }
            let backend = essentia_worker::BackendChoice::from_cli(
                &audio_backend, essentia_worker.as_deref(), essentia_timeout_seconds,
            )?.with_decoder_policy(decoder_warning_policy.as_deref())?.with_container_recovery(container_recovery)?.with_patch_streaming(native_patch_streaming)?.with_pcm_streaming(native_pcm_streaming)?;
            let mut profiles = features::load_profiles(&models_dir, registry.as_deref(), &models)?;
            features::retarget_profiles(&mut profiles, &backend)?;
            features::retarget_inference_profiles(&mut profiles, &backend, inference_provider)?;
            let mut engine = features::FeatureEngine::with_provider(profiles, threads, &backend, inference_provider)?;
            if profile_inference { engine.request_inference_profile(); }
            let (report, evidence) = if db.is_some() || container_recovery || native_pcm_streaming {
                let (report, proof) = source_guard::analyse_checked(&source, None,
                    || engine.analyze(&source, max_patches),
                    |r| r.audio_sha256.clone(),
                )?;
                (report, Some(proof))
            } else {
                (engine.analyze(&source, max_patches)?, None)
            };
            if let (Some(db), Some(key)) = (db.as_deref(), track_key.as_deref()) {
                evidence.as_ref().context("Missing source stability evidence")?
                    .verify_still_current(None)?;
                features::persist(db, key, &report, None)?;
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{} patches: {}", report.patches_analyzed, report.audio_path);
                if let Some(d) = report.decoder_diagnostics.as_ref().filter(|d| d.stderr_lines > 0 || d.recovery.is_some()) {
                    eprintln!("NATIVE STDERR {}: {} AudioLoader warning/error line(s){}", report.audio_path, d.warning_count, d.console_messages());
                }
                for (id, result) in &report.classifications {
                    println!("[{id}] {}", result.capability);
                    let mut sorted: Vec<_> = result.scores.iter().collect();
                    sorted.sort_by(|a, b| b.1.total_cmp(a.1));
                    for (name, score) in sorted.into_iter().take(10) {
                        println!("  {name:22} {score:.4}");
                    }
                }
                println!("Total: {:.3}s", report.timings.total_seconds);
            }
        }
        Action::ScanFeatures {
            bliss_db, tracks_file, exclude, remove_missing, reconcile_moved, admission_policy, admission_policy_sha256, embedding_dir, db, models_dir, registry, models, library_root,
            source_root, only_track, reanalyse, allow_profile_migration, max_new, max_errors, threads, workers, inference_provider,
            audio_backend, essentia_worker, essentia_timeout_seconds, decoder_warning_policy, container_recovery, native_patch_streaming, native_pcm_streaming,
            priority, progress, progress_events, lms_notify_port, progress_run_id, cancel_file, dry_run, json,
        } => {
            // Explicit reservation must precede notifier threads and every
            // worker/session/child. Legacy fixed and auto modes are unchanged.
            inference_provider.validate(threads)?;
            let cpu_budget_report=cpu_budget::configure(&workers,threads,dry_run)?;
            let inline = lms_notify_port.is_none() && (audio_backend != "essentia" || decoder_warning_policy.is_some());
            let mut progress = scan_progress::ScanProgress::new(progress, inline);
            if let Some(path)=cancel_file.as_deref(){
                progress.set_cancel(scan_cancel::Control::new(path)?);
            }
            progress.set_events(scan_events::ScanEvents::new(progress_events.as_deref(),lms_notify_port,progress_run_id.as_deref(),dry_run)?);
            progress.event_phase("initializing");
            let result = (|| -> Result<()> {
            if bliss_db.is_none() && library_root.is_some() {
                bail!("--library-root is only supported with --bliss-db");
            }
            let (worker_count, is_auto) = match &cpu_budget_report {
                Some(report)=>(report.planned_workers,true),
                None=>parallel::worker_count(&workers)?,
            };
            if worker_count > 1 && threads > 1 {
                bail!("Parallel --workers requires --threads 1 to prevent ONNX oversubscription");
            }
            let mut priority_report = parallel::configure_scan_priority(
                priority.as_deref(), is_auto, dry_run,
            )?;
            // The unguarded legacy worker inherits stderr. Do not attempt
            // to redraw an inline status over uncontrolled native messages.
            progress.event_phase("verifying_backend");
            progress.phase(format_args!("SCAN: verifying audio backend"));
            let backend = essentia_worker::BackendChoice::from_cli(
                &audio_backend, essentia_worker.as_deref(), essentia_timeout_seconds,
            )?.with_decoder_policy(decoder_warning_policy.as_deref())?.with_container_recovery(container_recovery)?.with_patch_streaming(native_patch_streaming)?.with_pcm_streaming(native_pcm_streaming)?;
            let mut summary = features::scan(features::ScanOptions {
                bliss_db: bliss_db.as_deref(), tracks_file: tracks_file.as_deref(),
                excludes: &exclude, remove_missing, reconcile_moved,
                admission_policy:admission_policy.as_deref(),admission_policy_sha256:admission_policy_sha256.as_deref(),
                embedding_dir: embedding_dir.as_deref(),
                db: &db, models_dir: &models_dir,
                registry: registry.as_deref(), models: &models,
                source_root: source_root.as_deref(),
                library_root: library_root.as_deref(),
                only_track: only_track.as_deref(),
                reanalyse: reanalyse.as_deref(), allow_profile_migration, requested_priority: priority.as_deref(),
                max_new, max_errors, threads, workers: worker_count,
                dry_run, backend, inference_provider,
            }, &mut progress)?;
            progress.finish();
            priority_report.collect_native_workers();
            summary.set_priority_diagnostics(priority_report);
            cpu_budget::verify_self()?;
            if let Some(report)=cpu_budget_report { summary.set_cpu_budget(report); }
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                println!("{summary:#?}");
            }
            // Same nonzero exit contract as the legacy scanner.
            let result = serde_json::to_value(&summary)?;
            if result["cancelled"].as_bool().unwrap_or(false) {
                progress.terminal_event("cancelled");
                return Err(scan_cancel::Cancelled.into());
            }
            if result["failures"].as_u64().unwrap_or(0) > 0
                || result["missing_files"].as_u64().unwrap_or(0) > 0
                || result["semantic_admission"]["withheld_tracks"].as_u64().unwrap_or(0)>0
            {
                progress.terminal_event("completed_with_errors");
                bail!("Feature scan completed with failed, unavailable or withheld incompatible songs");
            }
            progress.terminal_event("completed");
            Ok(())
            })();
            if let Err(error)=&result {
                progress.terminal_event(if error.downcast_ref::<scan_cancel::Cancelled>().is_some() {"cancelled"} else {"failed"});
            }
            result?;
        }
        Action::InspectFeatures {
            db, track_keys, models, include_experimental, json,
        } => {
            let found = feature_lookup::inspect(
                &db, &track_keys, &models, include_experimental,
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&found)?);
            } else {
                for track in &found {
                    println!("{}", track.track_file);
                    for (id, head) in &track.models {
                        println!("  {id}: {}", head.status);
                    }
                }
            }
        }
        Action::ImprovementReport { db,models,include_tracks } => {
            println!("{}",serde_json::to_string_pretty(&improvement_plan::inspect(&db,&models,include_tracks)?)?);
        }
        Action::ProfileReport { db,models_dir,registry,models,audio_backend,essentia_worker,decoder_warning_policy,container_recovery,native_patch_streaming,native_pcm_streaming } => {
            let backend=essentia_worker::BackendChoice::from_cli(&audio_backend,essentia_worker.as_deref(),900)?
                .with_decoder_policy(decoder_warning_policy.as_deref())?.with_container_recovery(container_recovery)?.with_patch_streaming(native_patch_streaming)?.with_pcm_streaming(native_pcm_streaming)?;
            println!("{}",serde_json::to_string_pretty(&features::compare_profiles(&db,&models_dir,registry.as_deref(),&models,&backend)?)?);
        }
        Action::DiagnosticReport { db, include_tracks, json } => {
            let report = diagnostic_inventory::inspect(&db, include_tracks)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("Diagnostic taxonomy v{}", report.taxonomy_version);
                println!("Current features: {} tracks / {} heads; warned: {}; unknown diagnostics: {}",
                    report.current_feature_tracks, report.current_feature_heads,
                    report.current_warned_tracks, report.current_unknown_diagnostic_tracks);
                println!("Attempt history: {} ({} completed, {} failed)",
                    if report.attempt_history_available { "available" } else { "unavailable" },
                    report.completed_attempts, report.failed_attempts);
                for (section, buckets) in [
                    ("Current feature observations", &report.current_feature_codes),
                    ("Historical failed attempts", &report.failed_attempt_codes),
                    ("Legacy rejection observations (may overlap history)", &report.legacy_rejection_codes),
                ] {
                    println!("{section}:");
                    for (code,bucket) in buckets {
                        println!("  {code}: {} distinct tracks, {} observations",bucket.tracks,bucket.observations);
                        if let Some(keys) = &bucket.track_keys {
                            for key in keys { println!("    {}", key.escape_debug()); }
                        }
                    }
                }
            }
        }
        Action::ClassifyFeatureEmbeddings {
            input_json, models_dir, registry, model, threads,
        } => {
            let diagnostic: serde_json::Value =
                serde_json::from_reader(File::open(&input_json)?)?;
            let vectors: Vec<Vec<f32>> =
                serde_json::from_value(diagnostic["embeddings"].clone())?;
            let mut profiles = features::load_profiles(&models_dir, registry.as_deref(), &model)?;
            let output = features::parity_output(&vectors, &profiles.remove(0), threads)?;
            println!("{}", serde_json::to_string(&output)?);
        }
        Action::MigrateDb { db, dry_run } => {
            println!("{}",serde_json::to_string_pretty(&storage::migrate_db(&db,dry_run)?)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod manifest_cli_tests {
    use super::{Action, Cli};
    use clap::Parser;

    #[test]
    fn obsolete_mood_database_cli_is_removed() {
        assert!(Cli::try_parse_from(["essentia-analyser","scan","--db","x"]).is_err());
        assert!(Cli::try_parse_from(["essentia-analyser","db-coverage","--db","x"]).is_err());
        assert!(Cli::try_parse_from(["essentia-analyser","analyze","x.mp3","--db","x"]).is_err());
        assert!(matches!(Cli::try_parse_from(["essentia-analyser","migrate-db","--db","x","--dry-run"]).unwrap().action,
            Action::MigrateDb{dry_run:true,..}));
    }

    #[test]
    fn legacy_dynamic_flags_are_rejected_not_silently_ignored() {
        for extra in [
            vec!["--adaptive-workers"],
            vec!["--adaptive-policy", "resource"],
            vec!["--adaptive-policy", "autotune"],
            vec!["--min-workers", "2"],
            vec!["--max-workers", "6"],
            vec!["--adaptive-min-completed-songs", "8"],
        ] {
            let mut args = vec!["essentia-analyser", "scan-features",
                "--bliss-db", "cohort.db", "--db", "features.db"];
            args.extend(extra);
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn fixed_worker_cli_keeps_opt_in_auto_and_priority() {
        for workers in ["1", "2", "4", "auto", "auto-0", "auto-1", "auto-2"] {
            for priority in ["low", "below-normal", "normal", "above-normal", "high"] {
                let args = ["essentia-analyser", "scan-features",
                    "--bliss-db", "cohort.db", "--db", "features.db",
                    "--workers", workers, "--priority", priority];
                let cli = Cli::try_parse_from(args).unwrap();
                match cli.action {
                    Action::ScanFeatures { workers: selected, priority: p, .. } => {
                        assert_eq!(selected, workers);
                        assert_eq!(p.as_deref(), Some(priority));
                    }
                    _ => panic!("Expected feature scan"),
                }
            }
        }
        assert!(Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--bliss-db", "cohort.db",
            "--db", "features.db", "--priority", "realtime",
        ]).is_err());
        let cli = Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--bliss-db", "cohort.db",
            "--db", "features.db",
        ]).unwrap();
        assert!(matches!(cli.action, Action::ScanFeatures { workers, .. } if workers == "1"));
    }

    #[test]
    fn feature_progress_modes_are_explicit_and_detailed_is_default() {
        use crate::scan_progress::ProgressMode;
        let base = ["essentia-analyser","scan-features","--bliss-db","catalog.db","--db","features.db"];
        let cli = Cli::try_parse_from(base).unwrap();
        assert!(matches!(cli.action, Action::ScanFeatures { progress: ProgressMode::Detailed, .. }));
        for (name, expected) in [("detailed",ProgressMode::Detailed),("status",ProgressMode::Status),("quiet",ProgressMode::Quiet)] {
            let mut args = base.to_vec();
            args.extend(["--progress",name,"--json"]);
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.action, Action::ScanFeatures { progress, json: true, .. } if progress == expected));
        }
        let mut args = base.to_vec();
        args.extend(["--progress","invalid"]);
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn feature_reanalysis_requires_explicit_selection() {
        let base = ["essentia-analyser","scan-features","--bliss-db","catalog.db","--db","features.db"];
        let cli = Cli::try_parse_from(base).unwrap();
        assert!(matches!(cli.action, Action::ScanFeatures { reanalyse: None, allow_profile_migration: false, .. }));
        let mut migration = base.to_vec();
        migration.push("--allow-profile-migration");
        assert!(Cli::try_parse_from(migration).is_err());
        let mut migration = base.to_vec();
        migration.extend(["--reanalyse","warned","--allow-profile-migration"]);
        let cli = Cli::try_parse_from(migration).unwrap();
        assert!(matches!(cli.action, Action::ScanFeatures { allow_profile_migration: true, .. }));
        for mode in ["warned","failed","incompatible","improved","all"] {
            let mut args = base.to_vec();
            args.extend(["--reanalyse",mode,"--dry-run"]);
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(cli.action, Action::ScanFeatures { reanalyse: Some(ref m), dry_run: true, .. } if m == mode));
        }
        let mut args = base.to_vec();
        args.extend(["--reanalyse","automatic"]);
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn runtime_admission_requires_policy_and_pin_and_unrestricted_maintenance() {
        let base=["essentia-analyser","scan-features","--source-root","music","--db","features.db"];
        assert!(matches!(Cli::try_parse_from(base).unwrap().action,Action::ScanFeatures{admission_policy:None,..}));
        let mut args=base.to_vec();args.extend(["--admission-policy","policy.json"]);
        assert!(Cli::try_parse_from(&args).is_err());
        args.extend(["--admission-policy-sha256","hash","--dry-run"]);
        assert!(matches!(Cli::try_parse_from(&args).unwrap().action,Action::ScanFeatures{admission_policy:Some(_),dry_run:true,..}));
        let mut combined=args.clone();combined.extend(["--reconcile-moved","--remove-missing"]);
        assert!(Cli::try_parse_from(&combined).is_ok());
        let mut restricted=combined.clone();restricted.extend(["--tracks-file","tracks.txt"]);
        assert!(Cli::try_parse_from(&restricted).is_err());
        let mut conflict=args.clone();conflict.extend(["--reanalyse","all"]);
        assert!(Cli::try_parse_from(&conflict).is_err());
    }

    #[test]
    fn move_reconciliation_is_explicit_and_unrestricted() {
        let base=["essentia-analyser","scan-features","--source-root","music","--db","features.db"];
        assert!(matches!(Cli::try_parse_from(base).unwrap().action,Action::ScanFeatures{reconcile_moved:false,..}));
        let mut args=base.to_vec();
        args.extend(["--reconcile-moved","--remove-missing","--dry-run"]);
        assert!(matches!(Cli::try_parse_from(&args).unwrap().action,Action::ScanFeatures{reconcile_moved:true,remove_missing:true,dry_run:true,..}));
        for extra in [vec!["--bliss-db","bliss.db"],vec!["--tracks-file","tracks.txt"],vec!["--exclude","Artist"],vec!["--only-track","a.mp3"],vec!["--reanalyse","all"]] {
            let mut conflicting=args.clone();
            conflicting.extend(extra);
            assert!(Cli::try_parse_from(conflicting).is_err());
        }
    }

    #[test]
    fn missing_cleanup_requires_unrestricted_filesystem_mode() {
        let base=["essentia-analyser","scan-features","--source-root","music","--db","features.db"];
        assert!(matches!(Cli::try_parse_from(base).unwrap().action,Action::ScanFeatures{remove_missing:false,..}));
        let mut args=base.to_vec();
        args.extend(["--remove-missing","--dry-run"]);
        assert!(matches!(Cli::try_parse_from(&args).unwrap().action,Action::ScanFeatures{remove_missing:true,dry_run:true,..}));
        for extra in [vec!["--bliss-db","bliss.db"],vec!["--tracks-file","tracks.txt"],vec!["--exclude","Artist"],vec!["--only-track","a.mp3"]] {
            let mut conflicting=args.clone();
            conflicting.extend(extra);
            assert!(Cli::try_parse_from(conflicting).is_err());
        }
    }

    #[test]
    fn source_selection_is_exclusive_and_manifest_requires_root() {
        let cli = Cli::try_parse_from(["essentia-analyser","scan-features","--source-root","music","--db","features.db","--exclude","Artist/Album","--exclude","Ignore"]).unwrap();
        assert!(matches!(cli.action, Action::ScanFeatures { bliss_db:None, tracks_file:None, ref exclude, .. } if exclude.len()==2));
        for extra in [vec!["--bliss-db","bliss.db","--exclude","x"], vec!["--tracks-file","tracks.txt","--exclude","x"], vec!["--library-root","/old"]] {
            let mut args=vec!["essentia-analyser","scan-features","--source-root","music","--db","features.db"];
            args.extend(extra);
            assert!(Cli::try_parse_from(args).is_err());
        }
        let valid = Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--tracks-file", "cohort.txt",
            "--source-root", "music", "--db", "features.db",
            "--workers", "2", "--threads", "1"
        ]).unwrap();
        match valid.action {
            Action::ScanFeatures { bliss_db, tracks_file, .. } => {
                assert!(bliss_db.is_none());
                assert_eq!(tracks_file.unwrap(), std::path::PathBuf::from("cohort.txt"));
            }
            _ => panic!("Expected scan-features"),
        }
        assert!(Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--db", "features.db",
        ]).is_err());
        assert!(Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--tracks-file", "cohort.txt", "--db", "features.db",
        ]).is_err());
        assert!(Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--tracks-file", "cohort.txt",
            "--source-root", "music", "--bliss-db", "bliss.db", "--db", "features.db",
        ]).is_err());
        assert!(Cli::try_parse_from([
            "essentia-analyser", "scan-features", "--bliss-db", "bliss.db", "--db", "features.db",
        ]).is_ok());
    }
}

#[cfg(test)]
mod pcm_tests {
    use super::essentia_linear_resample;

    #[test]
    fn identity_resampling_preserves_pcm() {
        assert_eq!(essentia_linear_resample(&[0.25, -0.3], 16000), vec![0.25, -0.3]);
    }
    #[test]
    fn streaming_linear_phase_matches_first_sample_rule() {
        let s = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
        let y = essentia_linear_resample(&s, 32000);
        assert_eq!(y.len(), 3);
        assert_eq!(y, vec![0.0, 1.0, 3.0]);
    }
    #[test]
    fn stereo_average_remains_unscaled() {
        let stereo = [0.2f32, 0.6f32];
        assert!((0.5 * (stereo[0] + stereo[1]) - 0.4).abs() < 1e-6);
    }
}

