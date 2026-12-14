//! Opt-in, capability-based classification heads sharing one EffNet embedding pass.
//! No source music or Bliss database is ever opened for writing.
use anyhow::{bail, Context, Result};
use ort::{session::{builder::GraphOptimizationLevel, Session}, value::TensorRef};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Component, Path, PathBuf},
    time::Instant,
};

use crate::{ffmpeg_pcm_mono_16k, preprocess, sha256_file, storage, Timing};
use crate::essentia_worker::{BackendChoice, EssentiaWorker};
use crate::scan_progress::ScanProgress;

const PREPROCESSING: &str = crate::audio_decode::RUST_PREPROCESSING;
const AGGREGATION: &str = "arithmetic_mean_of_per_patch_sigmoid_scores";
const SOFTMAX_AGGREGATION: &str = "arithmetic_mean_of_per_patch_softmax_scores";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputType {
    #[default]
    Sigmoid,
    Softmax,
}

impl OutputType {
    fn aggregation(self) -> &'static str {
        match self {
            Self::Sigmoid => AGGREGATION,
            Self::Softmax => SOFTMAX_AGGREGATION,
        }
    }
}

fn valid_head_scores(values: &[f32], count: usize, kind: OutputType) -> bool {
    if values.len() != count || !values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
        return false;
    }
    kind != OutputType::Softmax
        || (values.iter().map(|v| f64::from(*v)).sum::<f64>() - 1.0).abs() <= 1e-3
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    id: String,
    capability: String,
    embedding_model: String,
    classification_model: String,
    metadata: String,
    embedding_dimensions: usize,
    expected_classes: usize,
    #[serde(default)]
    output_type: OutputType,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    schema_version: u32,
    models: Vec<Descriptor>,
}

#[derive(Clone, Debug)]
pub struct Profile {
    descriptor: Descriptor,
    labels: Vec<String>,
    encoder_path: PathBuf,
    head_path: PathBuf,
    hashes: BTreeMap<String, String>,
    pub model_key: String,
}

fn safe_model_name(name: &str) -> bool {
    let path = Path::new(name);
    name.len() <= 180
        && !name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0'))
        && path.components().count() == 1
        && matches!(path.components().next(), Some(Component::Normal(_)))
        && name != "." && name != ".."
}

pub fn load_profiles(
    models_dir: &Path, registry_path: Option<&Path>, selected: &str,
) -> Result<Vec<Profile>> {
    let source = match registry_path {
        Some(file) => std::fs::read_to_string(file)
            .with_context(|| format!("Cannot read model registry {}", file.display()))?,
        None => include_str!("../model-registry.json").to_owned(),
    };
    let registry: Registry = serde_json::from_str(&source)?;
    if ![1, 2].contains(&registry.schema_version) || registry.models.is_empty() {
        bail!("Expected nonempty model registry schema_version 1 or 2");
    }
    let ids: Vec<_> = selected.split(',').map(str::trim).collect();
    if ids.is_empty() || ids.iter().any(|id| id.is_empty()) {
        bail!("--models requires comma-separated nonempty model IDs");
    }
    let mut profiles = Vec::new();
    let mut unique = HashSet::new();
    for id in ids {
        if !unique.insert(id.to_owned()) {
            bail!("Duplicate selected model: {id}");
        }
        let descriptor = registry.models.iter().find(|x| x.id == id)
            .with_context(|| format!("Unknown model '{id}' in registry"))?.clone();
        if !safe_model_name(&descriptor.embedding_model)
            || !safe_model_name(&descriptor.classification_model)
            || !safe_model_name(&descriptor.metadata)
            || descriptor.id.trim().is_empty()
            || descriptor.capability.trim().is_empty()
            || !(1..=2048).contains(&descriptor.expected_classes)
            || descriptor.embedding_dimensions != 1280
        {
            bail!("Unsupported or unsafe model registry descriptor for '{id}'");
        }
        if profiles.first().is_some_and(|first: &Profile| {
            first.descriptor.embedding_model != descriptor.embedding_model
        }) {
            bail!("Selected heads require different encoders; analyze them separately");
        }
        let encoder_path = models_dir.join(&descriptor.embedding_model);
        let head_path = models_dir.join(&descriptor.classification_model);
        let metadata_path = models_dir.join(&descriptor.metadata);
        for file in [&encoder_path, &head_path, &metadata_path] {
            if !file.is_file() {
                bail!("Missing model file {} (run scripts/download-models.ps1)", file.display());
            }
        }
        let metadata: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&metadata_path)?)?;
        let labels: Vec<String> = metadata["classes"].as_array()
            .context("Model metadata must contain 'classes' array")?
            .iter()
            .map(|x| x.as_str().map(str::to_owned).context("Invalid nonstring class label"))
            .collect::<Result<_>>()?;
        if labels.len() != descriptor.expected_classes
            || labels.iter().any(|s| s.is_empty())
            || labels.iter().collect::<HashSet<_>>().len() != labels.len()
        {
            bail!("Invalid number of unique labels for '{id}'");
        }
        // Cross-check declared semantics with official JSON metadata when present.
        if let Some(outputs) = metadata["schema"]["outputs"].as_array() {
            for output in outputs {
                if output["output_purpose"].as_str() == Some("predictions") {
                    let expected = match descriptor.output_type {
                        OutputType::Sigmoid => "Sigmoid",
                        OutputType::Softmax => "Softmax",
                    };
                    if output["op"].as_str() != Some(expected) {
                        bail!("Output type/metadata mismatch for '{id}': expected {expected}");
                    }
                }
            }
        }
        let hashes = BTreeMap::from([
            (descriptor.embedding_model.clone(), sha256_file(&encoder_path)?),
            (descriptor.classification_model.clone(), sha256_file(&head_path)?),
        ]);
        let model_key = storage::model_key_for(
            &descriptor.embedding_model, &descriptor.classification_model,
            &hashes, PREPROCESSING, descriptor.output_type.aggregation(), &labels, false,
        )?;
        profiles.push(Profile {
            descriptor, labels, encoder_path, head_path, hashes, model_key,
        });
    }
    Ok(profiles)
}

/// Profile model keys must differ for alternative preprocessing code and each
/// exact native-worker binary. Never alias the default Rust frontend cache.
pub fn retarget_profiles(profiles: &mut [Profile], backend: &BackendChoice) -> Result<()> {
    if let Some(worker_hash) = backend.worker_hash() {
        for profile in profiles {
            profile.hashes.insert(
                "essentia_cpp_worker_binary_sha256".to_owned(),
                worker_hash.to_owned(),
            );
            if let Some(deployment_hash) = backend.deployment_hash() {
                profile.hashes.insert(
                    "essentia_cpp_native_deployment_manifest_sha256".to_owned(),
                    deployment_hash.to_owned(),
                );
            }
            profile.model_key = storage::model_key_for(
                &profile.descriptor.embedding_model,
                &profile.descriptor.classification_model,
                &profile.hashes,
                backend.preprocessing(),
                profile.descriptor.output_type.aggregation(),
                &profile.labels, false,
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Serialize)]
pub struct ClassificationResult {
    pub capability: String,
    pub output_type: OutputType,
    pub aggregation: &'static str,
    pub embedding_model: String,
    pub classification_model: String,
    pub models_sha256: BTreeMap<String, String>,
    pub model_key: String,
    pub validated_against_essentia: bool,
    pub scores: BTreeMap<String, f32>,
}

/// Host-side elapsed time, not an operator trace or CPU time.
/// Only populated for explicitly requested standalone inference diagnostics.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ModelInferenceTiming {
    pub calls: usize,
    pub input_seconds: f64,
    pub run_seconds: f64,
    pub output_seconds: f64,
}

#[derive(Debug, Serialize)]
pub struct InferenceProfile {
    pub schema_version: u32,
    pub encoder: ModelInferenceTiming,
    pub heads: BTreeMap<String, ModelInferenceTiming>,
    pub patch_aggregation_seconds: f64,
}

/// Encoder-only experiment; never selected by normal scan construction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum EncoderGraphLevel {
    #[default]
    Inherited,
    Basic,
    Extended,
    Layout,
    All,
}

impl EncoderGraphLevel {
    fn ort_level(self) -> Option<GraphOptimizationLevel> {
        match self {
            Self::Inherited => None,
            Self::Basic => Some(GraphOptimizationLevel::Level1),
            Self::Extended => Some(GraphOptimizationLevel::Level2),
            Self::Layout => Some(GraphOptimizationLevel::Level3),
            Self::All => Some(GraphOptimizationLevel::All),
        }
    }
}

pub const MAX_OPERATOR_TRACE_PATCHES: usize = 16;

#[derive(Debug, Serialize)]
pub struct EncoderDiagnosticReport {
    pub schema_version: u32,
    pub graph_level: EncoderGraphLevel,
    pub ort_build_info: String,
    pub trace_file: Option<String>,
    pub encoder_session_load_seconds: f64,
    pub head_session_load_seconds: BTreeMap<String, f64>,
    pub persistence_qualified: bool,
}

#[derive(Serialize)]
pub struct FeatureReport {
    pub schema_version: u32,
    pub preprocessing_version: &'static str,
    pub aggregation: &'static str,
    pub audio_path: String,
    pub audio_sha256: String,
    pub sample_rate: usize,
    pub patches_analyzed: usize,
    pub threads: usize,
    pub timings: Timing,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_profile: Option<InferenceProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoder_diagnostics: Option<EncoderDiagnosticReport>,
    pub classifications: BTreeMap<String, ClassificationResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoder_diagnostics: Option<crate::essentia_worker::DecoderDiagnostics>,
}

pub struct FeatureEngine {
    encoder: Session,
    heads: Vec<(Profile, Session)>,
    embedding_enabled: bool,
    profile_inference: bool,
    encoder_diagnostic: Option<(EncoderGraphLevel, Option<PathBuf>)>,
    encoder_session_load_seconds: f64,
    head_session_load_seconds: BTreeMap<String, f64>,
    last_song_embedding: Option<crate::song_embedding::SongEmbedding>,
    load_secs: f64,
    counted_load: bool,
    threads: usize,
    frontend: Option<EssentiaWorker>,
    preprocessing: &'static str,
}

fn classify(session: &mut Session, vector: &[f32], count: usize, kind: OutputType) -> Result<Vec<f32>> {
    classify_profiled(session, vector, count, kind, None)
}

fn classify_profiled(
    session: &mut Session, vector: &[f32], count: usize, kind: OutputType,
    mut timing: Option<&mut ModelInferenceTiming>,
) -> Result<Vec<f32>> {
    let at = timing.is_some().then(Instant::now);
    let input = TensorRef::from_array_view(([1usize, 1280usize], vector))?;
    if let (Some(t), Some(start)) = (timing.as_deref_mut(), at) {
        t.input_seconds += start.elapsed().as_secs_f64();
    }
    let at = timing.is_some().then(Instant::now);
    let outputs = session.run(ort::inputs![input])?;
    if let (Some(t), Some(start)) = (timing.as_deref_mut(), at) {
        t.run_seconds += start.elapsed().as_secs_f64();
    }
    let at = timing.is_some().then(Instant::now);
    for output in outputs.values() {
        let (_, values) = output.try_extract_tensor::<f32>()?;
        if valid_head_scores(values, count, kind) {
            let scores = values.to_vec();
            if let (Some(t), Some(start)) = (timing.as_deref_mut(), at) {
                t.output_seconds += start.elapsed().as_secs_f64();
                t.calls += 1;
            }
            return Ok(scores);
        }
    }
    bail!("Classifier did not output {count} valid {kind:?} scores")
}

/// ONNX Runtime permits only one Environment per process (even with
/// multiple independent Sessions). Hold it for process lifetime so workers
/// cannot race the ort::init().build() singleton check.
fn feature_environment() -> Result<&'static ort::environment::Environment> {
    static ENV: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    let initialized = ENV.get_or_init(|| ort::init().build().map_err(|err| err.to_string()));
    initialized.as_ref().map_err(|err| anyhow::anyhow!(
        "ONNX Runtime process-wide initialization failed: {err}"
    ))
}

impl FeatureEngine {
    #[allow(dead_code)] // Retain legacy constructor for code paths using the Rust frontend.
    pub fn new(profiles: Vec<Profile>, threads: usize) -> Result<Self> {
        Self::with_backend(profiles, threads, &BackendChoice::Rust)
    }

    pub fn with_backend(
        profiles: Vec<Profile>, threads: usize, backend: &BackendChoice,
    ) -> Result<Self> {
        Self::with_encoder_diagnostics(profiles, threads, backend, None, None)
    }

