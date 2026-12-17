//! Private, bounded X1 research; deliberately no database or admission interface.
use anyhow::{bail, ensure, Context, Result};
use clap::{Args as ClapArgs, ValueEnum};
use ort::session::Session;
use serde::Serialize;
use std::{collections::{BTreeMap, HashSet}, fs, path::{Component, Path, PathBuf}, sync::atomic::{AtomicUsize, Ordering}, time::Instant};

#[derive(Clone, Copy, Debug, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Provider { Cpu, Xnnpack }

#[derive(ClapArgs)]
pub struct Args {
    #[arg(long)]
    source_root: PathBuf,
    #[arg(long)]
    tracks_file: PathBuf,
    #[arg(long)]
    models_dir: PathBuf,
    #[arg(long)]
    registry: PathBuf,
    #[arg(long)]
    essentia_worker: PathBuf,
    #[arg(long, value_enum)]
    provider: Provider,
    /// Number of independent analysis engines (research only).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=4))]
    workers: u32,
    /// ORT intra-op threads per model session. Keep at one for XNNPACK.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=4))]
    ort_threads: u32,
    /// XNNPACK intra-op threads per session; defaults to one for XNNPACK.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=4))]
    xnnpack_threads: Option<u32>,
    /// B1 research only: encoder batch 1, 4 or 8, heads stay at batch one.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=8))]
    encoder_batch: Option<u32>,
    /// Separate small operator traces; never used for timed full-track runs.
    #[arg(long, requires = "max_patches")]
    trace_dir: Option<PathBuf>,
    #[arg(long, requires = "trace_dir", value_parser = clap::value_parser!(u32).range(1..=16))]
    max_patches: Option<u32>,
    #[arg(long, value_parser = ["low","below-normal","normal","above-normal","high"])]
    priority: Option<String>,
}

