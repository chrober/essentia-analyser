//! Bounded diagnostic comparison of source guards, without admission or ONNX.
use crate::{batch, library_discovery, source_guard::{self, SourceEvidence, SourceFsMetrics, SourceReadMetrics}};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs::File, io::Read, path::Path, time::Instant};

const MAX_TRACKS: usize = 256;
const MAX_FILE_BYTES: i64 = 64 * 1024 * 1024;
const MAX_PLANNED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, clap::ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Variant {
    Baseline,
    Coalesced,
    /// Windows only: actual file identity and final path from one reopened handle.
    #[cfg(windows)]
    HandleIdentity,
    /// Windows only: explicit legacy 64-bit index diagnostic; not a fallback.
    #[cfg(windows)]
    LegacyIdentity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest { tracks: Vec<Track> }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Track {
    track: String,
    file_size: i64,
    modified_ns: i64,
    sha256: String,
}

impl Manifest {
    fn validate(&self) -> Result<u64> {
        if self.tracks.is_empty() || self.tracks.len() > MAX_TRACKS {
            bail!("Probe requires 1..={MAX_TRACKS} tracks");
        }
        let mut keys = BTreeSet::new();
        let mut bytes = 0u64;
        for t in &self.tracks {
            if !library_discovery::portable_key(&t.track) || !keys.insert(&t.track) {
                bail!("Unsafe or duplicate probe track key");
            }
            if t.file_size <= 0 || t.file_size > MAX_FILE_BYTES || t.modified_ns < 0
                || t.sha256.len() != 64 || !t.sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                bail!("Invalid or oversized probe source identity");
            }
            bytes += t.file_size as u64;
        }
        if bytes > MAX_PLANNED_BYTES { bail!("Probe planned byte budget exceeded"); }
        Ok(bytes)
    }
}