    /// Only the standalone diagnostic CLI may construct experimental sessions.
    pub fn with_encoder_diagnostics(
        profiles: Vec<Profile>, threads: usize, backend: &BackendChoice,
        graph: Option<EncoderGraphLevel>, trace_dir: Option<&Path>,
    ) -> Result<Self> {
        if profiles.is_empty() || threads == 0 {
            bail!("At least one model and one inference thread required");
        }
        let started = Instant::now();
        let env = feature_environment()?;
        let diagnostic = graph.is_some() || trace_dir.is_some();
        let graph = graph.unwrap_or_default();
        let at = diagnostic.then(Instant::now);
        let mut builder = Session::builder(env)?
            .with_intra_threads(threads)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if let Some(level) = graph.ort_level() {
            builder = builder.with_optimization_level(level)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        let trace_root = if let Some(dir) = trace_dir {
            // Require a new directory; never overwrite another diagnostic.
            std::fs::create_dir(dir).context("Create fresh encoder trace directory")?;
            let dir = dir.canonicalize()?;
            builder = builder.with_profiling(dir.join("encoder"))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            Some(dir)
        } else { None };
        let encoder = builder.commit_from_file(&profiles[0].encoder_path)?;
        let encoder_session_load_seconds = at.map(|t| t.elapsed().as_secs_f64()).unwrap_or_default();
        let mut heads = Vec::new();
        let mut head_session_load_seconds = BTreeMap::new();
        for profile in profiles {
            let at = diagnostic.then(Instant::now);
            let session = Session::builder(env)?
                .with_intra_threads(threads)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .commit_from_file(&profile.head_path)?;
            if let Some(at) = at {
                head_session_load_seconds.insert(profile.descriptor.id.clone(), at.elapsed().as_secs_f64());
            }
            heads.push((profile, session));
        }
        let frontend = match backend {
            BackendChoice::Rust => None,
            BackendChoice::Essentia { executable, deployment_sha256, timeout_seconds, decoder_policy, container_recovery, patch_streaming, pcm_streaming, .. } =>
                Some(EssentiaWorker::with_timeout(
                    executable.clone(), std::time::Duration::from_secs(*timeout_seconds),
                ).with_verified_deployment(deployment_sha256.is_some()).with_decoder_policy(*decoder_policy).with_container_recovery(*container_recovery).with_patch_streaming(*patch_streaming).with_pcm_streaming(*pcm_streaming)),
        };
        Ok(Self { encoder, heads, load_secs: started.elapsed().as_secs_f64(),
            counted_load: false, threads, frontend,
            embedding_enabled: false, profile_inference: false, last_song_embedding: None,
            encoder_diagnostic: diagnostic.then_some((graph, trace_root)),
            encoder_session_load_seconds, head_session_load_seconds,
            preprocessing: backend.preprocessing() })
    }

    /// An opt-in f64 pooled 1280D song embedding. Legacy scans never enable it.
    pub fn request_song_embedding(&mut self) {
        self.embedding_enabled = true;
    }

    /// Opt in to bounded per-model timing, without changing the inference recipe.
    pub fn request_inference_profile(&mut self) {
        self.profile_inference = true;
    }

    pub fn take_song_embedding(&mut self) -> Option<crate::song_embedding::SongEmbedding> {
        self.last_song_embedding.take()
    }

    pub fn analyze(&mut self, path: &Path, max_patches: Option<usize>) -> Result<FeatureReport> {
        self.last_song_embedding = None;
        if self.encoder_diagnostic.as_ref().is_some_and(|(_, dir)| dir.is_some())
            && !matches!(max_patches, Some(n) if (1..=MAX_OPERATOR_TRACE_PATCHES).contains(&n))
        {
            bail!("Encoder operator trace requires 1..={MAX_OPERATOR_TRACE_PATCHES} patches");
        }
        if !path.is_file() {
            bail!("Audio file does not exist: {}", path.display());
        }
        let started = Instant::now();
        let mut embedding_sums = self.embedding_enabled
            .then(|| vec![0.0_f64; crate::song_embedding::DIMENSIONS]);
        let mut sums: Vec<Vec<f64>> = self.heads.iter()
            .map(|(profile, _)| vec![0.0; profile.labels.len()]).collect();
        let mut count=0usize;
        let mut inference_seconds=0.0;
        let profile_on = self.profile_inference;
        let mut encoder_timing = ModelInferenceTiming::default();
        let mut head_timings = profile_on.then(|| vec![ModelInferenceTiming::default(); self.heads.len()]);
        let mut patch_aggregation_seconds = 0.0;
        // The same inference and accumulation path for both protocols and
        // Rust preprocessing, preserving patch order and f64 summation.
        let encoder=&mut self.encoder;
        let heads=&mut self.heads;
        let mut infer = |patch:Vec<f32>| -> Result<()> {
            let at=Instant::now();
            let phase_at = profile_on.then(Instant::now);
            let input = TensorRef::from_array_view(([1usize, 128usize, 96usize], patch.as_slice()))?;
            if let Some(start) = phase_at {
                encoder_timing.input_seconds += start.elapsed().as_secs_f64();
            }
            let phase_at = profile_on.then(Instant::now);
            let outputs = encoder.run(ort::inputs![input])?;
            if let Some(start) = phase_at {
                encoder_timing.run_seconds += start.elapsed().as_secs_f64();
            }
            let phase_at = profile_on.then(Instant::now);
            let mut vector = None;
            for output in outputs.values() {
                let (_, tensor) = output.try_extract_tensor::<f32>()?;
                if tensor.len() == 1280 {
                    vector = Some(tensor.to_vec());
                    break;
                }
            }
            let vector = vector.context("EffNet did not output a 1280-dimensional embedding")?;
            if let Some(start) = phase_at {
                encoder_timing.output_seconds += start.elapsed().as_secs_f64();
                encoder_timing.calls += 1;
            }
            if let Some(ref mut embedding_sums) = embedding_sums {
                let phase_at = profile_on.then(Instant::now);
                crate::song_embedding::add_patch(embedding_sums, &vector)?;
                if let Some(start) = phase_at {
                    patch_aggregation_seconds += start.elapsed().as_secs_f64();
                }
            }
            for (i, (profile, session)) in heads.iter_mut().enumerate() {
                let timing = head_timings.as_mut().map(|times| &mut times[i]);
                let scores = classify_profiled(session, &vector, profile.labels.len(), profile.descriptor.output_type, timing)?;
                let phase_at = profile_on.then(Instant::now);
                for (sum, value) in sums[i].iter_mut().zip(scores) {
                    *sum += f64::from(value);
                }
                if let Some(start) = phase_at {
                    patch_aggregation_seconds += start.elapsed().as_secs_f64();
                }
            }
            count+=1;
            inference_seconds+=at.elapsed().as_secs_f64();
            Ok(())
        };
        let (decode_seconds,features_seconds,decoder_diagnostics)=match self.frontend.as_mut() {
            Some(worker) if worker.streams_patches() => {
                let native=worker.analyze_stream(path,max_patches,&mut infer)?;
                (native.decode_seconds,native.features_seconds,Some(native.decoder_diagnostics))
            }
            Some(worker) => {
                let native=worker.analyze(path,max_patches)?;
                for patch in native.patches { infer(patch)?; }
                (native.decode_seconds,native.features_seconds,native.decoder_diagnostics)
            }
            None => {
                let at=Instant::now();
                let audio=ffmpeg_pcm_mono_16k(path)?;
                let decode_seconds=at.elapsed().as_secs_f64();
                let at=Instant::now();
                let mel=preprocess::mel_spectrogram(&audio)?;
                drop(audio);
                let patches=preprocess::patches(&mel,max_patches)?;
                drop(mel);
                let features_seconds=at.elapsed().as_secs_f64();
                for patch in patches { infer(patch)?; }
                (decode_seconds,features_seconds,None)
            }
        };
        drop(infer);
        if count==0 { bail!("No complete EffNet patches"); }
        let inference_profile = head_timings.map(|times| InferenceProfile {
            schema_version: 1,
            encoder: encoder_timing,
            heads: self.heads.iter().map(|(profile, _)| profile.descriptor.id.clone()).zip(times).collect(),
            patch_aggregation_seconds,
        });
        let model_load_seconds = if self.counted_load { 0.0 } else { self.load_secs };
        self.counted_load = true;
        let mut classifications = BTreeMap::new();
        for ((profile, _), sums) in self.heads.iter().zip(sums) {
            let scores = profile.labels.iter().cloned()
                .zip(sums.into_iter().map(|v| (v / count as f64) as f32))
                .collect();
            classifications.insert(profile.descriptor.id.clone(), ClassificationResult {
                capability: profile.descriptor.capability.clone(),
                output_type: profile.descriptor.output_type,
                aggregation: profile.descriptor.output_type.aggregation(),
                embedding_model: profile.descriptor.embedding_model.clone(),
                classification_model: profile.descriptor.classification_model.clone(),
                models_sha256: profile.hashes.clone(),
                model_key: profile.model_key.clone(),
                validated_against_essentia: false,
                scores,
            });
        }
        let at_hash = Instant::now();
        let audio_hash = sha256_file(path)?;
        if let Some(ref embedding_sums) = embedding_sums {
            let profile = &self.heads[0].0;
            let model = &profile.descriptor.embedding_model;
            let model_sha = profile.hashes.get(model)
                .context("No encoder SHA256 for embedding export")?;
            self.last_song_embedding = Some(crate::song_embedding::build(
                embedding_sums, count, model, model_sha, self.preprocessing, &audio_hash,
            )?);
        }
        let hash_seconds = at_hash.elapsed().as_secs_f64();
        // Finalize the trace after inference. Trace runs are diagnostic only.
        let encoder_diagnostics = if let Some((graph, trace_root)) = &self.encoder_diagnostic {
            let trace_file = if let Some(root) = trace_root {
                let name = self.encoder.end_profiling()?;
                let actual = PathBuf::from(name).canonicalize()?;
                if !actual.is_file() || !actual.starts_with(root) {
                    bail!("Unexpected encoder trace output path");
                }
                Some(actual.display().to_string())
            } else { None };
            Some(EncoderDiagnosticReport {
                schema_version: 1, graph_level: *graph,
                ort_build_info: ort::info().to_owned(), trace_file,
                encoder_session_load_seconds: self.encoder_session_load_seconds,
                head_session_load_seconds: self.head_session_load_seconds.clone(),
                persistence_qualified: false,
            })
        } else { None };
        Ok(FeatureReport {
            schema_version: 3, preprocessing_version: self.preprocessing,
            aggregation: AGGREGATION,
            audio_path: path.display().to_string(),
            audio_sha256: audio_hash,
            sample_rate: preprocess::RATE,
            patches_analyzed: count, threads: self.threads,
            timings: Timing {
                decode_seconds, features_seconds, hash_seconds, model_load_seconds,
                inference_seconds,
                total_seconds: started.elapsed().as_secs_f64() + model_load_seconds,
            },
            inference_profile, encoder_diagnostics, classifications, decoder_diagnostics,
        })
    }
}

pub fn classify_embeddings(
    vectors: &[Vec<f32>], profile: &Profile, threads: usize,
) -> Result<Vec<Vec<f32>>> {
    if vectors.is_empty() || vectors.len() > 64 || threads == 0
        || vectors.iter().any(|v| v.len() != 1280 || v.iter().any(|x| !x.is_finite()))
    {
        bail!("Need 1..64 finite 1280D embeddings and valid thread count");
    }
    let env = feature_environment()?;
    let mut head = Session::builder(env)?
        .with_intra_threads(threads)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .commit_from_file(&profile.head_path)?;
    vectors.iter().map(|v| classify(&mut head, v, profile.labels.len(), profile.descriptor.output_type)).collect()
}

pub fn parity_output(
    vectors: &[Vec<f32>], profile: &Profile, threads: usize,
) -> Result<serde_json::Value> {
    let rows = classify_embeddings(vectors, profile, threads)?;
    let mut means = vec![0.0f64; profile.labels.len()];
    for row in &rows {
        for (mean, score) in means.iter_mut().zip(row) {
            *mean += f64::from(*score);
        }
    }
    let means: Vec<f32> = means.into_iter()
        .map(|x| (x / rows.len() as f64) as f32).collect();
    Ok(serde_json::json!({
        "schema_version": 2,
        "validation_status": "experimental-unvalidated",
        "classification_model": profile.descriptor.classification_model,
        "classification_model_sha256": profile.hashes[&profile.descriptor.classification_model],
        "patches_classified": rows.len(),
        "classes": profile.labels,
        "scores_per_patch": rows,
        "mean_scores": means,
        "aggregation": profile.descriptor.output_type.aggregation(),
        "output_type": profile.descriptor.output_type,
    }))
}

/// Versioned model-independent scores.
pub fn persist(
    db_path: &Path, track_key: &str, report: &FeatureReport,
    state: Option<(i64, i64)>,
) -> Result<()> {
    reject_diagnostic_persistence(report)?;
    let mut conn = storage::open_scan_db(db_path)?;
    persist_into(&mut conn, track_key, report, state)
}

fn persist_into(
    conn: &mut Connection, track_key: &str, report: &FeatureReport,
    state: Option<(i64, i64)>,
) -> Result<()> {
    persist_with_history(conn, track_key, report, state, None)
}

fn reject_diagnostic_persistence(report: &FeatureReport) -> Result<()> {
    if report.encoder_diagnostics.is_some() {
        bail!("Experimental encoder diagnostics cannot be persisted");
    }
    Ok(())
}

fn persist_with_history(
    conn: &mut Connection, track_key: &str, report: &FeatureReport,
    state: Option<(i64,i64)>, run_id: Option<i64>,
) -> Result<()> {
    reject_diagnostic_persistence(report)?;
    if track_key.is_empty() || track_key.trim() != track_key || track_key.contains('\0') {
        bail!("Invalid exact Bliss track key");
    }
    if report.patches_analyzed == 0 || report.audio_sha256.len() != 64
        || !report.audio_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || report.classifications.is_empty()
    {
        bail!("Malformed feature report");
    }
    let expected_policy = crate::essentia_worker::guarded_policy(report.preprocessing_version);
    match (&report.decoder_diagnostics, expected_policy) {
        (None, None) => (),
        (Some(d), Some(policy)) if d.policy == policy &&
            d.valid_capture() &&
            (policy != crate::essentia_worker::DecoderPolicy::Reject || d.warning_count == 0) => (),
        _ => bail!("Missing, inconsistent or rejected decoder diagnostics in feature report"),
    }
    if (report.preprocessing_version == crate::essentia_worker::RECOVERY_PREPROCESSING || crate::essentia_worker::is_pcm_stream_preprocessing(report.preprocessing_version)) && run_id.is_none() {
        bail!("Recovery/PCM-streaming profile persistence requires producing-attempt provenance");
    }
    if report.decoder_diagnostics.as_ref().is_some_and(|d| d.recovery.is_some()) &&
        report.preprocessing_version != crate::essentia_worker::RECOVERY_PREPROCESSING {
        bail!("Recovery evidence requires the exact recovery profile");
    }
    let tx = conn.transaction()?;
    let attempt = run_id.map(|run_id| crate::scan_history::record(
        &tx, run_id, track_key, state, "success",
        Some(crate::scan_history::SuccessEvidence {
            audio_sha256: &report.audio_sha256, patches_analyzed: report.patches_analyzed,
            diagnostics: report.decoder_diagnostics.as_ref(),
            timings: &report.timings,
            sample_rate: report.sample_rate,
        }), None,
    )).transpose()?;
    if let Some(attempt_id) = attempt {
        crate::scan_history::retire_stale_features(&tx,attempt_id,track_key,Some(&report.audio_sha256),state)?;
    }
    for (id, classifier) in &report.classifications {
        // Standalone writes have unknown run provenance, not stale links.
        tx.execute("DELETE FROM feature_attempt_links WHERE track_file=?1 AND model_id=?2",
            params![track_key,id])?;
        if let Some(attempt_id) = attempt {
            tx.execute("INSERT INTO feature_attempt_links(track_file,model_id,attempt_id) VALUES(?1,?2,?3)",
                params![track_key,id,attempt_id])?;
        }
        if classifier.aggregation != classifier.output_type.aggregation() {
            bail!("Output type/aggregation mismatch for {id}");
        }
        if id.is_empty() || classifier.scores.is_empty()
            || classifier.scores.len() > 2048
            || !valid_head_scores(
                &classifier.scores.values().copied().collect::<Vec<_>>(),
                classifier.scores.len(), classifier.output_type,
            )
        {
            bail!("Malformed classification results for {id}");
        }
        let labels: Vec<String> = classifier.scores.keys().cloned().collect();
        let key = storage::model_key_for(
            &classifier.embedding_model, &classifier.classification_model,
            &classifier.models_sha256, report.preprocessing_version,
            classifier.aggregation, &labels, classifier.validated_against_essentia,
        )?;
        if key != classifier.model_key {
            bail!("Model fingerprint mismatch for {id}");
        }
        tx.execute(
            "INSERT OR IGNORE INTO feature_models
               (model_key, embedding_model, classification_model, models_sha256_json,
                preprocessing_version, aggregation, classes_json, validated_against_essentia)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![key, classifier.embedding_model, classifier.classification_model,
                serde_json::to_string(&classifier.models_sha256)?,
                report.preprocessing_version, classifier.aggregation,
                serde_json::to_string(&labels)?, classifier.validated_against_essentia],
        )?;
        let scores: Vec<u8> = classifier.scores.values()
            .flat_map(|value| value.to_le_bytes()).collect();
        tx.execute(
            "INSERT INTO feature_tracks
                (track_file, model_id, capability, audio_sha256, model_key, scores_f32_le, patches_analyzed)
             VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(track_file, model_id) DO UPDATE SET
               capability=excluded.capability, audio_sha256=excluded.audio_sha256,
               model_key=excluded.model_key, scores_f32_le=excluded.scores_f32_le,
               patches_analyzed=excluded.patches_analyzed, analyzed_at=CURRENT_TIMESTAMP",
            params![track_key, id, classifier.capability, report.audio_sha256,
                key, scores, report.patches_analyzed as i64],
        )?;
        tx.execute("DELETE FROM feature_track_state WHERE track_file=?1 AND model_id=?2",
            params![track_key, id])?;
        if let Some((size, modified)) = state {
            tx.execute(
                "INSERT INTO feature_track_state(track_file,model_id,file_size,modified_ns,model_key)
                 VALUES(?1,?2,?3,?4,?5)",
                params![track_key, id, size, modified, key],
            )?;
        }
        if let Some(d) = &report.decoder_diagnostics {
            record_decoder_diagnostic(&tx, track_key, id, &key, Some(&report.audio_sha256),
                state, d, if d.warning_count == 0 { "clean" } else { "accepted" })?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn record_decoder_diagnostic(
    conn: &Connection, track: &str, model: &str, key: &str, hash: Option<&str>,
    state: Option<(i64, i64)>, d: &crate::essentia_worker::DecoderDiagnostics, status: &str,
) -> Result<()> {
    if !d.valid_capture() { bail!("Invalid bounded decoder message capture"); }
    conn.execute(
        "INSERT INTO feature_decode_diagnostics
         (track_file,model_id,model_key,policy,status,warning_count,stderr_lines,audio_sha256,file_size,modified_ns)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT(track_file,model_id,model_key) DO UPDATE SET
          policy=excluded.policy,status=excluded.status,warning_count=excluded.warning_count,
          stderr_lines=excluded.stderr_lines,audio_sha256=excluded.audio_sha256,
          file_size=excluded.file_size,modified_ns=excluded.modified_ns,observed_at=CURRENT_TIMESTAMP",
        params![track,model,key,d.policy.name(),status,i64::try_from(d.warning_count)?,
            i64::try_from(d.stderr_lines)?,hash,state.map(|s|s.0),state.map(|s|s.1)],
    )?;
    conn.execute(
        "INSERT INTO feature_decode_messages
         (track_file,model_id,model_key,warning_messages_json,other_stderr_messages_json,
          warning_messages_omitted,other_stderr_messages_omitted)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(track_file,model_id,model_key) DO UPDATE SET
          warning_messages_json=excluded.warning_messages_json,
          other_stderr_messages_json=excluded.other_stderr_messages_json,
          warning_messages_omitted=excluded.warning_messages_omitted,
          other_stderr_messages_omitted=excluded.other_stderr_messages_omitted",
        params![track,model,key,serde_json::to_string(&d.warning_messages)?,
            serde_json::to_string(&d.other_stderr_messages)?,
            i64::try_from(d.warning_messages_omitted())?,i64::try_from(d.other_stderr_messages_omitted())?],
    )?;
    Ok(())
}

fn record_decoder_rejection(
    conn: &mut Connection, track: &str, state: (i64,i64),
    profiles: &[Profile], error: &anyhow::Error,
) -> Result<bool> {
    let Some(rejected) = error.downcast_ref::<crate::essentia_worker::DecoderRejected>() else { return Ok(false); };
    let tx = conn.transaction()?;
    for profile in profiles {
        record_decoder_diagnostic(&tx, track, &profile.descriptor.id, &profile.model_key,
            None, Some(state), &rejected.0, "rejected")?;
        // Never allow an older feature row with this exact guarded model
        // identity to be presented as a successfully verified retry.
        // Leave rows from other models/policies and the input library alone.
        tx.execute("DELETE FROM feature_attempt_links WHERE track_file=?1 AND model_id=?2
            AND EXISTS(SELECT 1 FROM feature_tracks WHERE track_file=?1 AND model_id=?2 AND model_key=?3)",
            params![track,profile.descriptor.id,profile.model_key])?;
        tx.execute("DELETE FROM feature_tracks WHERE track_file=?1 AND model_id=?2 AND model_key=?3",
            params![track, profile.descriptor.id, profile.model_key])?;
    }
    tx.commit()?;
    Ok(true)
}

fn is_current(
    conn: &Connection, track_key: &str, profiles: &[Profile], state: (i64, i64),
) -> Result<bool> {
    if conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? < 3 {
        return Ok(false);
    }
    for profile in profiles {
        let found: i64 = conn.query_row(
            "SELECT count(*) FROM feature_track_state s
               JOIN feature_tracks t ON t.track_file=s.track_file AND t.model_id=s.model_id
             WHERE s.track_file=?1 AND s.model_id=?2 AND s.file_size=?3 AND s.modified_ns=?4
               AND s.model_key=?5 AND t.model_key=?5",
            params![track_key, profile.descriptor.id, state.0, state.1, profile.model_key],
            |row| row.get(0),
        )?;
        if found != 1 { return Ok(false); }
    }
    Ok(true)
}

#[derive(Debug, Serialize)]
pub struct ScanSummary {
    model_ids: Vec<String>,
    workers: usize,
    bliss_tracks: usize,
    checked: usize,
    up_to_date: usize,
    retained_failed: usize,
    retained_unverified: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic_admission: Option<AdmissionSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    improvement_reanalysis: Option<ImprovementSummary>,
    selection_skipped: usize,
    pending: usize,
    analyzed: usize,
    missing_files: usize,
    failures: usize,
    decoder_rejected: usize,
    decoder_warned_accepted: usize,
    limit_reached: bool,
    cancelled: bool,
    elapsed_seconds: f64,
    model_sessions_initialized: bool,
    experimental_results: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<crate::parallel::PriorityDiagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnostics: Option<ScanDiagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_cleanup: Option<crate::missing_cleanup::CleanupReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    track_reconciliation: Option<crate::track_reconciliation::MoveReport>,
}


#[derive(Debug,Serialize)]
struct ImprovementSummary {
    improvement_id:&'static str,
    history_candidates:usize,
    changed_source_skipped:usize,
    unchanged_stat_selected:usize,
}

#[derive(Debug,Serialize)]
struct AdmissionSummary {
    policy_sha256:String,
    member_policy_sha256s:Vec<String>,
    admitted_tracks:usize,
    withheld_tracks:usize,
    withheld_reasons:std::collections::BTreeMap<&'static str,usize>,
    performance:crate::semantic_admission::AdmissionPerformance,
}

impl AdmissionSummary{
    fn withhold(&mut self,reason:crate::semantic_admission::WithheldReason){
        self.withheld_tracks+=1;
        *self.withheld_reasons.entry(reason.as_str()).or_default()+=1;
    }
}

impl ScanSummary {
    pub fn set_priority_diagnostics(&mut self, report: crate::parallel::PriorityDiagnostics) {
        self.priority = Some(report);
    }
}

#[derive(Debug, Default, Serialize)]
struct ScanDiagnostics {
    /// Baseline captured before starting any scan worker; separate from
    /// the controller's later completion-driven resource samples.
    baseline: Option<crate::resources::ScanResourceBaseline>,
    /// Sum of per-song timings; overlapping workers mean these totals are NOT
    /// wall-clock durations or exclusive CPU time.
    completed_songs: usize,
    cumulative_decode_seconds: f64,
    cumulative_features_seconds: f64,
    cumulative_inference_seconds: f64,
    cumulative_hash_seconds: f64,
    cumulative_model_load_seconds: f64,
    cumulative_song_seconds: f64,
    system_load_samples: usize,
    system_cpu_average_percent: Option<f64>,
    system_cpu_max_percent: Option<f64>,
    system_ram_max_percent: Option<f64>,
    /// Minimum available physical RAM seen at resource sampling points.
    system_available_ram_min_mib: Option<f64>,
    process_working_set_max_mib: Option<f64>,
    process_private_bytes_max_mib: Option<f64>,
    /// Observed high-water estimate for the Rust process plus registered
    /// Essentia worker subprocesses. Shared pages may be counted twice.
    process_tree_working_set_max_mib: Option<f64>,
    process_tree_private_bytes_max_mib: Option<f64>,
    native_child_working_set_max_mib: Option<f64>,
    native_child_private_bytes_max_mib: Option<f64>,
    native_child_processes_max: usize,
    /// Transient child exits may race with resource enumeration: samples
    /// missing child counters are recorded but not treated as complete.
    process_tree_incomplete_samples: usize,
    /// Difference between first and last sampled Windows page-fault counter.
    /// Includes soft faults; is NOT disk page-ins or paging-file I/O.
    process_page_fault_delta: Option<u64>,
    #[serde(skip)]
    #[cfg_attr(not(windows), allow(dead_code))]
    process_first_page_fault_count: Option<u64>,
    initial_workers: usize,
    logical_cpu_capacity: usize,
    /// Effective pool capacity after limits and bounded cohort size.
    configured_max_workers: usize,
    final_workers: usize,
    peak_workers: usize,
    /// Max number of jobs dispatched but not yet collected by coordinator.
    peak_in_flight: usize,
    /// Actual worker threads inside a song's analysis path simultaneously.
    peak_active_analyses: usize,
    #[serde(skip)]
    cpu_sum: f64,
}

impl ScanDiagnostics {
    fn add(&mut self, report: &FeatureReport) {
        let t = &report.timings;
        self.completed_songs += 1;
        self.cumulative_decode_seconds += t.decode_seconds;
        self.cumulative_features_seconds += t.features_seconds;
        self.cumulative_inference_seconds += t.inference_seconds;
        self.cumulative_hash_seconds += t.hash_seconds;
        self.cumulative_model_load_seconds += t.model_load_seconds;
        self.cumulative_song_seconds += t.total_seconds;
    }

    fn sample(&mut self, load: crate::resources::LoadSample) {
        self.system_load_samples += 1;
        self.cpu_sum += load.system_cpu_percent;
        self.system_cpu_average_percent =
            Some(self.cpu_sum / self.system_load_samples as f64);
        self.system_cpu_max_percent = Some(self.system_cpu_max_percent
            .unwrap_or(0.0).max(load.system_cpu_percent));
        self.system_ram_max_percent = Some(self.system_ram_max_percent
            .unwrap_or(0.0).max(load.system_ram_percent));
        if let Some(process) = crate::resources::process_memory_diagnostics() {
            self.process_working_set_max_mib = Some(self.process_working_set_max_mib
                .unwrap_or(0.0).max(process.working_set_mib));
            self.process_private_bytes_max_mib = Some(self.process_private_bytes_max_mib
                .unwrap_or(0.0).max(process.private_bytes_mib));
            #[cfg(windows)]
            {
                let first = *self.process_first_page_fault_count
                    .get_or_insert(process.page_fault_count);
                self.process_page_fault_delta =
                    Some(process.page_fault_count.wrapping_sub(first));
            }
        }
        if let Some(tree) = crate::resources::process_tree_memory_diagnostics() {
            self.native_child_processes_max =
                self.native_child_processes_max.max(tree.registered_children);
            if tree.complete {
                self.process_tree_working_set_max_mib = Some(
                    self.process_tree_working_set_max_mib.unwrap_or(0.0)
                        .max(tree.total_working_set_mib));
                self.process_tree_private_bytes_max_mib = Some(
                    self.process_tree_private_bytes_max_mib.unwrap_or(0.0)
                        .max(tree.total_private_bytes_mib));
                self.native_child_working_set_max_mib = Some(
                    self.native_child_working_set_max_mib.unwrap_or(0.0)
                        .max(tree.child_working_set_mib));
                self.native_child_private_bytes_max_mib = Some(
                    self.native_child_private_bytes_max_mib.unwrap_or(0.0)
                        .max(tree.child_private_bytes_mib));
            } else {
                self.process_tree_incomplete_samples += 1;
            }
        }
        if let Some(memory) = crate::resources::memory_diagnostics() {
            self.system_available_ram_min_mib = Some(self.system_available_ram_min_mib
                .map_or(memory.available_physical_mib, |previous|
                    previous.min(memory.available_physical_mib)));
        }
    }
}

pub struct ScanOptions<'a> {
    pub bliss_db: Option<&'a Path>,
    pub tracks_file: Option<&'a Path>,
    pub excludes: &'a [String],
    pub remove_missing: bool,
    pub reconcile_moved: bool,
    pub admission_policy: Option<&'a Path>,
    pub admission_policy_sha256: Option<&'a str>,
    pub embedding_dir: Option<&'a Path>,
    pub db: &'a Path,
    pub models_dir: &'a Path,
    pub registry: Option<&'a Path>,
    pub models: &'a str,
    pub source_root: Option<&'a Path>,
    pub library_root: Option<&'a str>,
    pub only_track: Option<&'a str>,
    pub reanalyse: Option<&'a str>,
    pub allow_profile_migration: bool,
    pub requested_priority: Option<&'a str>,
    pub max_new: Option<usize>,
    pub max_errors: usize,
    pub threads: usize,
    pub workers: usize,
    pub dry_run: bool,
    pub backend: BackendChoice,
}

/// Keep explicit research cohorts independent of Bliss's catalog while using
/// the same scanner, worker scheduling and SQLite persistence code.
fn read_track_manifest(path: &Path) -> Result<Vec<String>> {
    use std::io::Read;
    const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
    let file = std::fs::File::open(path)
        .with_context(|| format!("Cannot open track manifest {}", path.display()))?;
    let mut content = String::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_string(&mut content)
        .with_context(|| format!("Cannot read UTF-8 track manifest {}", path.display()))?;
    if content.len() as u64 > MAX_MANIFEST_BYTES {
        bail!("Track manifest exceeds 32 MiB input limit");
    }
    let mut tracks = Vec::new();
    let mut unique = HashSet::new();
    for (index, raw) in content.lines().enumerate() {
        let key = raw.strip_suffix('\r').unwrap_or(raw);
        if key.is_empty() { continue; }
        if key.trim() != key || key.chars().any(|c| matches!(c, '\\' | ':' | '\0'))
            || key.starts_with('/')
            || key.split('/').any(|part| part.is_empty() || part == "." || part == "..")
        {
            bail!("Unsafe manifest track identity on line {}", index + 1);
        }
        if !unique.insert(key.to_owned()) {
            bail!("Duplicate manifest track identity on line {}", index + 1);
        }
        if tracks.len() >= 100_000 {
            bail!("Track manifest exceeds the 100000-song safety limit");
        }
        tracks.push(key.to_owned());
    }
    if tracks.is_empty() {
        bail!("Track manifest contains no song identities");
    }
    Ok(tracks)
}

fn selected_tracks(options: &ScanOptions<'_>, progress: &mut ScanProgress) -> Result<Vec<String>> {
    if !options.excludes.is_empty() && (options.bliss_db.is_some() || options.tracks_file.is_some()) {
        bail!("--exclude requires filesystem discovery");
    }
    if options.reconcile_moved && (options.bliss_db.is_some() || options.tracks_file.is_some()
        || !options.excludes.is_empty() || options.only_track.is_some() || options.library_root.is_some() || options.reanalyse.is_some()) {
        bail!("--reconcile-moved requires unrestricted incremental filesystem discovery");
    }
    if options.remove_missing && (options.bliss_db.is_some() || options.tracks_file.is_some()
        || !options.excludes.is_empty() || options.only_track.is_some() || options.library_root.is_some()) {
        bail!("--remove-missing requires unrestricted filesystem discovery");
    }
    let mut tracks = match (options.bliss_db, options.tracks_file) {
        (Some(db), None) => storage::bliss_files(db)?,
        (None, Some(manifest)) => {
            let root = options.source_root.context("--tracks-file requires --source-root")?;
            if options.library_root.is_some() {
                bail!("--library-root is incompatible with --tracks-file");
            }
            let root_real = std::fs::canonicalize(root)
                .context("Cannot resolve manifest --source-root")?;
            let tracks = read_track_manifest(manifest)?;
            // Deny any existing symlink that escapes the permitted local audio root.
            // Unavailable files are handled by the scanner's usual missing-file policy.
            progress.event_phase("validating_manifest");
            progress.phase(format_args!("MANIFEST: validating {} source paths", tracks.len()));
            for (index, track) in tracks.iter().enumerate() {
                progress.check_cancel()?;
                progress.update(format_args!("MANIFEST: {}/{} paths checked", index, tracks.len()), false, true);
                progress.event_manifest(index,tracks.len(),false);
                let path = crate::batch::source_path(track, None, Some(root))?;
                if let Ok(resolved) = std::fs::canonicalize(&path) {
                    if !resolved.starts_with(&root_real) {
                        bail!("Manifest track resolves outside --source-root");
                    }
                }
            }
            progress.update(format_args!("MANIFEST: {}/{} paths checked", tracks.len(), tracks.len()), true, true);
            progress.event_manifest(tracks.len(),tracks.len(),true);
            progress.finish();
            tracks
        }
        (None, None) => {
            if options.library_root.is_some() { bail!("--library-root requires --bliss-db"); }
            let root=options.source_root.context("Supply --source-root for filesystem discovery")?;
            progress.event_phase("discovering_files");
            progress.phase(format_args!("DISCOVERY: enumerating music directory"));
            let discovered=crate::library_discovery::discover(root, options.excludes, |dirs, tracks| {
                progress.check_cancel()?;
                progress.update(format_args!("DISCOVERY: {dirs} directories; {tracks} audio files"), false, true);
                Ok(())
            })?;
            progress.update(format_args!("DISCOVERY: {} directories; {} audio files; {} skipped links; {} excluded entries",
                discovered.directories, discovered.tracks.len(), discovered.skipped_links, discovered.excluded_entries), true, true);
            progress.finish();
            discovered.tracks
        }
        _ => bail!("Choose filesystem discovery, --bliss-db or --tracks-file, not multiple catalogue inputs"),
    };
    if let Some(exact) = options.only_track {
        tracks.retain(|key| key == exact);
        if tracks.is_empty() {
            bail!("Exact --only-track not found in selected tracks");
        }
    }
    Ok(tracks)
}

fn selected_source_path(options: &ScanOptions<'_>, track: &str) -> Result<PathBuf> {
    if options.bliss_db.is_none() && options.tracks_file.is_none() {
        return crate::library_discovery::checked_path(
            options.source_root.context("Missing source root")?, track);
    }
    crate::batch::source_path(track, options.library_root, options.source_root)
}

fn is_scan_complete(
    conn: &Connection, track: &str, profiles: &[Profile], state: (i64, i64),
    embedding_dir: Option<&Path>, preprocessing: &str,
) -> Result<bool> {
    if !is_current(conn, track, profiles, state)? { return Ok(false); }
    if let Some(policy) = crate::essentia_worker::guarded_policy(preprocessing) {
        let exists: bool = conn.query_row(
            "SELECT COUNT(*)=2 FROM sqlite_master WHERE type='table'
             AND name IN ('feature_decode_diagnostics','feature_decode_messages')",
            [], |r| r.get(0),
        )?;
        if !exists { return Ok(false); }
        for profile in profiles {
            let found: i64 = conn.query_row(
                "SELECT COUNT(*) FROM feature_decode_diagnostics d
                 JOIN feature_tracks t ON t.track_file=d.track_file AND t.model_id=d.model_id AND t.model_key=d.model_key
                 JOIN feature_decode_messages m ON m.track_file=d.track_file AND m.model_id=d.model_id AND m.model_key=d.model_key
                 WHERE d.track_file=?1 AND d.model_id=?2 AND d.model_key=?3
                 AND d.file_size=?4 AND d.modified_ns=?5 AND d.policy=?6 AND d.audio_sha256=t.audio_sha256
                 AND ((d.status='clean' AND d.warning_count=0)
                    OR (?6='accept' AND d.status='accepted' AND d.warning_count>0))",
                params![track,profile.descriptor.id,profile.model_key,state.0,state.1,policy.name()],
                |r| r.get(0),
            )?;
            if found != 1 { return Ok(false); }
        }
    }
    let Some(dir) = embedding_dir else { return Ok(true); };
    let profile = &profiles[0];
    let model = &profile.descriptor.embedding_model;
    let encoder_sha = profile.hashes.get(model)
        .context("Encoder SHA256 missing from model metadata")?;
    let (audio_sha, patches): (String, i64) = conn.query_row(
        "SELECT audio_sha256, patches_analyzed FROM feature_tracks
          WHERE track_file=?1 AND model_id=?2 AND model_key=?3",
        params![track, &profile.descriptor.id, &profile.model_key],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if patches <= 0 { return Ok(false); }
    crate::song_embedding::cached_matches(
        &crate::song_embedding::track_output_path(dir, track),
        track, &audio_sha, patches as usize, model, encoder_sha, preprocessing,
    )
}

fn persist_scan_output(
    conn: &mut Connection, track: &str, state: (i64, i64),
    report: &FeatureReport,
    embedding: Option<crate::song_embedding::SongEmbedding>,
    embedding_dir: Option<&Path>, run_id: i64,
) -> Result<()> {
    if let Some(dir) = embedding_dir {
        let mut embedding = embedding.context("Requested 1280D embedding was not returned")?;
        embedding.track_file = Some(track.to_owned());
        crate::song_embedding::write_or_verify(
            &crate::song_embedding::track_output_path(dir, track), &embedding,
        )?;
    }
    persist_with_history(conn, track, report, Some(state), Some(run_id))
}

/// Keep fingerprint checks strict for consumers. A new profile is not permission
/// to replace existing rows or to silently create a mixed-profile library.
fn profile_conflicts(conn: &Connection, profiles: &[Profile]) -> Result<usize> {
    if conn.pragma_query_value(None, "user_version", |r| r.get::<_,i64>(0))? < 3 {
        return Ok(0);
    }
    let mut tracks = HashSet::new();
    for p in profiles {
        let mut stmt = conn.prepare(
            "SELECT track_file FROM feature_tracks WHERE model_id=?1 AND model_key<>?2"
        )?;
        for key in stmt.query_map(params![p.descriptor.id,p.model_key], |r| r.get::<_,String>(0))? {
            tracks.insert(key?);
        }
    }
    Ok(tracks.len())
}

fn check_profile_gate(
    conn: &Connection, profiles: &[Profile], reanalyse: Option<&str>,
    allow_migration: bool, dry_run: bool,
) -> Result<()> {
    let count = profile_conflicts(conn, profiles)?;
    if count > 0 {
        if reanalyse.is_none() {
            bail!("{count} tracks use different analysis fingerprints. Existing results retained; no implicit reanalysis or mixed-profile writes. Use a separate database or explicitly select --reanalyse incompatible (preview with --dry-run).");
        }
        if !dry_run && !allow_migration {
            bail!("{count} tracks have different fingerprints. Explicit reanalysis selection alone does not authorize mixed-profile writes. Preview with --dry-run; use --allow-profile-migration only if you intend an in-place migration.");
        }
        eprintln!("PROFILE MIGRATION {}: {count} tracks have different fingerprints; readers must pin exact model keys during partial migration",
            if dry_run { "PREVIEW" } else { "OPT-IN" });
    }
    Ok(())
}

fn profile_identities(profiles: &[Profile], preprocessing: &str) -> Result<BTreeMap<String,crate::profile_identity::Identity>> {
    profiles.iter().map(|p| {
        let identity=crate::profile_identity::identity(&p.descriptor.embedding_model,
            &p.descriptor.classification_model,&p.hashes,preprocessing,
            p.descriptor.output_type.aggregation(),&p.labels,false)?;
        if identity.exact_model_key!=p.model_key { bail!("Profile identity mismatch"); }
        Ok((p.descriptor.id.clone(),identity))
    }).collect()
}

/// Read-only comparison before scheduling analysis. Does not grant migration.
pub fn compare_profiles(db:&Path, models_dir:&Path, registry:Option<&Path>, models:&str,
    backend:&BackendChoice) -> Result<serde_json::Value> {
    let mut profiles=load_profiles(models_dir,registry,models)?;
    retarget_profiles(&mut profiles,backend)?;
    let identities=profile_identities(&profiles,backend.preprocessing())?;
    let conn=storage::open_readonly_scan_db(db)?.context("Existing feature sidecar required")?;
    let comparison=crate::profile_identity::compare(&conn,&identities)?;
    Ok(serde_json::json!({"contract_version":1,"requested_profiles":identities,
        "stored_profiles":comparison,"automatic_migration":false}))
}

fn scan_recipe(options:&ScanOptions<'_>,profiles:&[Profile],
    identities:&BTreeMap<String,crate::profile_identity::Identity>)->Result<crate::profile_identity::Recipe>{
    crate::profile_identity::recipe(identities,
        profiles.iter().map(|p|(p.descriptor.id.clone(),p.labels.clone())).collect(),
        options.threads,if options.backend.recovery_enabled() { vec![crate::container_recovery::ID.to_owned()] } else if options.backend.pcm_streaming() { vec!["native-pcm-streaming-v1".into()] } else if options.backend.patch_streaming() { vec!["native-patch-streaming-v1".into()] } else { vec![] })
}

fn start_history(conn: &Connection, options: &ScanOptions<'_>, profiles: &[Profile], progress: &ScanProgress) -> Result<i64> {
    let keys = profiles.iter().map(|p| (p.descriptor.id.clone(),p.model_key.clone())).collect();
    let timeout = match &options.backend {
        BackendChoice::Essentia { timeout_seconds, .. } => Some(*timeout_seconds),
        BackendChoice::Rust => None,
    };
    let identities=profile_identities(profiles,options.backend.preprocessing())?;
    let recipe=scan_recipe(options,profiles,&identities)?;
    let settings = serde_json::json!({
        "analysis_recipe": recipe,
        "profile_identities": identities,
        "preprocessing_version": options.backend.preprocessing(),
        "decoder_warning_policy": crate::essentia_worker::guarded_policy(options.backend.preprocessing()).map(|p| p.name()),
        "model_profiles": profiles.iter().map(|p| serde_json::json!({
            "model_id": p.descriptor.id,
            "model_key": p.model_key,
            "embedding_model": p.descriptor.embedding_model,
            "classification_model": p.descriptor.classification_model,
            "models_sha256": p.hashes,
            "labels": p.labels,
            "aggregation": p.descriptor.output_type.aggregation(),
            "output_type": p.descriptor.output_type,
        })).collect::<Vec<_>>(),
        "native_worker_sha256": options.backend.worker_hash(),
        "native_deployment_sha256": options.backend.deployment_hash(),
        "native_timeout_seconds": timeout,
        "workers": options.workers,
        "threads": options.threads,
        "requested_priority": options.requested_priority,
        "console_progress": progress.mode().name(),
        "cooperative_cancel_enabled":progress.has_cancel(),
        "max_new": options.max_new,
        "max_errors": options.max_errors,
        "reanalyse": options.reanalyse,
        "improvement_reanalysis_id": if options.reanalyse==Some("improved"){Some(crate::improvement_plan::enabled_rule(&options.backend)?.id)}else{None},
        "allow_profile_migration": options.allow_profile_migration,
        "semantic_admission_policy_sha256": options.admission_policy_sha256,
        "embedding_export": options.embedding_dir.is_some(),
        "bliss_db": options.bliss_db,
        "tracks_file": options.tracks_file,
        "catalogue_source": if options.bliss_db.is_some() {"bliss"} else if options.tracks_file.is_some() {"manifest"} else {"filesystem"},
        "discovery_exclusions": options.excludes,
        "remove_missing": options.remove_missing,
        "reconcile_moved": options.reconcile_moved,
        "source_root": options.source_root,
        "library_root": options.library_root,
        "only_track": options.only_track,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    });
    crate::scan_history::start_run(conn, &settings, &keys)
}

fn select_reanalysis(
    conn: Option<&Connection>, track: &str, profiles: &[Profile], mode: Option<&str>,
) -> Result<bool> {
    let Some(mode) = mode else { return Ok(true); };
    if mode == "all" { return Ok(true); }
    let Some(conn) = conn else { return Ok(false); };
    if conn.pragma_query_value(None, "user_version", |r| r.get::<_,i64>(0))? < 3 {
        return Ok(false);
    }
    if mode == "failed" {
        let ids: Vec<_> = profiles.iter().map(|p| p.descriptor.id.as_str()).collect();
        if crate::scan_history::latest_failure(conn, track, &ids)?.is_some() { return Ok(true); }
    }
    let has_diagnostics = conn.query_row(
        "SELECT COUNT(*)=1 FROM sqlite_master WHERE type='table' AND name='feature_decode_diagnostics'",
        [], |r| r.get::<_,bool>(0),
    )?;
    for p in profiles {
        let id = &p.descriptor.id;
        let found: bool = match mode {
            "incompatible" => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM feature_tracks WHERE track_file=?1 AND model_id=?2 AND model_key<>?3)",
                params![track,id,p.model_key], |r| r.get(0),
            )?,
            "warned" if has_diagnostics => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM feature_tracks t JOIN feature_decode_diagnostics d
                 ON d.track_file=t.track_file AND d.model_id=t.model_id AND d.model_key=t.model_key AND d.audio_sha256=t.audio_sha256
                 WHERE t.track_file=?1 AND t.model_id=?2 AND d.warning_count>0 AND d.status='accepted')",
                params![track,id], |r| r.get(0),
            )?,
            "failed" if has_diagnostics => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM feature_decode_diagnostics d WHERE d.track_file=?1
                 AND d.model_id=?2 AND d.status='rejected'
                 AND NOT EXISTS(SELECT 1 FROM feature_tracks t WHERE t.track_file=d.track_file AND t.model_id=d.model_id))",
                params![track,id], |r| r.get(0),
            )?,
            _ => false,
        };
        if found { return Ok(true); }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IncrementalDecision {
    Analyze,
    Current,
    RetainUnverified,
    RetainFailed,
}

