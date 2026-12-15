//! Private, bounded X1 research; deliberately no database or admission interface.
use anyhow::{bail, ensure, Context, Result};
use clap::{Args as ClapArgs, ValueEnum};
use ort::session::Session;
use serde::Serialize;
use std::{collections::{BTreeMap, HashSet}, fs, path::{Component, Path, PathBuf}, time::Instant};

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
           trace: Option<&Path>, index: usize) -> Result<Session> {
    let builder = Session::builder(env)?
        .with_intra_threads(1).map_err(|e| anyhow::anyhow!("{e}"))?
        .with_intra_op_spinning(false).map_err(|e| anyhow::anyhow!("{e}"))?;
    let builder = match provider {
        Provider::Cpu => builder,
        Provider::Xnnpack => {
            #[cfg(feature = "research-x1-xnnpack")]
            {
                builder.with_execution_providers([ort::ep::XNNPACK::default()
                    .with_intra_op_num_threads(std::num::NonZeroUsize::new(1).unwrap())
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

pub fn run(args: Args) -> Result<()> {
    validate_provider(args.provider)?;
    let root = args.source_root.canonicalize()?;
    let tracks = read_tracks(&root, &args.tracks_file)?;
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
    let backend = crate::essentia_worker::BackendChoice::from_cli(
        "essentia", Some(&args.essentia_worker), 900)?
        .with_decoder_policy(Some("accept"))?.with_pcm_streaming(true)?;
    let mut profiles = crate::features::load_profiles(&args.models_dir, Some(&args.registry), "genre,moodtheme")?;
    crate::features::retarget_profiles(&mut profiles, &backend)?;
    let mut engine = crate::features::FeatureEngine::with_session_factory(profiles, 1, &backend,
        |env, path, index| session(env, path, args.provider, trace.as_deref(), index))?;
    let mut reports = Vec::new();
    for (key, path) in tracks {
        let (report, proof) = crate::source_guard::analyse_checked(&path, None,
            || engine.analyze(&path, args.max_patches.map(|n| n as usize)),
            |r| r.audio_sha256.clone())?;
        proof.verify_still_current(None)?;
        reports.push(serde_json::json!({"track":key,"report":report}));
    }
    let mut traces = BTreeMap::new();
    if let Some(dir) = &trace {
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
    priority.collect_native_workers();
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "schema":"essentia-x1-research-v1","provider":args.provider,"ort_build_info":ort::info(),
        "xnnpack_compiled":cfg!(feature="research-x1-xnnpack"),"workers":1,"ort_threads":1,
        "xnnpack_threads":if args.provider==Provider::Xnnpack {Some(1)} else {None},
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
    fn trace_keeps_provider_and_operator_separate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trace.json");
        fs::write(&path, r#"[{"cat":"Node","ph":"X","dur":4,"args":{"provider":"XnnpackExecutionProvider","op_name":"Conv"}},{"cat":"Node","ph":"X","dur":2,"args":{"provider":"CPUExecutionProvider","op_name":"Transpose"}}]"#).unwrap();
        let result = summarize_trace(&path, &dir.path().canonicalize().unwrap()).unwrap();
        assert_eq!(result["node_events"]["XnnpackExecutionProvider"], 1);
        assert_eq!(result["kernel_microseconds"]["CPUExecutionProvider"], 2.0);
    }
}