#[derive(Serialize)]
pub(crate) struct ProbeReport {
    status: &'static str,
    variant: Variant,
    tracks: usize,
    pub matches: usize,
    pub mismatches: usize,
    planned_bytes: u64,
    bytes_read: u64,
    wall_seconds: f64,
    path_validation_seconds: f64,
    source_guard_seconds: f64,
    read_seconds: f64,
    sha256_seconds: f64,
    operations: SourceFsMetrics,
    admission_performed: bool,
    audio_inference_performed: bool,
    limitations: [&'static str; 4],
}

pub(crate) fn run(root: &Path, manifest_path: &Path, variant: Variant) -> Result<ProbeReport> {
    let mut raw = Vec::new();
    File::open(manifest_path)?.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES { bail!("Probe manifest exceeds size limit"); }
    let manifest: Manifest = serde_json::from_slice(&raw)?;
    run_manifest(root, &manifest, variant)
}

fn run_manifest(root: &Path, manifest: &Manifest, variant: Variant) -> Result<ProbeReport> {
    let planned_bytes = manifest.validate()?;
    let started = Instant::now();
    let mut report = ProbeReport {
        status: "SOURCE_GUARD_PROBE_COMPLETE", variant, tracks: manifest.tracks.len(),
        matches: 0, mismatches: 0, planned_bytes, bytes_read: 0, wall_seconds: 0.0,
        path_validation_seconds: 0.0, source_guard_seconds: 0.0, read_seconds: 0.0,
        sha256_seconds: 0.0, operations: SourceFsMetrics::default(),
        admission_performed: false, audio_inference_performed: false,
        limitations: [
            "Diagnostic source guard only; no SQLite, profile validation or admission.",
            "Planned byte budget assumes stable source size; logical bytes are not measured NAS traffic.",
            "Coalesced and identity candidates have fewer independent path observations; no variant is an atomic snapshot.",
            "Handle-identity and legacy-identity require their explicitly selected Windows identity API and normalized handle path support; no fallback.",
        ],
    };
    for t in &manifest.tracks {
        let at = Instant::now();
        let (path, meta) = library_discovery::checked_path_with_metadata(root, &t.track)?;
        let state = batch::file_stat_from_metadata(&path, &meta)?;
        if state != (t.file_size, t.modified_ns) { bail!("Probe source stat mismatch: {}", t.track); }
        report.path_validation_seconds += at.elapsed().as_secs_f64();
        let at = Instant::now();
        let mut metrics = SourceReadMetrics::default();
        let matches = match variant {
            Variant::Baseline => {
                let proof = SourceEvidence::begin_measured(&path, Some(state), &mut metrics)?;
                let matches = proof.sha256() == t.sha256;
                if matches { proof.verify_measured(Some(state), &mut metrics.fs)?; }
                matches
            }
            Variant::Coalesced => source_guard::probe_coalesced_hash(&path, state, &t.sha256, &mut metrics)?,
            #[cfg(windows)]
            Variant::HandleIdentity => source_guard::probe_handle_identity_hash(&path, state, &t.sha256, &mut metrics)?,
            #[cfg(windows)]
            Variant::LegacyIdentity => source_guard::probe_legacy_identity_hash(&path, state, &t.sha256, &mut metrics)?,
        };
        report.source_guard_seconds += at.elapsed().as_secs_f64();
        if matches { report.matches += 1; } else { report.mismatches += 1; }
        report.bytes_read += metrics.bytes_read;
        report.read_seconds += metrics.read_seconds;
        report.sha256_seconds += metrics.sha256_seconds;
        report.operations.add(metrics.fs);
    }
    report.wall_seconds = started.elapsed().as_secs_f64();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(windows)]
    #[test]
    fn handle_identity_variant_is_reported_with_separate_operation_counts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"fixture").unwrap();
        let (file_size, modified_ns) = batch::file_stat(&path).unwrap();
        let mut manifest = Manifest { tracks: vec![Track {
            track: "song.mp3".into(), file_size, modified_ns,
            sha256: crate::sha256_file(&path).unwrap(),
        }] };
        let report = run_manifest(dir.path(), &manifest, Variant::HandleIdentity).unwrap();
        assert_eq!(report.matches, 1);
        assert_eq!(report.mismatches, 0);
        assert_eq!(report.bytes_read, 7);
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["variant"], "handle_identity");
        assert_eq!(value["operations"]["identity_open"]["calls"], 1);
        assert_eq!(value["operations"]["file_identity"]["calls"], 2);
        assert_eq!(value["operations"]["handle_final_path"]["calls"], 1);
        assert_eq!(value["operations"]["canonicalize"]["calls"], 1);
        assert_eq!(value["operations"]["path_metadata"]["calls"], 0);
        manifest.tracks[0].sha256 = "0".repeat(64);
        let report = run_manifest(dir.path(), &manifest, Variant::HandleIdentity).unwrap();
        assert_eq!(report.mismatches, 1);
        assert_eq!(report.matches, 0);
    }

    #[cfg(windows)]
    #[test]
    fn legacy_identity_variant_reports_explicit_api_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"fixture").unwrap();
        let (file_size, modified_ns) = batch::file_stat(&path).unwrap();
        let mut manifest = Manifest { tracks: vec![Track {
            track: "song.mp3".into(), file_size, modified_ns,
            sha256: crate::sha256_file(&path).unwrap(),
        }] };
        let report = run_manifest(dir.path(), &manifest, Variant::LegacyIdentity).unwrap();
        assert_eq!(report.matches, 1);
        assert_eq!(report.mismatches, 0);
        assert_eq!(report.bytes_read, 7);
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["variant"], "legacy_identity");
        for (op,calls) in [("open",1),("identity_open",1),("handle_metadata",3),
            ("file_identity",2),("handle_final_path",1),("canonicalize",1),("path_metadata",0)] {
            assert_eq!(value["operations"][op]["calls"],calls);
        }
        manifest.tracks[0].sha256 = "0".repeat(64);
        let report = run_manifest(dir.path(), &manifest, Variant::LegacyIdentity).unwrap();
        assert_eq!(report.mismatches, 1);
        assert_eq!(report.matches, 0);
    }

    #[test]
    fn both_variants_compare_the_same_expected_source_and_count_operations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"fixture").unwrap();
        let (file_size, modified_ns) = batch::file_stat(&path).unwrap();
        let mut manifest = Manifest { tracks: vec![Track {
            track: "song.mp3".into(), file_size, modified_ns,
            sha256: crate::sha256_file(&path).unwrap(),
        }] };
        for (variant, canonicalize, path_metadata) in [(Variant::Baseline, 3, 2), (Variant::Coalesced, 2, 1)] {
            let r = run_manifest(dir.path(), &manifest, variant).unwrap();
            assert_eq!(r.matches, 1);
            assert_eq!(r.mismatches, 0);
            assert_eq!(r.bytes_read, 7);
            assert_eq!(r.operations.open.calls, 1);
            assert_eq!(r.operations.handle_metadata.calls, 2);
            assert_eq!(r.operations.canonicalize.calls, canonicalize);
            assert_eq!(r.operations.path_metadata.calls, path_metadata);
        }
        manifest.tracks[0].sha256 = "0".repeat(64);
        for variant in [Variant::Baseline, Variant::Coalesced] {
            let r = run_manifest(dir.path(), &manifest, variant).unwrap();
            assert_eq!(r.mismatches, 1);
            assert_eq!(r.matches, 0);
            assert_eq!(r.operations.canonicalize.calls, 2);
            assert_eq!(r.operations.path_metadata.calls, 1);
        }
        manifest.tracks[0].file_size += 1;
        assert!(run_manifest(dir.path(), &manifest, Variant::Coalesced).is_err());
        manifest.tracks[0].track = "../escape.mp3".into();
        assert!(manifest.validate().is_err());
        manifest.tracks[0].track = "song.mp3".into();
        manifest.tracks[0].file_size = MAX_FILE_BYTES+1;
        assert!(manifest.validate().is_err());
    }
}