/// No explicit reanalysis selection: reuse unchanged results even if newly
/// added quality fields are missing. Missing provenance is not a clean observation.
fn incremental_decision(
    conn: &Connection, track: &str, profiles: &[Profile], state: (i64,i64),
    embedding_dir: Option<&Path>, preprocessing: &str,
) -> Result<IncrementalDecision> {
    use IncrementalDecision::*;
    if is_scan_complete(conn,track,profiles,state,embedding_dir,preprocessing)? {
        return Ok(Current);
    }
    // Embedding export is an explicit request for a separate artifact.
    if embedding_dir.is_some() { return Ok(Analyze); }
    if conn.pragma_query_value(None, "user_version", |r| r.get::<_,i64>(0))? < 3 {
        return Ok(Analyze);
    }
    // A standalone/legacy feature with unknown source state or missing
    // diagnostic capture is retained, but is NOT reported as verified current.
    let mut retained = true;
    for p in profiles {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM feature_tracks t LEFT JOIN feature_track_state s
             ON s.track_file=t.track_file AND s.model_id=t.model_id
             WHERE t.track_file=?1 AND t.model_id=?2 AND t.model_key=?3
             AND (s.track_file IS NULL OR (s.model_key=?3 AND s.file_size=?4 AND s.modified_ns=?5)))",
            params![track,p.descriptor.id,p.model_key,state.0,state.1], |r| r.get(0),
        )?;
        retained &= exists;
    }
    if retained { return Ok(RetainUnverified); }
    let ids: Vec<_> = profiles.iter().map(|p| p.descriptor.id.as_str()).collect();
    if let Some(previous_state) = crate::scan_history::latest_failure(conn,track,&ids)? {
        return Ok(if previous_state == Some(state) { RetainFailed } else { Analyze });
    }

    // Existing strict-guard databases have no append-only history. A rejected
    // observation covering every requested head at this stat is evidence of a
    // prior failed attempt, not an instruction to retry on every scan.
    let has_diagnostics = conn.query_row(
        "SELECT COUNT(*)=1 FROM sqlite_master WHERE type='table' AND name='feature_decode_diagnostics'",
        [], |r| r.get::<_,bool>(0),
    )?;
    if has_diagnostics {
        let mut rejected = true;
        for p in profiles {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM feature_decode_diagnostics d
                 WHERE d.track_file=?1 AND d.model_id=?2 AND d.status='rejected'
                 AND d.file_size=?3 AND d.modified_ns=?4
                 AND NOT EXISTS(SELECT 1 FROM feature_tracks t WHERE t.track_file=d.track_file AND t.model_id=d.model_id))",
                params![track,p.descriptor.id,state.0,state.1], |r| r.get(0),
            )?;
            rejected &= exists;
        }
        if rejected { return Ok(RetainFailed); }
    }
    Ok(Analyze)
}