fn validate_provider(provider: Provider) -> Result<()> {
    if provider == Provider::Xnnpack && !cfg!(feature = "research-x1-xnnpack") {
        bail!("XNNPACK requested but research-x1-xnnpack was not compiled");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Settings {
    workers: usize,
    ort_threads: usize,
    xnnpack_threads: Option<usize>,
}

fn settings(provider: Provider, workers: u32, ort_threads: u32,
            xnnpack_threads: Option<u32>, trace: bool,
            track_count: usize, available: usize) -> Result<Settings> {
    ensure!((1..=4).contains(&workers) && (1..=4).contains(&ort_threads),
        "Research workers and ORT threads must be between 1 and 4");
    let xnn = match provider {
        Provider::Cpu => {
            ensure!(xnnpack_threads.is_none(), "XNNPACK threads require --provider xnnpack");
            None
        }
        Provider::Xnnpack => {
            ensure!(ort_threads == 1, "XNNPACK research requires --ort-threads 1");
            let n = xnnpack_threads.unwrap_or(1);
            ensure!((1..=4).contains(&n), "XNNPACK threads must be between 1 and 4");
            Some(n as usize)
        }
    };
    let workers = workers as usize;
    let ort_threads = ort_threads as usize;
    ensure!(workers <= track_count, "Workers must not exceed the number of tracks");
    ensure!(workers * xnn.unwrap_or(ort_threads) <= available.min(4),
        "Research inference budget exceeds available logical CPUs (maximum four)");
    ensure!(!trace || workers == 1, "Operator traces require one worker");
    Ok(Settings { workers, ort_threads, xnnpack_threads: xnn })
}

fn validate_encoder_batch(size: Option<u32>, config: Settings, provider: Provider) -> Result<()> {
    if let Some(size) = size {
        ensure!(matches!(size, 1 | 4 | 8), "Encoder batch must be 1, 4 or 8");
        ensure!(provider == Provider::Xnnpack && config.ort_threads == 1 &&
            config.xnnpack_threads == Some(1) && config.workers <= 2,
            "B1 requires XNNPACK, one thread per session, one or two workers");
    }
    Ok(())
}

fn read_tracks(root: &Path, manifest: &Path) -> Result<Vec<(String, PathBuf)>> {
    ensure!(fs::metadata(manifest)?.len() <= 1024 * 1024, "Manifest exceeds 1 MiB");
    let data = fs::read_to_string(manifest)?;
    let mut tracks = Vec::new();
    let mut unique = HashSet::new();
    for line in data.lines() {
        let path = Path::new(line);
        ensure!(!line.is_empty() && !line.contains('\\') && !line.contains(':')
            && line.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
            && path.components().all(|c| matches!(c, Component::Normal(_))),
            "Invalid source-relative track key: {line:?}");
        let resolved = root.join(path).canonicalize()?;
        ensure!(resolved.starts_with(root) && resolved.is_file(), "Track escapes source root or is not a file");
        ensure!(unique.insert(resolved.clone()), "Duplicate track in manifest");
        tracks.push((line.to_owned(), resolved));
        ensure!(tracks.len() <= 64, "At most 64 research tracks");
    }
    ensure!(!tracks.is_empty(), "Empty research manifest");
    Ok(tracks)
}

fn session(env: &ort::environment::Environment, path: &Path, provider: Provider,
           settings: Settings, trace: Option<&Path>, index: usize) -> Result<Session> {
    let builder = Session::builder(env)?
        .with_intra_threads(settings.ort_threads).map_err(|e| anyhow::anyhow!("{e}"))?
        .with_intra_op_spinning(false).map_err(|e| anyhow::anyhow!("{e}"))?;
    let builder = match provider {
        Provider::Cpu => builder,
        Provider::Xnnpack => {
            #[cfg(feature = "research-x1-xnnpack")]
            {
                builder.with_execution_providers([ort::ep::XNNPACK::default()
                    .with_intra_op_num_threads(std::num::NonZeroUsize::new(
                        settings.xnnpack_threads.context("Missing XNNPACK thread setting")?
                    ).context("Zero XNNPACK thread setting")?)
                    .build().error_on_failure()]).map_err(|e| anyhow::anyhow!("{e}"))?
            }
            #[cfg(not(feature = "research-x1-xnnpack"))]
            { bail!("XNNPACK not compiled"); }
        }
    };
    let mut builder = if let Some(dir) = trace {
        builder.with_profiling(dir.join(format!("model-{index:02}")))
            .map_err(|e| anyhow::anyhow!("{e}"))?
    } else { builder };
    Ok(builder.commit_from_file(path)?)
}

fn summarize_trace(path: &Path, dir: &Path) -> Result<serde_json::Value> {
    let path = path.canonicalize()?;
    ensure!(path.starts_with(dir) && fs::metadata(&path)?.len() <= 128 * 1024 * 1024,
        "Unexpected or oversize ORT trace");
    let events: Vec<serde_json::Value> = serde_json::from_slice(&fs::read(&path)?)?;
    let mut counts = BTreeMap::<String, usize>::new();
    let mut micros = BTreeMap::<String, f64>::new();
    let mut operators = BTreeMap::<String, BTreeMap<String, usize>>::new();
    for e in events {
        if e["cat"] != "Node" || e["ph"] != "X" { continue; }
        let Some(ep) = e["args"]["provider"].as_str() else { continue; };
        let duration = e["dur"].as_f64().context("Missing node duration")?;
        ensure!(duration.is_finite() && duration >= 0.0, "Invalid node duration");
        let op = e["args"]["op_name"].as_str().unwrap_or("unknown");
        *counts.entry(ep.to_owned()).or_default() += 1;
        *micros.entry(ep.to_owned()).or_default() += duration;
        *operators.entry(ep.to_owned()).or_default().entry(op.to_owned()).or_default() += 1;
    }
    ensure!(!counts.is_empty(), "No execution-provider node evidence");
    Ok(serde_json::json!({"path":path,"node_events":counts,"kernel_microseconds":micros,"operators":operators}))
}

type WorkerResult = (Vec<(usize, serde_json::Value)>, BTreeMap<String, serde_json::Value>);

/// One engine per worker, created and used on that worker's thread. The first
/// task is reserved for each worker; later tasks are claimed once from the
/// shared counter. Results are restored to manifest order by the caller.
fn run_worker(args: &Args, config: Settings, tracks: &[(String, PathBuf)],
              first: usize, next: &AtomicUsize, trace: Option<&Path>) -> Result<WorkerResult> {
    let backend = crate::essentia_worker::BackendChoice::from_cli(
        "essentia", Some(&args.essentia_worker), 900)?
        .with_decoder_policy(Some("accept"))?.with_pcm_streaming(true)?;
    let mut profiles = crate::features::load_profiles(&args.models_dir, Some(&args.registry), "genre,moodtheme")?;
    crate::features::retarget_profiles(&mut profiles, &backend)?;
    let mut engine = crate::features::FeatureEngine::with_session_factory(profiles, config.ort_threads, &backend,
        |env, path, index| session(env, path, args.provider, config, trace, index))?;
    if let Some(size) = args.encoder_batch {
        engine.request_encoder_batch(size as usize)?;
    }
    let mut reports = Vec::new();
    let mut index = first;
    while let Some((key, path)) = tracks.get(index) {
        let (report, proof) = crate::source_guard::analyse_checked(path, None,
            || engine.analyze(path, args.max_patches.map(|n| n as usize)),
            |r| r.audio_sha256.clone())?;
        proof.verify_still_current(None)?;
        if let Some(size) = args.encoder_batch {
            let profile = report.inference_profile.as_ref().context("Missing B1 inference profile")?;
            ensure!(profile.encoder.calls == report.patches_analyzed.div_ceil(size as usize)
                && profile.heads.len() == 2 && profile.heads.values().all(|h| h.calls == report.patches_analyzed),
                "Encoder/head call count does not match real patch count");
        }
        reports.push((index, serde_json::json!({"track":key,"report":report})));
        index = next.fetch_add(1, Ordering::Relaxed);
    }
    let mut traces = BTreeMap::new();
    if let Some(dir) = trace {
        for (name, path) in engine.finish_operator_profiles()? {
            let evidence = summarize_trace(Path::new(&path), dir)?;
            if args.provider == Provider::Cpu {
                ensure!(evidence["node_events"].as_object().is_some_and(|o| o.keys().all(|k|k=="CPUExecutionProvider")),
                    "Unexpected execution provider in CPU control");
            }
            traces.insert(name, evidence);
        }
    }
    drop(engine);
    Ok((reports, traces))
}

pub fn run(args: Args) -> Result<()> {
    validate_provider(args.provider)?;
    let root = args.source_root.canonicalize()?;
    let tracks = read_tracks(&root, &args.tracks_file)?;
    let config = settings(args.provider, args.workers, args.ort_threads,
        args.xnnpack_threads, args.trace_dir.is_some(), tracks.len(),
        crate::parallel::available_worker_capacity())?;
    validate_encoder_batch(args.encoder_batch, config, args.provider)?;
    let trace = if let Some(dir) = &args.trace_dir {
        ensure!(tracks.len() == 1 && args.max_patches.is_some(), "Trace requires one track and a patch cap");
        let parent = dir.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
        ensure!(!parent.starts_with(&root), "Trace directory must be outside music root");
        let fresh = parent.join(dir.file_name().context("Invalid trace directory")?);
        fs::create_dir(&fresh)?;
        Some(fresh.canonicalize()?)
    } else { None };
    let mut priority = crate::parallel::configure_scan_priority(args.priority.as_deref(), false, false)?;
    let started = Instant::now();
    let next = AtomicUsize::new(config.workers);
    let groups = if config.workers == 1 {
        vec![run_worker(&args, config, &tracks, 0, &next, trace.as_deref())?]
    } else {
        std::thread::scope(|scope| -> Result<Vec<WorkerResult>> {
            let mut handles = Vec::with_capacity(config.workers);
            for first in 0..config.workers {
                let (args, tracks, next) = (&args, &tracks, &next);
                handles.push(scope.spawn(move || run_worker(args, config, tracks, first, next, None)));
            }
            // Join all workers before returning even on a failed analysis.
            let results: Vec<_> = handles.into_iter().map(|handle|
                handle.join().unwrap_or_else(|_| Err(anyhow::anyhow!("Research worker panicked")))
            ).collect();
            results.into_iter().collect()
        })?
    };
    let mut indexed = Vec::with_capacity(tracks.len());
    let mut traces = BTreeMap::new();
    let mut worker_tracks = Vec::with_capacity(config.workers);
    for (reports, worker_traces) in groups {
        worker_tracks.push(reports.iter().map(|(index, _)| *index).collect::<Vec<_>>());
        indexed.extend(reports);
        traces.extend(worker_traces);
    }
    indexed.sort_by_key(|(index, _)| *index);
    ensure!(indexed.len() == tracks.len() &&
        indexed.iter().enumerate().all(|(expected, (index, _))| expected == *index),
        "Research worker results lost or duplicated tracks");
    let reports: Vec<_> = indexed.into_iter().map(|(_, report)| report).collect();
    let legacy = config.workers == 1 && config.ort_threads == 1 &&
        config.xnnpack_threads.unwrap_or(1) == 1;
    priority.collect_native_workers();
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "schema":if args.encoder_batch.is_some() {"essentia-b1-research-v1"} else if legacy {"essentia-x1-research-v1"} else {"essentia-x2-x3-research-v2"},
        "encoder_batch":args.encoder_batch.unwrap_or(1),
        "provider":args.provider,"ort_build_info":ort::info(),
        "xnnpack_compiled":cfg!(feature="research-x1-xnnpack"),"workers":config.workers,
        "ort_threads":config.ort_threads,"xnnpack_threads":config.xnnpack_threads,
        "worker_track_indices":worker_tracks,
        "ort_intra_op_spinning":false,"priority":priority,"trace_enabled":trace.is_some(),
        "max_patches":args.max_patches,"reports":reports,"operator_traces":traces,
        "elapsed_seconds":started.elapsed().as_secs_f64(),"database_accessed":false,"admission_performed":false
    }))?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manifest_rejects_escape_duplicate_and_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("music");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.mp3"), b"fixture").unwrap();
        let manifest = tmp.path().join("tracks.txt");
        let root = root.canonicalize().unwrap();
        for bad in ["../a.mp3", "/a.mp3", "a.mp3\na.mp3", "", "a\\b.mp3", "./a.mp3"] {
            fs::write(&manifest, bad).unwrap();
            assert!(read_tracks(&root, &manifest).is_err(), "{bad:?}");
        }
        fs::write(&manifest, "a.mp3\n").unwrap();
        assert_eq!(read_tracks(&root, &manifest).unwrap().len(), 1);
    }
    #[test]
    fn cpu_only_cannot_silently_accept_xnnpack() {
        assert!(validate_provider(Provider::Cpu).is_ok());
        assert_eq!(validate_provider(Provider::Xnnpack).is_ok(), cfg!(feature="research-x1-xnnpack"));
    }
    #[test]
    fn bounded_parallel_settings() {
        let cpu = Provider::Cpu;
        let xnn = Provider::Xnnpack;
        assert_eq!(settings(cpu, 1, 1, None, false, 4, 4).unwrap(),
            Settings { workers: 1, ort_threads: 1, xnnpack_threads: None });
        assert_eq!(settings(xnn, 1, 1, None, false, 4, 4).unwrap().xnnpack_threads, Some(1));
        for n in 1..=4 {
            assert!(settings(cpu, 1, n, None, false, 4, 4).is_ok());
            assert!(settings(xnn, 1, 1, Some(n), false, 4, 4).is_ok());
            assert!(settings(cpu, n, 1, None, false, 4, 4).is_ok());
            assert!(settings(xnn, n, 1, Some(1), false, 4, 4).is_ok());
        }
        assert!(settings(xnn, 2, 1, Some(2), false, 4, 4).is_ok());
        assert!(settings(cpu, 2, 2, None, false, 4, 4).is_ok());
        assert!(settings(cpu, 2, 3, None, false, 4, 4).is_err());
        assert!(settings(xnn, 3, 1, Some(2), false, 4, 4).is_err());
        assert!(settings(xnn, 1, 2, Some(1), false, 4, 4).is_err());
        assert!(settings(cpu, 1, 1, Some(1), false, 4, 4).is_err());
        assert!(settings(cpu, 0, 1, None, false, 4, 4).is_err());
        assert!(settings(xnn, 1, 1, Some(0), false, 4, 4).is_err());
        assert!(settings(cpu, 1, 5, None, false, 4, 8).is_err());
        assert!(settings(cpu, 4, 1, None, false, 3, 4).is_err());
        assert!(settings(cpu, 4, 1, None, false, 4, 2).is_err());
        assert!(settings(cpu, 2, 1, None, true, 4, 4).is_err());
    }
    #[test]
    fn bounded_b1_settings() {
        let config = Settings { workers: 1, ort_threads: 1, xnnpack_threads: Some(1) };
        for size in [1,4,8] {
            assert!(validate_encoder_batch(Some(size), config, Provider::Xnnpack).is_ok());
            assert!(validate_encoder_batch(Some(size), Settings { workers: 2, ..config }, Provider::Xnnpack).is_ok());
        }
        for size in [0,2,3,5,6,7,9] {
            assert!(validate_encoder_batch(Some(size), config, Provider::Xnnpack).is_err());
        }
        assert!(validate_encoder_batch(Some(4), config, Provider::Cpu).is_err());
        assert!(validate_encoder_batch(Some(4), Settings { workers: 3, ..config }, Provider::Xnnpack).is_err());
        assert!(validate_encoder_batch(Some(4), Settings { xnnpack_threads: Some(2), ..config }, Provider::Xnnpack).is_err());
        assert!(validate_encoder_batch(None, config, Provider::Cpu).is_ok());
    }
    #[test]
    fn trace_keeps_provider_and_operator_separate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trace.json");
        fs::write(&path, r#"[{"cat":"Node","ph":"X","dur":4,"args":{"provider":"XnnpackExecutionProvider","op_name":"Conv"}},{"cat":"Node","ph":"X","dur":2,"args":{"provider":"CPUExecutionProvider","op_name":"Transpose"}}]"#).unwrap();
        let result = summarize_trace(&path, &dir.path().canonicalize().unwrap()).unwrap();
        assert_eq!(result["node_events"]["XnnpackExecutionProvider"], 1);
        assert_eq!(result["kernel_microseconds"]["CPUExecutionProvider"], 2.0);
    }
}