fn count_retained(summary: &mut ScanSummary, decision: IncrementalDecision) -> bool {
    match decision {
        IncrementalDecision::Analyze => return false,
        IncrementalDecision::Current => summary.up_to_date += 1,
        IncrementalDecision::RetainUnverified => summary.retained_unverified += 1,
        IncrementalDecision::RetainFailed => summary.retained_failed += 1,
    }
    true
}

fn record_failed_attempt(
    conn: &mut Connection, run_id: i64, track: &str, state: (i64,i64),
    outcome: &str, error: &anyhow::Error,
) -> Result<()> {
    let tx = conn.transaction()?;
    let attempt = crate::scan_history::record(&tx,run_id,track,Some(state),outcome,None,Some(error))?;
    crate::scan_history::retire_stale_features(&tx,attempt,track,None,Some(state))?;
    tx.commit()?;
    Ok(())
}

fn record_scan_failure(
    conn: &mut Connection, run_id: i64, track: &str, state: (i64,i64),
    profiles: &[Profile], error: &anyhow::Error,
) -> Result<bool> {
    record_failed_attempt(conn,run_id,track,state,"analysis_failed",error)?;
    let rejected = error.downcast_ref::<crate::essentia_worker::DecoderRejected>().is_some();
    if rejected {
        // The history retains rejection evidence without destroying an earlier
        // successful vector or its producing diagnostic record.
        let existing: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM feature_tracks WHERE track_file=?1)",
            [track], |r| r.get(0),
        )?;
        if !existing { record_decoder_rejection(conn,track,state,profiles,error)?; }
    }
    Ok(rejected)
}

fn scan_status(progress: &mut ScanProgress, summary: &ScanSummary, started: Instant, dry_run: bool, force: bool) {
    if !progress.status_mode() && !progress.has_events() { return; }
    let counts = crate::scan_events::Counters {
        catalog_tracks: summary.bliss_tracks, checked: summary.checked,
        selected: summary.pending, analyzed: summary.analyzed, up_to_date: summary.up_to_date,
        retained_failed: summary.retained_failed, retained_unverified: summary.retained_unverified,
        selection_skipped: summary.selection_skipped, warned: summary.decoder_warned_accepted,
        failed: summary.failures, missing: summary.missing_files,
        decoder_rejected: summary.decoder_rejected, workers: summary.workers,
        limit_reached: summary.limit_reached, cancelled:summary.cancelled,
    };
    progress.event_counters(counts,force);
    if !progress.status_mode() { return; }
    let elapsed = started.elapsed().as_secs();
    let retained = counts.retained();
    let errors = counts.errors();
    let stage = if dry_run { "Preview" } else { "Scan" };
    // This denominator is the enumerated cohort, NOT the number of analyses
    // still required. Lazy scanning deliberately avoids an expensive pre-pass.
    progress.update(format_args!(
        "{stage} {:02}:{:02}:{:02} {}/{} checked; {} ok; {} selected; {} kept; {} warn; {} err",
        elapsed / 3600, (elapsed / 60) % 60, elapsed % 60,
        summary.checked, summary.bliss_tracks, summary.analyzed, summary.pending,
        retained, summary.decoder_warned_accepted, errors,
    ), force, false);
}

fn load_admission(options:&ScanOptions<'_>,profiles:&[Profile])->Result<Option<crate::semantic_admission::Admission>>{
    match (options.admission_policy,options.admission_policy_sha256){
        (None,None)=>Ok(None),
        (Some(path),Some(pin))=>{
            if options.source_root.is_none()||options.bliss_db.is_some()||options.library_root.is_some()
                ||options.reanalyse.is_some()||options.allow_profile_migration||options.embedding_dir.is_some(){
                bail!("Runtime admission requires an incremental source-root scan without reanalysis or embeddings")
            }
            let admission=crate::semantic_admission::Admission::load(path,pin)?;
            let identities=profile_identities(profiles,options.backend.preprocessing())?;
            let recipe=scan_recipe(options,profiles,&identities)?;
            let exe=crate::sha256_file(&std::env::current_exe()?)?;
            admission.check_target(&recipe,&options.backend,&exe)?;
            Ok(Some(admission))
        }
        _=>bail!("Both admission policy and trusted SHA-256 pin are required")
    }
}

fn scan_profile_gate(conn:&Connection,profiles:&[Profile],options:&ScanOptions<'_>,
    admission:Option<&crate::semantic_admission::Admission>)->Result<()>{
    if let Some(policy)=admission {policy.check_db(conn)}
    else{check_profile_gate(conn,profiles,options.reanalyse,options.allow_profile_migration,options.dry_run)}
}

fn admission_summary(admission:Option<&crate::semantic_admission::Admission>,
    performance:crate::semantic_admission::AdmissionPerformance)->Option<AdmissionSummary>{
    admission.map(|p|AdmissionSummary{policy_sha256:p.policy_sha256.clone(),member_policy_sha256s:p.member_pins(),
        admitted_tracks:0,withheld_tracks:0,withheld_reasons:Default::default(),performance})
}

fn measure_admission_step<T>(seconds:Option<&mut f64>,op:impl FnOnce()->T)->T{
    if let Some(seconds)=seconds{
        let started=Instant::now();
        let value=op();
        *seconds+=started.elapsed().as_secs_f64();
        value
    }else{op()}
}

fn withheld_relocation(track:&str,summary:&mut ScanSummary,progress:&mut ScanProgress)->bool{
    if !summary.track_reconciliation.as_ref().is_some_and(|r|r.withheld_destinations.contains(track)){
        return false
    }
    let reason=crate::semantic_admission::WithheldReason::UnverifiedRelocation;
    summary.semantic_admission.as_mut().expect("admission summary").withhold(reason);
    summary.retained_unverified+=1;
    progress.detail(format_args!("WITHHELD UNVERIFIED [{}] {track}",reason.as_str()));
    true
}

fn handle_admission(conn:Option<&Connection>,options:&ScanOptions<'_>,
    admission:Option<&crate::semantic_admission::Admission>,track:&str,state:(i64,i64),
    summary:&mut ScanSummary,progress:&mut ScanProgress)->Result<bool>{
    let Some(policy)=admission else{return Ok(false)};
    let conn=conn.context("Runtime admission requires an existing v4 database")?;
    // Even in manifest mode, independently reject descendant links/reparse
    // points before reading source bytes for admission.
    let performance=&mut summary.semantic_admission.as_mut().expect("admission summary").performance;
    let path=measure_admission_step(Some(&mut performance.admission_path_validation_seconds),
        ||crate::library_discovery::checked_path(options.source_root.context("Missing source root")?,track))?;
    performance.admission_path_component_checks+=track.split('/').count();
    use crate::semantic_admission::Decision;
    match policy.evaluate_measured(conn,track,&path,state,performance)?{
        Decision::NotApplicable=>Ok(false),
        Decision::Admitted=>{
            summary.semantic_admission.as_mut().expect("admission summary").admitted_tracks+=1;
            summary.up_to_date+=1;
            progress.detail(format_args!("ADMITTED COMPATIBLE {track}"));
            Ok(true)
        }
        Decision::Withheld(reason)=>{
            summary.semantic_admission.as_mut().expect("admission summary").withhold(reason);
            summary.retained_unverified+=1;
            progress.detail(format_args!("WITHHELD UNVERIFIED [{}] {track}",reason.as_str()));
            Ok(true)
        }
    }
}

fn improvement_selection(options:&ScanOptions<'_>)->Result<Option<crate::improvement_plan::RetrySelection>>{
    if options.reanalyse!=Some("improved"){return Ok(None)}
    if options.remove_missing||options.reconcile_moved||options.embedding_dir.is_some()
        ||options.admission_policy.is_some()||options.admission_policy_sha256.is_some(){
        bail!("Improvement reanalysis is separate from catalogue maintenance, embeddings and semantic admission")
    }
    let root=options.source_root.context("--reanalyse improved requires --source-root")?;
    Ok(Some(crate::improvement_plan::RetrySelection::new(&options.backend,root,options.library_root)?))
}

fn improvement_summary(retry:Option<&crate::improvement_plan::RetrySelection>)->Option<ImprovementSummary>{
    retry.map(|r|ImprovementSummary{improvement_id:r.rule.id,history_candidates:0,changed_source_skipped:0,unchanged_stat_selected:0})
}

/// None = not selected; Some(None) = ordinary scan/explicit old selection;
/// Some(Some(evidence)) = diagnostic-driven selection pending current stat.
fn selected_for_scan(conn:Option<&Connection>,track:&str,profiles:&[Profile],options:&ScanOptions<'_>,
    retry:Option<&crate::improvement_plan::RetrySelection>,summary:&mut ScanSummary)
    ->Result<Option<Option<crate::improvement_plan::RetryEvidence>>>{
    if let Some(retry)=retry{
        let db=conn.context("Improvement reanalysis requires an existing feature database")?;
        let ids:Vec<_>=profiles.iter().map(|p|p.descriptor.id.as_str()).collect();
        if let Some(evidence)=retry.evidence(db,track,&ids)?{
            summary.improvement_reanalysis.as_mut().expect("improvement summary").history_candidates+=1;
            return Ok(Some(Some(evidence)))
        }
    }else if select_reanalysis(conn,track,profiles,options.reanalyse)?{return Ok(Some(None))}
    summary.selection_skipped+=1;
    Ok(None)
}

fn retry_source_path(options:&ScanOptions<'_>,track:&str,retry:Option<&crate::improvement_plan::RetrySelection>)
    ->Result<(PathBuf,Option<std::fs::Metadata>)>{
    // Reuse only the fresh leaf metadata from this exact path validation.
    // The improvement retry path performs further source checks, so keep its
    // separate stat. Manifest and Bliss mappings do not produce leaf metadata.
    if retry.is_none() && options.bliss_db.is_none() && options.tracks_file.is_none(){
        let (path,meta)=crate::library_discovery::checked_path_with_metadata(
            options.source_root.context("Missing source root")?,track)?;
        return Ok((path,Some(meta)))
    }
    let path=selected_source_path(options,track)?;
    if let Some(retry)=retry{
        return retry.checked_source(&path,options.source_root.context("Missing improvement source root")?)
            .map(|path|(path,None))
    }
    Ok((path,None))
}

fn initial_source_stat(path:&Path,meta:Option<&std::fs::Metadata>,track:&str,
    summary:&mut ScanSummary)->Result<(i64,i64)>{
    let performance=summary.semantic_admission.as_mut().map(|a|&mut a.performance);
    let seconds=performance.map(|p|{
        if meta.is_some(){
            p.initial_stat_reused+=1;
            p.initial_path_component_checks+=track.split('/').count();
        }else{p.initial_stat_calls+=1;}
        &mut p.source_stat_seconds
    });
    measure_admission_step(seconds,||match meta{
        Some(meta)=>crate::batch::file_stat_from_metadata(path,meta),
        None=>crate::batch::file_stat(path),
    })
}

fn retry_stat_matches(evidence:Option<crate::improvement_plan::RetryEvidence>,state:(i64,i64),
    track:&str,summary:&mut ScanSummary,progress:&mut ScanProgress)->bool{
    let Some(evidence)=evidence else{return true};
    let report=summary.improvement_reanalysis.as_mut().expect("improvement summary");
    if evidence.state!=state{
        report.changed_source_skipped+=1;
        summary.selection_skipped+=1;
        progress.detail(format_args!("IMPROVEMENT SKIP {track}: source stat changed since attempt {}",evidence.attempt_id));
        return false
    }
    report.unchanged_stat_selected+=1;
    progress.detail(format_args!("IMPROVEMENT CANDIDATE {track}: {} (attempt {})",report.improvement_id,evidence.attempt_id));
    true
}

fn reconcile_catalogue(
    conn:Option<&mut Connection>, options:&ScanOptions<'_>, profiles:&[Profile], tracks:&[String],
    run_id:Option<i64>, progress:&mut ScanProgress, admission:Option<&crate::semantic_admission::Admission>,
) -> Result<(Option<crate::track_reconciliation::MoveReport>,Option<crate::missing_cleanup::CleanupReport>)> {
    let requested=profiles.iter().map(|p|(p.descriptor.id.clone(),p.model_key.clone())).collect();
    crate::library_maintenance::prepare(conn,crate::library_maintenance::Options {
        source_root:options.source_root,reconcile_moved:options.reconcile_moved,
        remove_missing:options.remove_missing,dry_run:options.dry_run,admission,
    },tracks,&requested,run_id,progress,
        |conn,track,state|is_scan_complete(conn,track,profiles,state,None,options.backend.preprocessing()))
}

pub fn scan(options: ScanOptions<'_>, progress: &mut ScanProgress) -> Result<ScanSummary> {
    let started = Instant::now();
    progress.check_cancel()?;
    if options.threads == 0 || options.max_new == Some(0) || options.max_errors == 0 {
        bail!("--threads, --max-new and --max-errors must be positive");
    }
    if let Some(out) = options.embedding_dir {
        if options.tracks_file.is_none() || options.dry_run {
            bail!("--embedding-dir requires --tracks-file and forbids --dry-run");
        }
        if !out.is_dir() {
            bail!("--embedding-dir must be an existing private directory");
        }
        let out_real = std::fs::canonicalize(out)?;
        for protected in [options.source_root, Some(options.models_dir)].into_iter().flatten() {
            if out_real.starts_with(std::fs::canonicalize(protected)?) {
                bail!("Embedding output directory must be outside audio and model roots");
            }
        }
    }
    progress.event_phase("verifying_profiles");
    progress.phase(format_args!("SCAN: verifying model profiles"));
    let mut profiles = load_profiles(options.models_dir, options.registry, options.models)?;
    retarget_profiles(&mut profiles, &options.backend)?;
    let admission=load_admission(&options,&profiles)?;
    let retry=improvement_selection(&options)?;
    // Cheap database-only check before NAS manifest path validation.
    if let Some(conn) = storage::open_readonly_scan_db(options.db)? {
        scan_profile_gate(&conn,&profiles,&options,admission.as_ref())?;
    } else if admission.is_some()||retry.is_some(){bail!("Admission and improvement reanalysis require an existing feature database")}
    progress.check_cancel()?;
    progress.event_phase("selecting_sources");
    progress.phase(format_args!("SCAN: selecting source tracks"));
    let selection_started=Instant::now();
    let mut admission_performance=crate::semantic_admission::AdmissionPerformance{
        initial_validation_seconds:selection_started.duration_since(started).as_secs_f64(),
        ..Default::default()
    };
    let tracks = selected_tracks(&options, progress)?;
    admission_performance.source_selection_seconds=selection_started.elapsed().as_secs_f64();
    progress.check_cancel()?;
    progress.phase(format_args!("SCAN: {} selected tracks; {}",
        tracks.len(), if options.dry_run { "read-only preview" } else { "incremental scan" }));
    let cpu_cap = crate::parallel::available_worker_capacity();
    if !options.dry_run && (options.workers == 0 || options.workers > cpu_cap) {
        bail!("Worker count must be within 1..={cpu_cap} logical CPUs available to this process");
    }
    if options.workers > 1 && options.threads > 1 {
        bail!("Parallel analysis requires --threads 1 to avoid ONNX oversubscription");
    }
    if options.workers > 1 && !options.dry_run {
        return scan_parallel(options, profiles, tracks, started, progress,admission.as_ref(),retry.as_ref(),admission_performance);
    }
    let setup_started=Instant::now();
    let mut conn = if options.dry_run {
        storage::open_readonly_scan_db(options.db)?
    } else {
        Some(storage::open_scan_db(options.db)?)
    };
    let run_id = if options.dry_run { None } else {
        let db = conn.as_ref().expect("writable database");
        scan_profile_gate(db,&profiles,&options,admission.as_ref())?;
        Some(start_history(db, &options, &profiles, progress)?)
    };
    let (track_reconciliation,missing_cleanup)=reconcile_catalogue(conn.as_mut(),&options,&profiles,&tracks,run_id,progress,admission.as_ref())?;
    admission_performance.setup_and_maintenance_seconds=setup_started.elapsed().as_secs_f64();
    let mut engine = None;
    let mut summary = ScanSummary {
        model_ids: profiles.iter().map(|p| p.descriptor.id.clone()).collect(),
        workers: if options.dry_run { 0 } else { 1 },
        bliss_tracks: tracks.len(),
        checked: 0, up_to_date: 0, retained_failed: 0, retained_unverified: 0, selection_skipped: 0, pending: 0, analyzed: 0,
        missing_files: 0, failures: 0, decoder_rejected: 0, decoder_warned_accepted: 0, limit_reached: false, cancelled: false,
        elapsed_seconds: 0.0, model_sessions_initialized: false,
        experimental_results: true,
        priority: None, diagnostics: None, missing_cleanup, track_reconciliation,
        semantic_admission:admission_summary(admission.as_ref(),admission_performance),
        improvement_reanalysis:improvement_summary(retry.as_ref()),
    };
    progress.event_phase(if options.dry_run { "previewing" } else { "analysing" });
    scan_status(progress,&summary,started,options.dry_run,true);
    for track in tracks {
        if progress.poll_cancel(){summary.cancelled=true;break;}
        // Bound attempted songs, not just successful writes. A broken ONNX
        // configuration cannot silently traverse the entire source library.
        if options.max_new.is_some_and(|max| summary.pending >= max) {
            summary.limit_reached = true;
            break;
        }
        if summary.failures + summary.missing_files >= options.max_errors {
            scan_status(progress,&summary,started,options.dry_run,true);
            bail!("Feature scan stopped after {} errors (--max-errors {}). Analyzed={}, attempted={}",
                summary.failures + summary.missing_files, options.max_errors,
                summary.analyzed, summary.pending);
        }
        summary.checked += 1;
        scan_status(progress, &summary, started, options.dry_run, false);
        let Some(evidence)=selected_for_scan(conn.as_ref(),&track,&profiles,&options,retry.as_ref(),&mut summary)? else{continue};
        let (path,initial_metadata) = match measure_admission_step(summary.semantic_admission.as_mut().map(|a|&mut a.performance.path_resolution_seconds),
            ||retry_source_path(&options,&track,retry.as_ref())) {
            Ok(source) => source,
            Err(e) => {
                if let Some(run_id) = run_id.filter(|_|retry.is_none()) {
                    crate::scan_history::record(conn.as_ref().unwrap(),run_id,&track,None,"mapping_failed",None,Some(&e))?;
                }
                summary.failures += 1;
                progress.message(format_args!("MAPPING ERROR {track}: {e:#}"));
                continue;
            }
        };
        let state = match initial_source_stat(&path,initial_metadata.as_ref(),&track,&mut summary) {
            Ok(stat) => stat,
            Err(error) => {
                if let Some(run_id) = run_id.filter(|_|retry.is_none()) {
                    crate::scan_history::record(conn.as_ref().unwrap(),run_id,&track,None,"source_unavailable",None,Some(&error))?;
                }
                summary.missing_files += 1;
                progress.message(format_args!("SOURCE UNAVAILABLE {}: {error:#}", path.display()));
                continue;
            }
        };
        if !retry_stat_matches(evidence,state,&track,&mut summary,progress){continue}
        if withheld_relocation(&track,&mut summary,progress){continue}
        if options.dry_run {
            if let Some(report)=summary.track_reconciliation.as_ref() {
                if let Some(expected)=report.planned.get(&track){
                    if *expected!=state {bail!("Source changed after reconciliation preview")}
                    if report.planned_admitted.contains(&track){
                        summary.semantic_admission.as_mut().expect("admission summary").admitted_tracks+=1;
                    }
                    summary.up_to_date+=1;
                    continue;
                }
            }
        }
        if handle_admission(conn.as_ref(),&options,admission.as_ref(),&track,state,&mut summary,progress)?{continue}
        if options.reanalyse.is_none() {
            let decision = conn.as_ref().map(|db| incremental_decision(
                db,&track,&profiles,state,options.embedding_dir,options.backend.preprocessing(),
            )).transpose()?.unwrap_or(IncrementalDecision::Analyze);
            if count_retained(&mut summary, decision) { continue; }
        }
        if progress.poll_cancel(){summary.cancelled=true;break;}
        summary.pending += 1;
        if options.dry_run {
            if let Some(mode) = options.reanalyse {
                progress.message(format_args!("REANALYSIS CANDIDATE {track}: {mode}"));
            }
            continue;
        }
        if options.max_new.is_some_and(|max| summary.analyzed >= max) {
            summary.limit_reached = true;
            break;
        }
        if engine.is_none() {
            let mut created = match FeatureEngine::with_backend(
                profiles.clone(), options.threads, &options.backend,
            ) {
                Ok(created) => created,
                Err(error) => {
                    record_failed_attempt(conn.as_mut().unwrap(),run_id.unwrap(),&track,state,"analysis_failed",&error)?;
                    summary.failures += 1;
                    progress.message(format_args!("ANALYSIS FAILED {track}: {error:#}"));
                    continue;
                }
            };
            if options.embedding_dir.is_some() {
                created.request_song_embedding();
            }
            engine = Some(created);
            summary.model_sessions_initialized = true;
        }
        let engine = engine.as_mut().expect("engine available");
        let outcome = crate::source_guard::analyse_checked(
            &path, Some(state),
            || engine.analyze(&path, None),
            |report| report.audio_sha256.clone(),
        ).and_then(|(report, evidence)| {
            evidence.verify_still_current(Some(state))?;
            persist_scan_output(
                conn.as_mut().expect("writable feature database"), &track, state,
                &report, engine.take_song_embedding(), options.embedding_dir, run_id.unwrap(),
            )?;
            Ok(report.decoder_diagnostics)
        });
        match outcome {
            Ok(diagnostics) => {
                if let Some(d) = diagnostics.filter(|d| d.stderr_lines > 0 || d.recovery.is_some()) {
                    if d.warning_count > 0 {
                        summary.decoder_warned_accepted += 1;
                        if progress.detailed() {
                            progress.detail(format_args!("DECODER WARNINGS ACCEPTED {track}: {}{}", d.warning_count, d.console_messages()));
                        }
                    } else {
                        if progress.detailed() {
                            progress.detail(format_args!("NATIVE STDERR {track}: {} line(s){}", d.stderr_lines, d.console_messages()));
                        }
                    }
                }
                summary.analyzed += 1;
                progress.completed_track(&track);
                progress.detail(format_args!("ANALYZED {} ({}/{})", track, summary.analyzed, summary.pending));
            }
            Err(error) => {
                if record_scan_failure(conn.as_mut().expect("writable feature database"),
                    run_id.unwrap(), &track, state, &profiles, &error)? {
                    summary.decoder_rejected += 1;
                }
                summary.failures += 1;
                progress.message(format_args!("ANALYSIS FAILED {track}: {error:#}"));
            }
        }
    }
    summary.elapsed_seconds = started.elapsed().as_secs_f64();
    scan_status(progress, &summary, started, options.dry_run, true);
    progress.finish();
    Ok(summary)
}

/// One music track and its exact Bliss file identity, never mutable source data.
struct FeatureJob {
    track: String,
    path: PathBuf,
    state: (i64, i64),
}

type FeatureCompletion = (
    FeatureJob,
    Result<(FeatureReport, Option<crate::song_embedding::SongEmbedding>, crate::source_guard::SourceEvidence)>,
);

#[derive(Clone, Copy)]
struct CompletionPolicy<'a> {
    expected: Option<usize>,
    embedding_dir: Option<&'a Path>,
    profiles: &'a [Profile],
    run_id: i64,
}

fn save_completion(
    rx: &std::sync::mpsc::Receiver<FeatureCompletion>,
    conn: &mut Connection,
    summary: &mut ScanSummary,
    diagnostics: &mut ScanDiagnostics,
    monitor: &mut crate::resources::ResourceMonitor,
    policy: CompletionPolicy<'_>,
    progress: &mut ScanProgress,
    started: Instant,
) -> Result<()> {
    if progress.poll_cancel(){summary.cancelled=true;}
    let (job, result) = if progress.status_mode() || progress.has_events() || progress.has_cancel() {
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(value) => break value,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if progress.poll_cancel(){summary.cancelled=true;}
                    scan_status(progress, summary, started, false, false);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    bail!("All feature workers exited before returning results");
                }
            }
        }
    } else {
        rx.recv().context("All feature workers exited before returning results")?
    };
    match result {
        Ok((report, embedding, evidence)) => match evidence
            .verify_still_current(Some(job.state))
            .and_then(|()| persist_scan_output(
                conn, &job.track, job.state, &report, embedding, policy.embedding_dir, policy.run_id,
            ))
        {
            Ok(()) => {
                diagnostics.add(&report);
                if let Some(d) = report.decoder_diagnostics.as_ref().filter(|d| d.stderr_lines > 0 || d.recovery.is_some()) {
                    if d.warning_count > 0 {
                        summary.decoder_warned_accepted += 1;
                        if progress.detailed() {
                            progress.detail(format_args!("DECODER WARNINGS ACCEPTED {}: {}{}", job.track, d.warning_count, d.console_messages()));
                        }
                    } else {
                        if progress.detailed() {
                            progress.detail(format_args!("NATIVE STDERR {}: {} line(s){}", job.track, d.stderr_lines, d.console_messages()));
                        }
                    }
                }
                summary.analyzed += 1;
                progress.completed_track(&job.track);
                if let Some(max) = policy.expected {
                    progress.detail(format_args!("ANALYZED {} ({}/{})", job.track, summary.analyzed, max));
                } else {
                    progress.detail(format_args!("ANALYZED {} (completed={}, attempted={})",
                        job.track, summary.analyzed, summary.pending));
                }
            }
            Err(err) => {
                record_failed_attempt(conn,policy.run_id,&job.track,job.state,"storage_failed",&err)?;
                summary.failures += 1;
                progress.message(format_args!("STORAGE FAILED {}: {err:#}", job.track));
            }
        },
        Err(err) => {
            if record_scan_failure(conn, policy.run_id, &job.track, job.state, policy.profiles, &err)? {
                summary.decoder_rejected += 1;
            }
            summary.failures += 1;
            progress.message(format_args!("ANALYSIS FAILED {}: {err:#}", job.track));
        }
    }
    if let Some(load) = monitor.sample() {
        diagnostics.sample(load);
    }
    if progress.poll_cancel(){summary.cancelled=true;}
    scan_status(progress, summary, started, false, false);
    Ok(())
}

/// Worker sessions are created only when a job arrives, then reused. One
/// coordinator owns SQLite and controls how many tasks are in flight, so
/// adjusting the active concurrency never discards in-progress work.
fn scan_parallel(
    options: ScanOptions<'_>,
    profiles: Vec<Profile>,
    tracks: Vec<String>,
    started: Instant,
    progress: &mut ScanProgress,
    admission:Option<&crate::semantic_admission::Admission>,
    retry:Option<&crate::improvement_plan::RetrySelection>,
    mut admission_performance:crate::semantic_admission::AdmissionPerformance,
) -> Result<ScanSummary> {
    use std::sync::{mpsc, Arc, Mutex};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let setup_started=Instant::now();
    let mut conn = storage::open_scan_db(options.db)?;
    scan_profile_gate(&conn,&profiles,&options,admission)?;
    let run_id = start_history(&conn,&options,&profiles,progress)?;
    let (track_reconciliation,missing_cleanup)=reconcile_catalogue(Some(&mut conn),&options,&profiles,&tracks,Some(run_id),progress,admission)?;
    admission_performance.setup_and_maintenance_seconds=setup_started.elapsed().as_secs_f64();
    // Scan capacity is fixed at startup, independent of the number of
    // remaining songs or temporarily idle workers.
    let pool_size = options.workers.min(tracks.len()).max(1);
    let baseline = crate::resources::scan_resource_baseline();
    let mut diagnostics = ScanDiagnostics {
        initial_workers: pool_size,
        logical_cpu_capacity: crate::parallel::available_worker_capacity(),
        configured_max_workers: pool_size,
        final_workers: pool_size,
        peak_workers: pool_size,
        baseline: Some(baseline),
        ..ScanDiagnostics::default()
    };
    let mut monitor = crate::resources::ResourceMonitor::new();
    let mut summary = ScanSummary {
        model_ids: profiles.iter().map(|p| p.descriptor.id.clone()).collect(),
        workers: pool_size, bliss_tracks: tracks.len(),
        checked: 0, up_to_date: 0, retained_failed: 0, retained_unverified: 0, selection_skipped: 0, pending: 0, analyzed: 0,
        missing_files: 0, failures: 0, decoder_rejected: 0, decoder_warned_accepted: 0, limit_reached: false, cancelled: false,
        elapsed_seconds: 0.0, model_sessions_initialized: false,
        experimental_results: true,
        priority: None, diagnostics: None, missing_cleanup, track_reconciliation,
        semantic_admission:admission_summary(admission,admission_performance),
        improvement_reanalysis:improvement_summary(retry),
    };

    progress.event_phase("analysing");
    scan_status(progress,&summary,started,false,true);
    // A single bounded task channel; only up to active jobs in flight.
    // The result channel contains small classification reports, not PCM audio.
    let (task_tx, task_rx) = mpsc::sync_channel::<FeatureJob>(pool_size);
    let task_rx = Arc::new(Mutex::new(task_rx));
    let (result_tx, result_rx) = mpsc::channel::<FeatureCompletion>();
    let active_analyses = Arc::new(AtomicUsize::new(0));
    let peak_active_analyses = Arc::new(AtomicUsize::new(0));
    let aborted = std::thread::scope(|scope| -> Result<bool> {
        // Own the sender inside the scope body. On an early error, drop it
        // before scoped-thread joining; idle workers must not wait forever.
        let task_tx=task_tx;
        for _ in 0..pool_size {
            let rx = Arc::clone(&task_rx);
            let tx = result_tx.clone();
            let profiles = profiles.clone();
            let backend = options.backend.clone();
            let active_analyses = Arc::clone(&active_analyses);
            let peak_active_analyses = Arc::clone(&peak_active_analyses);
            scope.spawn(move || {
                let mut engine: Option<FeatureEngine> = None;
                loop {
                    let task = match rx.lock() {
                        Ok(guard) => match guard.recv() {
                            Ok(task) => task,
                            Err(_) => break,
                        },
                        Err(_) => break,
                    };
                    let active = active_analyses.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_active_analyses.fetch_max(active, Ordering::SeqCst);
                    let report = crate::source_guard::analyse_checked(
                        &task.path, Some(task.state),
                        || match engine.as_mut() {
                                                Some(engine) => engine.analyze(&task.path, None)
                                                    .map(|report| (report, engine.take_song_embedding())),
                                                None => match FeatureEngine::with_backend(
                                                    profiles.clone(), options.threads, &backend,
                                                ) {
                                                    Ok(mut created) => {
                                                        if options.embedding_dir.is_some() {
                                                            created.request_song_embedding();
                                                        }
                                                        let result = created.analyze(&task.path, None)
                                                            .map(|report| (report, created.take_song_embedding()));
                                                        engine = Some(created);
                                                        result
                                                    }
                                                    Err(err) => Err(err),
                                                },
                                            },
                        |(report, _)| report.audio_sha256.clone(),
                    ).map(|((report, embedding), proof)| (report, embedding, proof));
                    active_analyses.fetch_sub(1, Ordering::SeqCst);
                    if tx.send((task, report)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(result_tx);
        let mut in_flight = 0usize;
        let mut stopped_for_errors = false;
        for track in tracks {
            if progress.poll_cancel(){summary.cancelled=true;break;}
            // max-new counts attempted tracks, not only successful writes.
            if options.max_new.is_some_and(|max| summary.pending >= max) {
                summary.limit_reached = true;
                break;
            }
            if summary.failures + summary.missing_files >= options.max_errors {
                stopped_for_errors = true;
                break;
            }
            summary.checked += 1;
            scan_status(progress, &summary, started, false, false);
            let Some(evidence)=selected_for_scan(Some(&conn),&track,&profiles,&options,retry,&mut summary)? else{continue};
            let (path,initial_metadata) = match measure_admission_step(summary.semantic_admission.as_mut().map(|a|&mut a.performance.path_resolution_seconds),
                ||retry_source_path(&options,&track,retry)) {
                Ok(source) => source,
                Err(err) => {
                    if retry.is_none(){crate::scan_history::record(&conn,run_id,&track,None,"mapping_failed",None,Some(&err))?;}
                    summary.failures += 1;
                    progress.message(format_args!("MAPPING ERROR {track}: {err:#}"));
                    continue;
                }
            };
            let state = match initial_source_stat(&path,initial_metadata.as_ref(),&track,&mut summary) {
                Ok(state) => state,
                Err(err) => {
                    if retry.is_none(){crate::scan_history::record(&conn,run_id,&track,None,"source_unavailable",None,Some(&err))?;}
                    summary.missing_files += 1;
                    progress.message(format_args!("SOURCE UNAVAILABLE {}: {err:#}", path.display()));
                    continue;
                }
            };
            if !retry_stat_matches(evidence,state,&track,&mut summary,progress){continue}
            if withheld_relocation(&track,&mut summary,progress){continue}
            if handle_admission(Some(&conn),&options,admission,&track,state,&mut summary,progress)?{continue}
            if options.reanalyse.is_none() {
                let decision = incremental_decision(
                    &conn,&track,&profiles,state,options.embedding_dir,options.backend.preprocessing(),
                )?;
                if count_retained(&mut summary, decision) { continue; }
            }
            // Do not scan ahead of the active concurrency limit; always
            // receive and persist a result before scheduling another song.
            while in_flight >= pool_size {
                let failures_before = summary.failures;
                save_completion(
                    &result_rx, &mut conn, &mut summary, &mut diagnostics,
                    &mut monitor, CompletionPolicy { expected: options.max_new, embedding_dir: options.embedding_dir, profiles: &profiles, run_id },
                    progress, started,
                )?;
                in_flight -= 1;
                if progress.poll_cancel(){summary.cancelled=true;break;}
                if summary.failures > failures_before {
                    // Stop dispatching new songs on the first inference or
                    // storage failure. Drain existing work to avoid starting
                    // a fifth failing song while four are already in flight.
                    while in_flight > 0 {
                        save_completion(
                            &result_rx, &mut conn, &mut summary, &mut diagnostics,
                            &mut monitor, CompletionPolicy { expected: options.max_new, embedding_dir: options.embedding_dir, profiles: &profiles, run_id },
                    progress, started,
                        )?;
                        in_flight -= 1;
                    }
                }
                if summary.failures + summary.missing_files >= options.max_errors {
                    stopped_for_errors = true;
                    break;
                }
            }
            if progress.poll_cancel(){summary.cancelled=true;}
            if stopped_for_errors || summary.cancelled {
                break;
            }
            task_tx.send(FeatureJob { track, path, state })
                .context("Feature work queue unexpectedly closed")?;
            summary.model_sessions_initialized = true;
            summary.pending += 1;
            in_flight += 1;
            diagnostics.peak_in_flight = diagnostics.peak_in_flight.max(in_flight);
        }
        drop(task_tx);
        // Return all in-flight reports before leaving scoped threads.
        while in_flight > 0 {
            save_completion(
                &result_rx, &mut conn, &mut summary, &mut diagnostics,
                &mut monitor, CompletionPolicy { expected: options.max_new, embedding_dir: options.embedding_dir, profiles: &profiles, run_id },
                    progress, started,
            )?;
            in_flight -= 1;
        }
        Ok(stopped_for_errors || summary.failures + summary.missing_files >= options.max_errors)
    })?;
    diagnostics.peak_active_analyses = peak_active_analyses.load(Ordering::SeqCst);
    summary.elapsed_seconds = started.elapsed().as_secs_f64();
    summary.diagnostics = Some(diagnostics);
    scan_status(progress, &summary, started, false, true);
    progress.finish();
    if aborted && !summary.cancelled {
        bail!(
            "Feature scan stopped after {} errors (limit {}). Analyzed={}, attempted={}",
            summary.failures + summary.missing_files, options.max_errors,
            summary.analyzed, summary.pending
        );
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn manifest_selection_reuses_scan_options_and_filters_exact_identity() {
        let dir = std::env::temp_dir().join(format!(
            "essentia-analyser-manifest-cohort-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let music = dir.join("music");
        std::fs::create_dir_all(music.join("Artist")).unwrap();
        std::fs::write(music.join("Artist").join("one.flac"), b"synthetic").unwrap();
        let manifest = dir.join("selected.txt");
        std::fs::write(&manifest, "Artist/one.flac\nArtist/missing.flac\n").unwrap();
        let mut options = ScanOptions {
            bliss_db: None, tracks_file: Some(manifest.as_path()), excludes: &[], remove_missing:false,reconcile_moved:false,admission_policy:None,admission_policy_sha256:None,
            embedding_dir: None, db: std::path::Path::new("unused.db"),
            models_dir: std::path::Path::new("unused-models"),
            registry: None, models: "genre",
            source_root: Some(music.as_path()), library_root: None,
            only_track: None, max_new: None, max_errors: 5,
            threads: 1, workers: 2, dry_run: true,
            backend: BackendChoice::Rust,
            reanalyse: None, allow_profile_migration: false, requested_priority: None,
        };
        // Missing audio is a scanner-stage error, not silently lost in the manifest.
        assert_eq!(selected_tracks(&options, &mut ScanProgress::new(crate::scan_progress::ProgressMode::Quiet, false)).unwrap(),
            vec!["Artist/one.flac", "Artist/missing.flac"]);
        options.tracks_file = None;
        assert_eq!(selected_tracks(&options, &mut ScanProgress::new(crate::scan_progress::ProgressMode::Quiet, false)).unwrap(), vec!["Artist/one.flac"]);
        assert!(selected_source_path(&options,"Artist/missing.flac").is_err());
        options.tracks_file = Some(manifest.as_path());
        options.only_track = Some("Artist/one.flac");
        assert_eq!(selected_tracks(&options, &mut ScanProgress::new(crate::scan_progress::ProgressMode::Quiet, false)).unwrap(), vec!["Artist/one.flac"]);
        options.only_track = Some("Artist/not-selected.flac");
        assert!(selected_tracks(&options, &mut ScanProgress::new(crate::scan_progress::ProgressMode::Quiet, false)).is_err());
        options.only_track = None;
        options.library_root = Some("/wrong");
        assert!(selected_tracks(&options, &mut ScanProgress::new(crate::scan_progress::ProgressMode::Quiet, false)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn manifest_rejects_existing_symlink_outside_source_root() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!(
            "essentia-analyser-manifest-symlink-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        let music = dir.join("music");
        std::fs::create_dir_all(&music).unwrap();
        let outside = dir.join("outside.wav");
        std::fs::write(&outside, b"synthetic").unwrap();
        symlink(&outside, music.join("linked.wav")).unwrap();
        let manifest = dir.join("selected.txt");
        std::fs::write(&manifest, "linked.wav\n").unwrap();
        let options = ScanOptions {
            bliss_db: None, tracks_file: Some(manifest.as_path()), excludes: &[], remove_missing:false,reconcile_moved:false,admission_policy:None,admission_policy_sha256:None,
            embedding_dir: None, db: std::path::Path::new("unused.db"),
            models_dir: std::path::Path::new("unused-models"),
            registry: None, models: "genre", source_root: Some(music.as_path()),
            library_root: None, only_track: None, max_new: None,
            max_errors: 5, threads: 1, workers: 2, dry_run: true,
            backend: BackendChoice::Rust,
            reanalyse: None, allow_profile_migration: false, requested_priority: None,
        };
        assert!(selected_tracks(&options, &mut ScanProgress::new(crate::scan_progress::ProgressMode::Quiet, false)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn manifest_preserves_order_and_rejects_aliases_or_duplicates() {
        let file = std::env::temp_dir().join(format!(
            "essentia-analyser-manifest-{}-{}.txt", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::write(&file, "Artist/B.flac\nArtist/A.flac\n").unwrap();
        assert_eq!(read_track_manifest(&file).unwrap(),
            vec!["Artist/B.flac", "Artist/A.flac"]);
        for contents in [
            "Artist/A.flac\nArtist/A.flac\n",
            "../outside.mp3\n",
            "Artist/./song.flac\n",
            "Artist//song.mp3\n",
            "C:/escape.mp3\n",
            "Artist\\song.mp3\n",
            "/outside/song.mp3\n",
        ] {
            std::fs::write(&file, contents).unwrap();
            assert!(read_track_manifest(&file).is_err(), "{contents:?}");
        }
        std::fs::write(&file, vec![b'a'; 32 * 1024 * 1024 + 1]).unwrap();
        assert!(read_track_manifest(&file).is_err());
        std::fs::remove_file(&file).unwrap();
    }



    fn fake_result(model_id: &str, capability: &str, count: usize) -> ClassificationResult {
        let embedding_model = "encoder.onnx".to_owned();
        let classification_model = format!("{model_id}.onnx");
        let hashes = BTreeMap::from([
            (embedding_model.clone(), "a".repeat(64)),
            (classification_model.clone(), "b".repeat(64)),
        ]);
        let scores = (0..count)
            .map(|i| (format!("label{i:03}"), i as f32 / 1000.0))
            .collect::<BTreeMap<_, _>>();
        let labels = scores.keys().cloned().collect::<Vec<_>>();
        let model_key = storage::model_key_for(
            &embedding_model, &classification_model, &hashes,
            PREPROCESSING, AGGREGATION, &labels, false,
        ).unwrap();
        ClassificationResult {
            capability: capability.to_owned(),
            output_type: OutputType::Sigmoid, aggregation: AGGREGATION,
            embedding_model, classification_model, models_sha256: hashes,
            model_key, validated_against_essentia: false, scores,
        }
    }

    fn fake_report() -> FeatureReport {
        FeatureReport {
            schema_version: 3, preprocessing_version: PREPROCESSING,
            decoder_diagnostics: None,
            inference_profile: None,
            encoder_diagnostics: None,
            aggregation: AGGREGATION, audio_path: "track.flac".to_owned(),
            audio_sha256: "c".repeat(64), sample_rate: 16000,
            patches_analyzed: 5, threads: 1,
            timings: Timing {
                decode_seconds: 0.0, features_seconds: 0.0,
                hash_seconds: 0.0, model_load_seconds: 0.0, inference_seconds: 0.0,
                total_seconds: 0.0,
            },
            classifications: BTreeMap::from([
                ("moodtheme".to_owned(), fake_result("mood", "mood_theme", 56)),
                ("genre".to_owned(), fake_result("genre", "genre", 87)),
            ]),
        }
    }

    #[test]
    fn inference_profile_is_optional_and_serializes_per_model() {
        let mut report = fake_report();
        let off = serde_json::to_value(&report).unwrap();
        assert!(off.get("inference_profile").is_none());
        report.inference_profile = Some(InferenceProfile {
            schema_version: 1,
            encoder: ModelInferenceTiming { calls: 5, run_seconds: 1.0, ..Default::default() },
            heads: BTreeMap::from([("genre".to_owned(), ModelInferenceTiming {
                calls: 5, run_seconds: 0.1, ..Default::default()
            })]),
            patch_aggregation_seconds: 0.01,
        });
        let mut on = serde_json::to_value(&report).unwrap();
        let profile = on.as_object_mut().unwrap().remove("inference_profile").unwrap();
        assert_eq!(profile["schema_version"], 1);
        assert_eq!(profile["encoder"]["calls"], 5);
        assert_eq!(profile["heads"]["genre"]["calls"], 5);
        assert_eq!(on, off);
    }

    #[test]
    fn encoder_diagnostics_are_optional_and_rejected_before_database_open() {
        let mut report = fake_report();
        assert!(serde_json::to_value(&report).unwrap().get("encoder_diagnostics").is_none());
        assert!(EncoderGraphLevel::Inherited.ort_level().is_none());
        assert!(matches!(EncoderGraphLevel::Basic.ort_level(), Some(GraphOptimizationLevel::Level1)));
        assert!(matches!(EncoderGraphLevel::Extended.ort_level(), Some(GraphOptimizationLevel::Level2)));
        assert!(matches!(EncoderGraphLevel::Layout.ort_level(), Some(GraphOptimizationLevel::Level3)));
        assert!(matches!(EncoderGraphLevel::All.ort_level(), Some(GraphOptimizationLevel::All)));
        report.encoder_diagnostics = Some(EncoderDiagnosticReport {
            schema_version: 1, graph_level: EncoderGraphLevel::All,
            ort_build_info: "fixture".into(), trace_file: None,
            encoder_session_load_seconds: 0.1, head_session_load_seconds: BTreeMap::new(),
            persistence_qualified: false,
        });
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["encoder_diagnostics"]["graph_level"], "all");
        assert_eq!(value["encoder_diagnostics"]["persistence_qualified"], false);
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("must-not-exist.db");
        assert!(persist(&db, "track.mp3", &report, None).is_err());
        assert!(!db.exists());
        let mut conn = Connection::open_in_memory().unwrap();
        assert!(persist_with_history(&mut conn, "track.mp3", &report, None, None).is_err());
    }

    fn test_profiles(report: &FeatureReport) -> Vec<Profile> {
        report.classifications.iter().map(|(id, c)| {
            let labels: Vec<_> = c.scores.keys().cloned().collect();
            Profile {
                descriptor: Descriptor {
                    id: id.clone(), capability: c.capability.clone(),
                    embedding_model: c.embedding_model.clone(),
                    classification_model: c.classification_model.clone(),
                    metadata: "fixture.json".into(), embedding_dimensions: 1280,
                    expected_classes: labels.len(), output_type: c.output_type,
                },
                labels, encoder_path: PathBuf::new(), head_path: PathBuf::new(),
                hashes: c.models_sha256.clone(), model_key: c.model_key.clone(),
            }
        }).collect()
    }

    fn history_fixture_db() -> PathBuf {
        std::env::temp_dir().join(format!(
            "essentia-analysis-history-{}-{}.db", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ))
    }

    fn fixture_run(conn: &Connection, profiles: &[Profile]) -> i64 {
        let keys: BTreeMap<_,_> = profiles.iter().map(|p|
            (p.descriptor.id.clone(),p.model_key.clone())).collect();
        conn.execute(
            "INSERT INTO analysis_runs(analyser_version,settings_json,model_keys_json)
             VALUES('fixture','{}',?1)",
            [serde_json::to_string(&keys).unwrap()],
        ).unwrap();
        conn.last_insert_rowid()
    }

    #[test]
    fn improved_preview_selects_only_unchanged_failed_sources_and_never_initializes_onnx(){
        let temp=tempfile::tempdir().unwrap();
        let music=temp.path().join("music");
        let models=temp.path().join("models");
        std::fs::create_dir(&music).unwrap();
        std::fs::create_dir(&models).unwrap();
        for key in ["long.flac","container.flac","changed.flac","unknown.flac","new.flac","active.flac","retried.flac"]{
            std::fs::write(music.join(key),b"fixture bytes").unwrap();
        }
        let registry=serde_json::json!({"schema_version":2,"models":[
            {"id":"genre","capability":"genre","embedding_model":"encoder.onnx","classification_model":"genre.onnx","metadata":"genre.json","embedding_dimensions":1280,"expected_classes":87,"output_type":"sigmoid"},
            {"id":"moodtheme","capability":"mood_theme","embedding_model":"encoder.onnx","classification_model":"mood.onnx","metadata":"mood.json","embedding_dimensions":1280,"expected_classes":56,"output_type":"sigmoid"}
        ]});
        let registry_path=temp.path().join("registry.json");
        std::fs::write(&registry_path,registry.to_string()).unwrap();
        for (file,dims) in [("genre",87),("mood",56)]{
            std::fs::write(models.join(format!("{file}.onnx")),b"not an ONNX model").unwrap();
            let labels=(0..dims).map(|i|format!("label{i:03}")).collect::<Vec<_>>();
            std::fs::write(models.join(format!("{file}.json")),serde_json::json!({"classes":labels}).to_string()).unwrap();
        }
        std::fs::write(models.join("encoder.onnx"),b"not an ONNX model").unwrap();
        let db=temp.path().join("features.db");
        let mut conn=storage::open_scan_db(&db).unwrap();
        let report=fake_report();let profiles=test_profiles(&report);
        let run=fixture_run(&conn,&profiles);
        let buffered=BackendChoice::Essentia{executable:PathBuf::from("not-a-worker"),
            worker_sha256:"a".repeat(64),deployment_sha256:None,timeout_seconds:900,
            decoder_policy:Some(crate::essentia_worker::DecoderPolicy::Accept),
            container_recovery:false,patch_streaming:false,pcm_streaming:false};
        conn.execute("UPDATE analysis_runs SET settings_json=?1 WHERE run_id=?2",params![
            serde_json::json!({"source_root":music,"preprocessing_version":buffered.preprocessing(),"decoder_warning_policy":"accept"}).to_string(),run]).unwrap();
        let cap="Native response failed: Essentia C++ frontend error: song exceeds native IPC patch cap; specify a smaller explicit max-patches";
        let open="Native response failed: Essentia C++ frontend error: AudioLoader: Could not open file fixture";
        for (key,error,changed) in [("long.flac",cap,false),("container.flac",open,false),
            ("changed.flac",cap,true),("unknown.flac","Native response failed",false),
            ("active.flac",cap,false),("retried.flac",cap,false)]{
            let mut state=crate::batch::file_stat(&music.join(key)).unwrap();
            if changed {state.0+=1;}
            crate::scan_history::record(&conn,run,key,Some(state),"analysis_failed",None,Some(&anyhow::anyhow!("{}",error))).unwrap();
        }
        persist_into(&mut conn,"active.flac",&report,Some(crate::batch::file_stat(&music.join("active.flac")).unwrap())).unwrap();
        let previous=fixture_run(&conn,&profiles);
        conn.execute("UPDATE analysis_runs SET settings_json=?1 WHERE run_id=?2",params![
            serde_json::json!({"source_root":music,"analysis_recipe":{"enabled_improvements":["native-patch-streaming-v1"]}}).to_string(),previous]).unwrap();
        crate::scan_history::record(&conn,previous,"retried.flac",Some(crate::batch::file_stat(&music.join("retried.flac")).unwrap()),"analysis_failed",None,Some(&anyhow::anyhow!("{}",cap))).unwrap();
        drop(conn);
        let before=std::fs::read(&db).unwrap();
        let options=|backend:BackendChoice|ScanOptions{
            bliss_db:None,tracks_file:None,excludes:&[],remove_missing:false,reconcile_moved:false,
            admission_policy:None,admission_policy_sha256:None,embedding_dir:None,db:&db,models_dir:&models,
            registry:Some(&registry_path),models:"genre,moodtheme",source_root:Some(&music),library_root:None,
            only_track:None,reanalyse:Some("improved"),allow_profile_migration:false,requested_priority:None,
            max_new:None,max_errors:5,threads:1,workers:2,dry_run:true,backend,
        };
        let mut p=ScanProgress::new(crate::scan_progress::ProgressMode::Quiet,false);
        assert!(scan(options(buffered.clone()),&mut p).is_err());
        let streaming=buffered.clone().with_pcm_streaming(true).unwrap();
        let v=serde_json::to_value(scan(options(streaming),&mut p).unwrap()).unwrap();
        assert_eq!(v["pending"],1);
        assert_eq!(v["improvement_reanalysis"]["improvement_id"],"native-streaming-v1");
        assert_eq!(v["improvement_reanalysis"]["history_candidates"],2);
        assert_eq!(v["improvement_reanalysis"]["changed_source_skipped"],1);
        assert_eq!(v["improvement_reanalysis"]["unchanged_stat_selected"],1);
        assert_eq!(v["selection_skipped"],6);
        assert_eq!(v["analyzed"],0);assert_eq!(v["model_sessions_initialized"],false);
        let v=serde_json::to_value(scan(options(buffered.clone().with_container_recovery(true).unwrap()),&mut p).unwrap()).unwrap();
        assert_eq!(v["pending"],1);assert_eq!(v["improvement_reanalysis"]["improvement_id"],"container-recovery-v1");
        assert_eq!(v["improvement_reanalysis"]["history_candidates"],1);
        assert_eq!(v["model_sessions_initialized"],false);
        assert_eq!(before,std::fs::read(&db).unwrap());
        // Explicit mixed-profile write consent remains a separate requirement.
        let mut writable=options(buffered.clone().with_patch_streaming(true).unwrap());
        writable.dry_run=false;
        assert!(scan(writable,&mut p).is_err());
        assert_eq!(before,std::fs::read(&db).unwrap());
        // Simulate a completed streaming retry of the sole eligible source.
        let conn=storage::open_scan_db(&db).unwrap();
        crate::scan_history::record(&conn,previous,"long.flac",
            Some(crate::batch::file_stat(&music.join("long.flac")).unwrap()),"analysis_failed",None,
            Some(&anyhow::anyhow!("{}",cap))).unwrap();
        let attempts:i64=conn.query_row("SELECT COUNT(*) FROM analysis_attempts",[],|r|r.get(0)).unwrap();
        drop(conn);
        // Actual writable serial/parallel selection, no eligible attempts and
        // deliberately invalid model/worker files: must not initialize ONNX.
        let mut workers=vec![1];
        if crate::parallel::available_worker_capacity()>=2{workers.push(2)}
        for count in workers{
            let mut opts=options(buffered.clone().with_pcm_streaming(true).unwrap());
            opts.dry_run=false;opts.workers=count;opts.allow_profile_migration=true;
            let v=serde_json::to_value(scan(opts,&mut p).unwrap()).unwrap();
            assert_eq!(v["pending"],0);
            assert_eq!(v["model_sessions_initialized"],false);
            assert_eq!(v["improvement_reanalysis"]["changed_source_skipped"],1);
            let conn=storage::open_scan_db(&db).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts",[],|r|r.get::<_,i64>(0)).unwrap(),attempts);
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        }
    }

    #[test]
    fn exact_move_preview_and_repeat_preserve_vectors_and_original_attempt() {
        let temp=tempfile::tempdir().unwrap();
        let music=temp.path().join("music");
        std::fs::create_dir(&music).unwrap();
        let old=music.join("old.flac");
        std::fs::write(&old,b"original bytes").unwrap();
        let state=crate::batch::file_stat(&old).unwrap();
        let mut report=fake_report();
        use crate::essentia_worker::{DecoderDiagnostics,DecoderPolicy};
        let backend=BackendChoice::Essentia {
            executable: PathBuf::from("fixture"), worker_sha256: "a".repeat(64),
            deployment_sha256: None, timeout_seconds:900, decoder_policy:Some(DecoderPolicy::Accept),
            container_recovery:false,patch_streaming:false,pcm_streaming:false,
        };
        report.preprocessing_version=backend.preprocessing();
        for c in report.classifications.values_mut() {
            let labels:Vec<_>=c.scores.keys().cloned().collect();
            c.model_key=storage::model_key_for(&c.embedding_model,&c.classification_model,
                &c.models_sha256,report.preprocessing_version,c.aggregation,&labels,false).unwrap();
        }
        report.decoder_diagnostics=Some(DecoderDiagnostics{
            warning_count:1,stderr_lines:1,warning_messages:vec!["original warning".into()],
            ..DecoderDiagnostics::new(DecoderPolicy::Accept)
        });
        report.audio_sha256=sha256_file(&old).unwrap();
        let profiles=test_profiles(&report);
        let db=temp.path().join("features.db");
        let mut conn=storage::open_scan_db(&db).unwrap();
        let run=fixture_run(&conn,&profiles);
        conn.execute("UPDATE analysis_runs SET settings_json=?1 WHERE run_id=?2",
            params![serde_json::json!({"source_root":music}).to_string(),run]).unwrap();
        persist_with_history(&mut conn,"old.flac",&report,Some(state),Some(run)).unwrap();
        let original:(i64,String,Vec<u8>)=conn.query_row("SELECT l.attempt_id,t.analyzed_at,t.scores_f32_le
            FROM feature_tracks t JOIN feature_attempt_links l USING(track_file,model_id)
            WHERE t.model_id='genre'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        std::fs::rename(&old,music.join("new.flac")).unwrap();
        std::fs::write(music.join("different.flac"),b"changed! bytes").unwrap();
        let requested=profiles.iter().map(|p|(p.descriptor.id.clone(),p.model_key.clone())).collect();
        let mut progress=ScanProgress::new(crate::scan_progress::ProgressMode::Quiet,false);
        let keys=vec!["new.flac".to_owned(),"different.flac".to_owned()];
        drop(conn);
        let before=std::fs::read(&db).unwrap();
        let mut ro=storage::open_readonly_scan_db(&db).unwrap().unwrap();
        let current=|c:&Connection,k:&str,st|is_scan_complete(c,k,&profiles,st,None,report.preprocessing_version);
        let preview=crate::track_reconciliation::reconcile(&mut ro,&music,&keys,&requested,None,&mut progress,None,current).unwrap();
        assert_eq!((preview.matched_tracks,preview.matched_feature_rows,preview.moved_tracks),(1,2,0));
        assert!(preview.protected.contains("old.flac"));
        assert_eq!(preview.hashed_candidates,2);
        let cleanup=crate::missing_cleanup::reconcile_protected(&mut ro,&music,&keys,true,
            &preview.protected,Some("new.flac"),&mut progress).unwrap();
        assert_eq!(cleanup.missing_tracks,0);
        drop(ro);
        assert_eq!(before,std::fs::read(&db).unwrap());
        conn=storage::open_scan_db(&db).unwrap();
        let applied=crate::track_reconciliation::reconcile(&mut conn,&music,&keys,&requested,Some(run),&mut progress,None,current).unwrap();
        assert_eq!(applied.moved_tracks,1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file='old.flac'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        let new:(i64,String,Vec<u8>)=conn.query_row("SELECT l.attempt_id,t.analyzed_at,t.scores_f32_le
            FROM feature_tracks t JOIN feature_attempt_links l USING(track_file,model_id)
            WHERE t.model_id='genre'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(original,new);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_decode_diagnostics WHERE track_file='new.flac' AND status='accepted' AND warning_count=1",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_decode_messages WHERE track_file='new.flac' AND warning_messages_json='[\"original warning\"]'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(incremental_decision(&conn,"new.flac",&profiles,
            crate::batch::file_stat(&music.join("new.flac")).unwrap(),None,report.preprocessing_version).unwrap(),IncrementalDecision::Current);
        std::fs::rename(music.join("new.flac"),music.join("again.flac")).unwrap();
        let keys=vec!["again.flac".to_owned(),"different.flac".to_owned()];
        assert_eq!(crate::track_reconciliation::reconcile(&mut conn,&music,&keys,&requested,Some(run),&mut progress,None,current).unwrap().moved_tracks,1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts WHERE track_file='old.flac'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_identity_reconciliations WHERE previous_id IS NOT NULL",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        // Reopening with the v4 writer retains the reconciliation table.
        drop(conn);
        drop(storage::open_scan_db(&db).unwrap());
    }

    #[test]
    fn exact_move_duplicate_destinations_are_protected_from_cleanup() {
        let temp=tempfile::tempdir().unwrap();
        let music=temp.path().join("music");
        std::fs::create_dir(&music).unwrap();
        let old=music.join("old.flac");
        std::fs::write(&old,b"same bytes").unwrap();
        let state=crate::batch::file_stat(&old).unwrap();
        let mut report=fake_report();
        report.audio_sha256=sha256_file(&old).unwrap();
        let profiles=test_profiles(&report);
        let mut conn=storage::open_scan_db(&temp.path().join("features.db")).unwrap();
        let run=fixture_run(&conn,&profiles);
        conn.execute("UPDATE analysis_runs SET settings_json=?1 WHERE run_id=?2",
            params![serde_json::json!({"source_root":music}).to_string(),run]).unwrap();
        persist_with_history(&mut conn,"old.flac",&report,Some(state),Some(run)).unwrap();
        std::fs::rename(&old,music.join("one.flac")).unwrap();
        std::fs::copy(music.join("one.flac"),music.join("two.flac")).unwrap();
        let keys=vec!["one.flac".to_owned(),"two.flac".to_owned()];
        let requested=profiles.iter().map(|p|(p.descriptor.id.clone(),p.model_key.clone())).collect();
        let mut p=ScanProgress::new(crate::scan_progress::ProgressMode::Quiet,false);
        let result=crate::track_reconciliation::reconcile(&mut conn,&music,&keys,&requested,Some(run),&mut p,None,
            |c,k,st|is_scan_complete(c,k,&profiles,st,None,report.preprocessing_version)).unwrap();
        assert_eq!((result.ambiguous_hash_groups,result.moved_tracks),(1,0));
        assert_eq!(crate::missing_cleanup::reconcile_protected(&mut conn,&music,&keys,false,&result.protected,None,&mut p).unwrap().missing_tracks,0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file='old.flac'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
    }

    #[test]
    fn cancellation_drains_already_admitted_results_through_sqlite_writer() {
        let db=history_fixture_db();
        let marker=db.with_extension("stop");
        let source=db.with_extension("flac");
        std::fs::write(&source,b"synthetic immutable audio").unwrap();
        let state=crate::batch::file_stat(&source).unwrap();
        let mut report=fake_report();
        report.audio_sha256=sha256_file(&source).unwrap();
        let profiles=test_profiles(&report);
        let mut conn=storage::open_scan_db(&db).unwrap();
        let run_id=fixture_run(&conn,&profiles);
        let mut progress=ScanProgress::new(crate::scan_progress::ProgressMode::Quiet,false);
        progress.set_cancel(crate::scan_cancel::Control::new(&marker).unwrap());
        let mut summary=ScanSummary{
            model_ids:vec!["genre".into(),"moodtheme".into()],
            workers:2,bliss_tracks:3,checked:2,up_to_date:0,retained_failed:0,
            retained_unverified:0,selection_skipped:0,pending:2,analyzed:0,
            missing_files:0,failures:0,decoder_rejected:0,decoder_warned_accepted:0,
            limit_reached:false,cancelled:false,elapsed_seconds:0.0,
            model_sessions_initialized:true,experimental_results:true,
            priority:None,diagnostics:None,missing_cleanup:None,track_reconciliation:None,semantic_admission:None,improvement_reanalysis:None,
        };
        let (tx,rx)=std::sync::mpsc::channel::<FeatureCompletion>();
        for track in ["one.flac","two.flac"]{
            let mut r=fake_report();
            r.audio_sha256=report.audio_sha256.clone();
            let proof=crate::source_guard::SourceEvidence::begin(&source,Some(state)).unwrap();
            proof.finish(&r.audio_sha256).unwrap();
            tx.send((FeatureJob{track:track.into(),path:source.clone(),state},Ok((r,None,proof)))).unwrap();
        }
        drop(tx);
        std::fs::write(&marker,b"").unwrap();
        let mut diagnostics=ScanDiagnostics::default();
        let mut monitor=crate::resources::ResourceMonitor::new();
        let started=Instant::now();
        for _ in 0..2 {
            save_completion(&rx,&mut conn,&mut summary,&mut diagnostics,&mut monitor,
                CompletionPolicy{expected:None,embedding_dir:None,profiles:&profiles,run_id},
                &mut progress,started).unwrap();
        }
        assert!(summary.cancelled);
        assert!(progress.poll_cancel());
        assert_eq!(summary.analyzed,2);
        assert_eq!(summary.pending,2);
        assert_eq!(summary.failures,0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks",[],|r|r.get::<_,i64>(0)).unwrap(),4);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts WHERE outcome='success'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links",[],|r|r.get::<_,i64>(0)).unwrap(),4);
        assert!(marker.exists());
        drop(conn);
        for path in [db,marker,source]{std::fs::remove_file(path).unwrap();}
    }

    #[test]
    fn history_migration_does_not_invent_provenance_or_require_reanalysis() {
        let db = history_fixture_db();
        let report = fake_report();
        let profiles = test_profiles(&report);
        let state = (1000, 7);
        let mut conn = storage::open_scan_db(&db).unwrap();
        persist_into(&mut conn,"song.mp3",&report,Some(state)).unwrap();
        persist_into(&mut conn,"unknown.mp3",&report,None).unwrap();
        // Simulate the existing v3 database before history was introduced.
        conn.execute_batch("PRAGMA user_version=3; DROP TABLE feature_identity_reconciliations; DROP TABLE feature_retired_tracks; DROP TABLE feature_attempt_links;
            DROP TABLE analysis_attempts; DROP TABLE analysis_runs;").unwrap();
        drop(conn);
        let ro = storage::open_readonly_scan_db(&db).unwrap().unwrap();
        assert!(!crate::scan_history::has_history(&ro).unwrap());
        assert_eq!(incremental_decision(&ro,"song.mp3",&profiles,state,None,PREPROCESSING).unwrap(),
            IncrementalDecision::Current);
        assert_eq!(incremental_decision(&ro,"unknown.mp3",&profiles,state,None,PREPROCESSING).unwrap(),
            IncrementalDecision::RetainUnverified);
        assert_eq!(incremental_decision(&ro,"song.mp3",&profiles,(1001,7),None,PREPROCESSING).unwrap(),
            IncrementalDecision::Analyze);
        assert!(!select_reanalysis(Some(&ro),"song.mp3",&profiles,Some("failed")).unwrap());
        assert!(!select_reanalysis(Some(&ro),"song.mp3",&profiles,Some("warned")).unwrap());
        assert!(select_reanalysis(Some(&ro),"song.mp3",&profiles,Some("all")).unwrap());
        let mut changed = test_profiles(&report);
        changed[0].model_key = "new-fingerprint".into();
        assert_eq!(profile_conflicts(&ro,&changed).unwrap(),2);
        assert!(check_profile_gate(&ro,&changed,None,false,false).is_err());
        assert!(check_profile_gate(&ro,&changed,Some("incompatible"),false,true).is_ok());
        assert!(check_profile_gate(&ro,&changed,Some("warned"),false,false).is_err());
        assert!(check_profile_gate(&ro,&changed,Some("incompatible"),true,false).is_ok());
        assert!(select_reanalysis(Some(&ro),"song.mp3",&changed,Some("incompatible")).unwrap());
        assert!(!select_reanalysis(Some(&ro),"song.mp3",&profiles,Some("incompatible")).unwrap());
        assert!(!crate::scan_history::has_history(&ro).unwrap());
        drop(ro);
        assert!(storage::open_scan_db(&db).is_err());
        storage::migrate_db(&db,false).unwrap();
        let conn = storage::open_scan_db(&db).unwrap();
        assert!(crate::scan_history::has_history(&conn).unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks",[],|r|r.get::<_,i64>(0)).unwrap(),4);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn successful_warned_attempt_survives_failed_retry_and_history_is_atomic() {
        use crate::essentia_worker::{DecoderDiagnostics, DecoderPolicy, DecoderRejected};
        let db = history_fixture_db();
        let mut conn = storage::open_scan_db(&db).unwrap();
        let state = (1234, 42);
        let mut report = fake_report();
        report.preprocessing_version = BackendChoice::Essentia {
            executable: PathBuf::from("fixture"), worker_sha256: "a".repeat(64),
            deployment_sha256: None, timeout_seconds: 900, decoder_policy: Some(DecoderPolicy::Accept), container_recovery: false, patch_streaming: false, pcm_streaming: false,
        }.preprocessing();
        for c in report.classifications.values_mut() {
            let labels: Vec<_> = c.scores.keys().cloned().collect();
            c.model_key = storage::model_key_for(&c.embedding_model,&c.classification_model,
                &c.models_sha256,report.preprocessing_version,c.aggregation,&labels,false).unwrap();
        }
        report.decoder_diagnostics = Some(DecoderDiagnostics {
            warning_count: 1, stderr_lines: 1,
            warning_messages: vec!["original warning".into()],
            ..DecoderDiagnostics::new(DecoderPolicy::Accept)
        });
        let profiles = test_profiles(&report);
        let run = fixture_run(&conn,&profiles);
        persist_with_history(&mut conn,"song.mp3",&report,Some(state),Some(run)).unwrap();
        let attempt: i64 = conn.query_row("SELECT attempt_id FROM feature_attempt_links WHERE model_id='genre'",[],|r|r.get(0)).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links WHERE attempt_id=?1",[attempt],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert!(select_reanalysis(Some(&conn),"song.mp3",&profiles,Some("warned")).unwrap());
        assert_eq!(incremental_decision(&conn,"song.mp3",&profiles,state,None,report.preprocessing_version).unwrap(),IncrementalDecision::Current);
        let failed = anyhow::Error::new(DecoderRejected(DecoderDiagnostics {
            warning_count: 1, stderr_lines: 1, warning_messages: vec!["retry warning".into()],
            ..DecoderDiagnostics::new(DecoderPolicy::Reject)
        }));
        assert!(record_scan_failure(&mut conn,run,"song.mp3",state,&profiles,&failed).unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links WHERE attempt_id=?1",[attempt],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert!(select_reanalysis(Some(&conn),"song.mp3",&profiles,Some("failed")).unwrap());
        assert!(select_reanalysis(Some(&conn),"song.mp3",&profiles,Some("warned")).unwrap());
        assert_eq!(incremental_decision(&conn,"song.mp3",&profiles,state,None,report.preprocessing_version).unwrap(),IncrementalDecision::Current);
        let error = anyhow::anyhow!("fixture decode failure");
        record_scan_failure(&mut conn,run,"failed.mp3",state,&profiles,&error).unwrap();
        assert_eq!(incremental_decision(&conn,"failed.mp3",&profiles,state,None,report.preprocessing_version).unwrap(),IncrementalDecision::RetainFailed);
        assert_eq!(incremental_decision(&conn,"failed.mp3",&profiles,(1235,42),None,report.preprocessing_version).unwrap(),IncrementalDecision::Analyze);
        assert!(select_reanalysis(Some(&conn),"failed.mp3",&profiles,Some("failed")).unwrap());
        let mut invalid = fake_report();
        invalid.classifications.get_mut("genre").unwrap().model_key = "wrong".into();
        assert!(persist_with_history(&mut conn,"invalid.mp3",&invalid,Some(state),Some(run)).is_err());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts WHERE track_file='invalid.mp3'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links WHERE track_file='invalid.mp3'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        report.decoder_diagnostics = Some(DecoderDiagnostics::new(DecoderPolicy::Accept));
        persist_with_history(&mut conn,"song.mp3",&report,Some(state),Some(run)).unwrap();
        assert!(!select_reanalysis(Some(&conn),"song.mp3",&profiles,Some("warned")).unwrap());
        assert!(!select_reanalysis(Some(&conn),"song.mp3",&profiles,Some("failed")).unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts WHERE track_file='song.mp3'",[],|r|r.get::<_,i64>(0)).unwrap(),3);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links WHERE attempt_id=?1",[attempt],|r|r.get::<_,i64>(0)).unwrap(),0);
        persist_into(&mut conn,"song.mp3",&report,Some(state)).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links WHERE track_file='song.mp3'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn pcm_streaming_persists_exact_recipe_and_requires_producing_attempt() {
        use crate::essentia_worker::{DecoderDiagnostics,DecoderPolicy};
        let db=history_fixture_db();
        let mut conn=storage::open_scan_db(&db).unwrap();
        let mut report=fake_report();
        let base=BackendChoice::Essentia { executable:PathBuf::new(),worker_sha256:"d".repeat(64),
            deployment_sha256:None,timeout_seconds:900,decoder_policy:None,
            container_recovery:false,patch_streaming:false,pcm_streaming:false }
            .with_decoder_policy(Some("accept")).unwrap();
        let backend=base.clone().with_pcm_streaming(true).unwrap();
        let mut profiles=test_profiles(&report);
        retarget_profiles(&mut profiles,&backend).unwrap();
        report.preprocessing_version=backend.preprocessing();
        report.patches_analyzed=2051;
        report.decoder_diagnostics=Some(DecoderDiagnostics::new(DecoderPolicy::Accept));
        for p in &profiles {
            let c=report.classifications.get_mut(&p.descriptor.id).unwrap();
            c.models_sha256=p.hashes.clone();
            c.model_key=p.model_key.clone();
        }
        let options=ScanOptions{
            bliss_db:None,tracks_file:None,excludes:&[],remove_missing:false,reconcile_moved:false,admission_policy:None,admission_policy_sha256:None,embedding_dir:None,db:&db,
            models_dir:Path::new("unused"),registry:None,models:"genre,moodtheme",
            source_root:None,library_root:None,only_track:None,reanalyse:None,
            allow_profile_migration:false,requested_priority:None,max_new:None,
            max_errors:1,threads:1,workers:1,dry_run:false,backend,
        };
        let progress=ScanProgress::new(crate::scan_progress::ProgressMode::Quiet,false);
        let run=start_history(&conn,&options,&profiles,&progress).unwrap();
        let state=(100,42);
        assert!(persist_into(&mut conn,"long.wav",&report,Some(state)).is_err());
        persist_with_history(&mut conn,"long.wav",&report,Some(state),Some(run)).unwrap();
        let (settings,keys):(String,String)=conn.query_row(
            "SELECT settings_json,model_keys_json FROM analysis_runs WHERE run_id=?1",
            [run],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        let settings:serde_json::Value=serde_json::from_str(&settings).unwrap();
        let keys:serde_json::Value=serde_json::from_str(&keys).unwrap();
        assert_eq!(settings["analysis_recipe"]["enabled_improvements"],serde_json::json!(["native-pcm-streaming-v1"]));
        assert_eq!(settings["analysis_recipe"]["exact_model_keys"],keys);
        assert_eq!(settings["decoder_warning_policy"],"accept");
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE patches_analyzed=2051",[],|r|r.get::<_,usize>(0)).unwrap(),2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links",[],|r|r.get::<_,usize>(0)).unwrap(),2);
        assert_eq!(incremental_decision(&conn,"long.wav",&profiles,state,None,report.preprocessing_version).unwrap(),IncrementalDecision::Current);
        let mut old=test_profiles(&fake_report());
        retarget_profiles(&mut old,&base.with_patch_streaming(true).unwrap()).unwrap();
        assert!(check_profile_gate(&conn,&old,None,false,false).is_err());
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn recovered_features_keep_original_identity_and_durable_attempt_evidence() {
        use crate::essentia_worker::{DecoderDiagnostics,DecoderPolicy,RECOVERY_PREPROCESSING};
        let db = history_fixture_db();
        let mut conn = storage::open_scan_db(&db).unwrap();
        let mut report = fake_report();
        report.preprocessing_version = RECOVERY_PREPROCESSING;
        for c in report.classifications.values_mut() {
            let labels:Vec<_> = c.scores.keys().cloned().collect();
            c.model_key = storage::model_key_for(&c.embedding_model,&c.classification_model,
                &c.models_sha256,report.preprocessing_version,c.aggregation,&labels,false).unwrap();
        }
        let mut diagnostic = DecoderDiagnostics::new(DecoderPolicy::Accept);
        diagnostic.recovery = Some(crate::container_recovery::Evidence {
            improvement_id:crate::container_recovery::ID,method:"id3_prefixed_riff_wave_mp3",
            source_offset:12,extracted_bytes:128,extracted_sha256:"b".repeat(64),
            original_decoder_error:"AudioLoader: Could not open file fixture".into(),
        });
        report.decoder_diagnostics = Some(diagnostic);
        let state = (140,42);
        assert!(persist_into(&mut conn,"source.mp3",&report,Some(state)).is_err());
        let profiles = test_profiles(&report);
        let run = fixture_run(&conn,&profiles);
        persist_with_history(&mut conn,"source.mp3",&report,Some(state),Some(run)).unwrap();
        let (hash,json):(String,String) = conn.query_row(
            "SELECT audio_sha256,diagnostics_json FROM analysis_attempts WHERE track_file='source.mp3'",
            [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(hash,report.audio_sha256);
        let stored:serde_json::Value=serde_json::from_str(&json).unwrap();
        assert_eq!(stored["recovery"]["extracted_sha256"],"b".repeat(64));
        assert_eq!(stored["recovery"]["improvement_id"],crate::container_recovery::ID);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE audio_sha256=?1",
            [&hash],|r|r.get::<_,usize>(0)).unwrap(),report.classifications.len());
        assert_eq!(incremental_decision(&conn,"source.mp3",&profiles,state,None,RECOVERY_PREPROCESSING).unwrap(),IncrementalDecision::Current);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn known_changed_source_retires_old_vectors_without_destroying_history() {
        let db = history_fixture_db();
        let mut conn = storage::open_scan_db(&db).unwrap();
        let state = (1234, 42);
        let mut report = fake_report();
        let profiles = test_profiles(&report);
        let run = fixture_run(&conn,&profiles);
        persist_with_history(&mut conn,"song.mp3",&report,Some(state),Some(run)).unwrap();
        let original: Vec<u8> = conn.query_row("SELECT scores_f32_le FROM feature_tracks WHERE model_id='genre'",[],|r|r.get(0)).unwrap();
        let error = anyhow::anyhow!("changed source could not be decoded");
        record_scan_failure(&mut conn,run,"song.mp3",(1235,42),&profiles,&error).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_track_state",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_attempt_links",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_retired_tracks WHERE reason='source_stat_changed' AND producing_attempt_id IS NOT NULL",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        let archived: Vec<u8> = conn.query_row("SELECT scores_f32_le FROM feature_retired_tracks WHERE model_id='genre'",[],|r|r.get(0)).unwrap();
        assert_eq!(archived,original);
        // A successful changed-source scan with only one requested head also
        // retires unrequested heads tied to the previous source hash.
        persist_with_history(&mut conn,"song2.mp3",&report,Some(state),Some(run)).unwrap();
        report.audio_sha256 = "d".repeat(64);
        report.classifications.remove("moodtheme");
        persist_with_history(&mut conn,"song2.mp3",&report,Some(state),Some(run)).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file='song2.mp3' AND model_id='genre'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file='song2.mp3' AND model_id='moodtheme'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_retired_tracks WHERE track_file='song2.mp3' AND reason='source_hash_changed'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn generic_storage_preserves_other_models() {
        let db = std::env::temp_dir().join(format!(
            "essentia-analyser-feature-test-{}-{}.db", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
        ));
        let key = "Artist/Album/song.flac";
        let report = fake_report();
        persist(&db, key, &report, Some((5000, 12345))).unwrap();
        let conn = Connection::open(&db).unwrap();
        let (feature_count, catalog_count, state_count): (i64, i64, i64) =
            (
                conn.query_row("SELECT count(*) FROM feature_tracks", [], |r| r.get(0)).unwrap(),
                conn.query_row("SELECT count(*) FROM feature_models", [], |r| r.get(0)).unwrap(),
                conn.query_row("SELECT count(*) FROM feature_track_state", [], |r| r.get(0)).unwrap(),
            );
        assert_eq!((feature_count, catalog_count, state_count), (2, 2, 2));
        let lengths = conn.prepare(
            "SELECT model_id, length(scores_f32_le) FROM feature_tracks ORDER BY model_id",
        ).unwrap().query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))
            .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(lengths, [("genre".to_owned(), 348), ("moodtheme".to_owned(), 224)]);
        drop(conn);
        let mut partial = fake_report();
        partial.classifications.remove("moodtheme");
        persist(&db, key, &partial, Some((5001, 12346))).unwrap();
        let conn = Connection::open(&db).unwrap();
        let n: i64 = conn.query_row("SELECT count(*) FROM feature_tracks", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        let old_mood_stat: i64 = conn.query_row(
            "SELECT file_size FROM feature_track_state WHERE model_id='moodtheme'",
            [], |r| r.get(0),
        ).unwrap();
        let new_genre_stat: i64 = conn.query_row(
            "SELECT file_size FROM feature_track_state WHERE model_id='genre'",
            [], |r| r.get(0),
        ).unwrap();
        assert_eq!((old_mood_stat, new_genre_stat), (5000, 5001));
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn voice_softmax_persists_without_changing_mood_or_genre() {
        let db = std::env::temp_dir().join(format!(
            "essentia-analyser-voice-{}-{}.db", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
        ));
        let track = "Artist/Album/voice.flac";
        let original = fake_report();
        persist(&db, track, &original, Some((1200, 44))).unwrap();
        let mut voice = fake_result("voice", "voice_presence", 2);
        voice.output_type = OutputType::Softmax;
        voice.aggregation = SOFTMAX_AGGREGATION;
        voice.scores = BTreeMap::from([
            ("instrumental".to_owned(), 0.25),
            ("voice".to_owned(), 0.75),
        ]);
        voice.model_key = storage::model_key_for(
            &voice.embedding_model, &voice.classification_model,
            &voice.models_sha256, PREPROCESSING, voice.aggregation,
            &voice.scores.keys().cloned().collect::<Vec<_>>(), false,
        ).unwrap();
        let report = FeatureReport { classifications: BTreeMap::from([
            ("voice".to_owned(), voice)
        ]), ..fake_report() };
        persist(&db, track, &report, Some((1200, 44))).unwrap();
        let conn = Connection::open(&db).unwrap();
        let rows = conn.prepare(
            "SELECT t.model_id, length(t.scores_f32_le), m.aggregation
             FROM feature_tracks t JOIN feature_models m ON m.model_key=t.model_key
             ORDER BY t.model_id"
        ).unwrap().query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?))
        }).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(rows, [
            ("genre".to_owned(), 348, AGGREGATION.to_owned()),
            ("moodtheme".to_owned(), 224, AGGREGATION.to_owned()),
            ("voice".to_owned(), 8, SOFTMAX_AGGREGATION.to_owned())
        ]);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn invalid_second_head_rolls_back_entire_feature_transaction() {
        let db = std::env::temp_dir().join(format!(
            "essentia-analyser-feature-rollback-{}-{}.db", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
        ));
        let mut report = fake_report();
        report.classifications.get_mut("moodtheme").unwrap().scores
            .insert("label000".to_owned(), f32::NAN);
        assert!(persist(&db, "song.flac", &report, Some((5000, 12345))).is_err());
        let conn = Connection::open(&db).unwrap();
        let count: i64 =
            conn.query_row("SELECT count(*) FROM feature_tracks", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn output_type_controls_probability_checks_and_model_fingerprint() {
        assert!(valid_head_scores(&[0.6, 0.4], 2, OutputType::Softmax));
        assert!(!valid_head_scores(&[0.6, 0.6], 2, OutputType::Softmax));
        assert!(valid_head_scores(&[0.6, 0.6], 2, OutputType::Sigmoid));
        assert!(!valid_head_scores(&[f32::NAN, 1.0], 2, OutputType::Softmax));
        let classes = vec!["instrumental".to_owned(), "voice".to_owned()];
        let hashes = BTreeMap::from([("head.onnx".to_owned(), "f".repeat(64))]);
        let sigmoid = storage::model_key_for("effnet", "head.onnx", &hashes,
            PREPROCESSING, AGGREGATION, &classes, false).unwrap();
        let softmax = storage::model_key_for("effnet", "head.onnx", &hashes,
            PREPROCESSING, SOFTMAX_AGGREGATION, &classes, false).unwrap();
        assert_ne!(sigmoid, softmax);
    }

    #[test]
    fn rejects_absolute_and_parent_model_paths() {
        for name in ["../head.onnx", "/tmp/head.onnx", r"C:\test.onnx", "foo/bar.onnx"] {
            assert!(!safe_model_name(name));
        }
        assert!(safe_model_name("head.onnx"));
    }

    #[test]
    fn native_frontend_has_distinct_cached_model_key_per_worker_binary() {
        let descriptor = Descriptor {
            id: "genre".to_owned(), capability: "genre".to_owned(),
            embedding_model: "encoder.onnx".to_owned(),
            classification_model: "genre.onnx".to_owned(),
            metadata: "genre.json".to_owned(), embedding_dimensions: 1280,
            expected_classes: 2, output_type: OutputType::Sigmoid,
        };
        let hashes = BTreeMap::from([
            ("encoder.onnx".to_owned(), "a".repeat(64)),
            ("genre.onnx".to_owned(), "b".repeat(64)),
        ]);
        let labels = vec!["a".to_owned(), "b".to_owned()];
        let original_key = storage::model_key_for(
            "encoder.onnx", "genre.onnx", &hashes, PREPROCESSING,
            AGGREGATION, &labels, false,
        ).unwrap();
        let original = Profile {
            descriptor, labels, encoder_path: PathBuf::from("encoder.onnx"),
            head_path: PathBuf::from("genre.onnx"), hashes,
            model_key: original_key.clone(),
        };
        let mut untouched = vec![original.clone()];
        retarget_profiles(&mut untouched, &BackendChoice::Rust).unwrap();
        assert_eq!(untouched[0].model_key, original_key);
        let mk_backend = |fingerprint: &str| BackendChoice::Essentia {
            executable: PathBuf::from("test-only-worker"),
            worker_sha256: fingerprint.repeat(64),
            deployment_sha256: None, timeout_seconds: 900, decoder_policy: None, container_recovery: false, patch_streaming: false, pcm_streaming: false,
        };
        let mut first = vec![original.clone()];
        let mut second = vec![original];
        retarget_profiles(&mut first, &mk_backend("c")).unwrap();
        retarget_profiles(&mut second, &mk_backend("d")).unwrap();
        assert_ne!(first[0].model_key, original_key);
        assert_ne!(second[0].model_key, first[0].model_key);
        assert_eq!(first[0].hashes["essentia_cpp_worker_binary_sha256"], "c".repeat(64));
        let mut with_dependencies = vec![first[0].clone()];
        let installed = BackendChoice::Essentia {
            executable: PathBuf::from("test-only-worker"),
            worker_sha256: "c".repeat(64),
            deployment_sha256: Some("d".repeat(64)),
            timeout_seconds: 900, decoder_policy: None, container_recovery: false, patch_streaming: false, pcm_streaming: false,
        };
        retarget_profiles(&mut with_dependencies, &installed).unwrap();
        assert_eq!(
            with_dependencies[0].hashes["essentia_cpp_native_deployment_manifest_sha256"],
            "d".repeat(64)
        );
        assert_ne!(with_dependencies[0].model_key, first[0].model_key);
    }

    #[test]
    fn guarded_feature_rows_require_matching_observation_and_rejected_attempt_is_retryable() {
        use crate::essentia_worker::{DecoderDiagnostics, DecoderPolicy, DecoderRejected};
        let db = std::env::temp_dir().join(format!(
            "decoder-guard-test-{}-{}.db", std::process::id(),
            std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos(),
        ));
        let mut conn = storage::open_scan_db(&db).unwrap();
        let state = (1234, 42);
        let mut report = fake_report();
        persist_into(&mut conn, "song.mp3", &report, Some(state)).unwrap();
        let old_keys: Vec<_> = report.classifications.values().map(|r| r.model_key.clone()).collect();
        let backend = BackendChoice::Essentia {
            executable: PathBuf::from("fixture"), worker_sha256: "a".repeat(64),
            deployment_sha256: None, timeout_seconds: 900, decoder_policy: Some(DecoderPolicy::Reject), container_recovery: false, patch_streaming: false, pcm_streaming: false,
        };
        report.preprocessing_version = backend.preprocessing();
        let profiles: Vec<_> = report.classifications.iter_mut().map(|(id, classifier)| {
            let labels: Vec<_> = classifier.scores.keys().cloned().collect();
            classifier.model_key = storage::model_key_for(&classifier.embedding_model,
                &classifier.classification_model, &classifier.models_sha256,
                report.preprocessing_version, classifier.aggregation, &labels, false).unwrap();
            let descriptor = Descriptor {
                id: id.clone(), capability: classifier.capability.clone(),
                embedding_model: classifier.embedding_model.clone(),
                classification_model: classifier.classification_model.clone(),
                metadata: "fixture.json".into(), embedding_dimensions: 1280,
                expected_classes: labels.len(), output_type: classifier.output_type,
            };
            Profile { descriptor, labels, encoder_path: PathBuf::new(), head_path: PathBuf::new(),
                hashes: classifier.models_sha256.clone(), model_key: classifier.model_key.clone() }
        }).collect();
        assert!(profiles.iter().all(|p| !old_keys.contains(&p.model_key)));
        assert!(!is_scan_complete(&conn, "song.mp3", &profiles, state, None, report.preprocessing_version).unwrap());
        assert!(persist_into(&mut conn, "song.mp3", &report, Some(state)).is_err());
        report.decoder_diagnostics = Some(DecoderDiagnostics {
            warning_count: 1, stderr_lines: 1, warning_messages: vec!["original warning".into()],
            ..DecoderDiagnostics::new(DecoderPolicy::Reject)
        });
        assert!(persist_into(&mut conn, "song.mp3", &report, Some(state)).is_err());
        report.decoder_diagnostics = Some(DecoderDiagnostics::new(DecoderPolicy::Reject));
        persist_into(&mut conn, "song.mp3", &report, Some(state)).unwrap();
        assert!(is_scan_complete(&conn, "song.mp3", &profiles, state, None, report.preprocessing_version).unwrap());
        // A pre-message-capture guarded row is not silently treated as captured.
        conn.execute("DELETE FROM feature_decode_messages", []).unwrap();
        assert!(!is_scan_complete(&conn, "song.mp3", &profiles, state, None, report.preprocessing_version).unwrap());
        persist_into(&mut conn, "song.mp3", &report, Some(state)).unwrap();
        let err = anyhow::Error::new(DecoderRejected(DecoderDiagnostics {
            warning_count: 2, stderr_lines: 3,
            warning_messages: vec!["original warning".into(), "original warning".into()],
            other_stderr_messages: vec!["[mp3 @ fixture] detail".into()],
            ..DecoderDiagnostics::new(DecoderPolicy::Reject)
        }));
        assert!(record_decoder_rejection(&mut conn, "song.mp3", state, &profiles, &err).unwrap());
        assert!(!is_scan_complete(&conn, "song.mp3", &profiles, state, None, report.preprocessing_version).unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks", [], |r| r.get::<_,i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_decode_diagnostics WHERE status='rejected' AND warning_count=2", [], |r| r.get::<_,i64>(0)).unwrap(), 2);
        let (warnings, other, omitted): (String, String, i64) = conn.query_row(
            "SELECT warning_messages_json,other_stderr_messages_json,warning_messages_omitted
             FROM feature_decode_messages WHERE model_id='genre'", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        ).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&warnings).unwrap(), ["original warning", "original warning"]);
        assert_eq!(serde_json::from_str::<Vec<String>>(&other).unwrap(), ["[mp3 @ fixture] detail"]);
        assert_eq!(omitted, 0);
        persist_into(&mut conn, "song.mp3", &report, Some(state)).unwrap();
        assert!(is_scan_complete(&conn, "song.mp3", &profiles, state, None, report.preprocessing_version).unwrap());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_decode_messages WHERE warning_messages_json='[]' AND other_stderr_messages_json='[]'", [], |r| r.get::<_,i64>(0)).unwrap(), 2);
        drop(conn);
        std::fs::remove_file(db).unwrap();
    }

    #[test]
    fn registry_has_independent_capabilities() {
        let registry: Registry = serde_json::from_str(include_str!("../model-registry.json")).unwrap();
        assert_eq!(registry.schema_version, 2);
        assert_eq!(registry.models.len(), 3);
        assert_eq!(registry.models[0].capability, "mood_theme");
        assert_eq!(registry.models[1].capability, "genre");
        assert_eq!(registry.models[1].expected_classes, 87);
        assert_eq!(registry.models[0].embedding_model, registry.models[1].embedding_model);
        assert_eq!(registry.models[0].embedding_model, registry.models[2].embedding_model);
        assert_eq!(registry.models[2].capability, "voice_presence");
        assert_eq!(registry.models[2].expected_classes, 2);
        assert_eq!(registry.models[2].output_type, OutputType::Softmax);
    }

    #[test]
    fn rejects_unknown_registry_model_without_audio_or_db() {
        let missing = load_profiles(Path::new("models"), None, "unlisted");
        assert!(missing.is_err());
    }
}
