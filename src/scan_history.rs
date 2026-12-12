//! Analysis history is additive; existing feature fingerprints are never relabelled.
use anyhow::Result;
use rusqlite::{params, Connection};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS analysis_runs (
    run_id INTEGER PRIMARY KEY,
    started_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    analyser_version TEXT NOT NULL,
    executable_sha256 TEXT,
    settings_json TEXT NOT NULL,
    model_keys_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS analysis_attempts (
    attempt_id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES analysis_runs(run_id),
    track_file TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK(outcome IN ('success','analysis_failed','storage_failed','source_unavailable','mapping_failed')),
    file_size INTEGER,
    modified_ns INTEGER,
    audio_sha256 TEXT,
    patches_analyzed INTEGER,
    sample_rate INTEGER,
    timings_json TEXT,
    diagnostics_json TEXT,
    error_message TEXT,
    observed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS analysis_attempts_track_idx ON analysis_attempts(track_file,attempt_id DESC);
CREATE TABLE IF NOT EXISTS feature_attempt_links (
    track_file TEXT NOT NULL,
    model_id TEXT NOT NULL,
    attempt_id INTEGER NOT NULL REFERENCES analysis_attempts(attempt_id),
    PRIMARY KEY(track_file,model_id)
);
"#;

pub fn has_history(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT COUNT(*)=3 FROM sqlite_master WHERE type='table' AND name IN
         ('analysis_runs','analysis_attempts','feature_attempt_links')",
        [], |r| r.get(0),
    )?)
}

pub fn start_run(
    conn: &Connection,
    settings: &serde_json::Value,
    model_keys: &std::collections::BTreeMap<String, String>,
) -> Result<i64> {
    // Unknown identity stays NULL instead of inventing a build identifier.
    let hash = std::env::current_exe().ok().and_then(|p| crate::sha256_file(&p).ok());
    conn.execute(
        "INSERT INTO analysis_runs(analyser_version,executable_sha256,settings_json,model_keys_json)
         VALUES (?1,?2,?3,?4)",
        params![env!("CARGO_PKG_VERSION"), hash, serde_json::to_string(settings)?,
            serde_json::to_string(model_keys)?],
    )?;
    Ok(conn.last_insert_rowid())
}

pub struct SuccessEvidence<'a> {
    pub audio_sha256: &'a str,
    pub patches_analyzed: usize,
    pub diagnostics: Option<&'a crate::essentia_worker::DecoderDiagnostics>,
    pub timings: &'a crate::Timing,
    pub sample_rate: usize,
}

pub fn record(
    conn: &Connection, run_id: i64, track: &str, state: Option<(i64,i64)>,
    outcome: &str, success: Option<SuccessEvidence<'_>>, error: Option<&anyhow::Error>,
) -> Result<i64> {
    let diagnostics = match &success {
        Some(evidence) => evidence.diagnostics.map(serde_json::to_string).transpose()?,
        None => error.and_then(|err| err.downcast_ref::<crate::essentia_worker::DecoderRejected>())
            .map(|rejected| serde_json::to_string(&rejected.0)).transpose()?,
    };
    conn.execute(
        "INSERT INTO analysis_attempts(run_id,track_file,outcome,file_size,modified_ns,
          audio_sha256,patches_analyzed,sample_rate,timings_json,diagnostics_json,error_message)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![run_id,track,outcome,state.map(|s|s.0),state.map(|s|s.1),
            success.as_ref().map(|e|e.audio_sha256),
            success.as_ref().map(|e|e.patches_analyzed as i64),
            success.as_ref().map(|e|e.sample_rate as i64),
            success.as_ref().map(|e|serde_json::to_string(e.timings)).transpose()?,
            diagnostics,error.map(|e|format!("{e:#}"))],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Return the latest observation covering all requested model IDs. An updated
/// fingerprint is not permission to retry a known failed, unchanged source.
pub fn latest_failure(
    conn: &Connection, track: &str, model_ids: &[&str],
) -> Result<Option<Option<(i64,i64)>>> {
    if !has_history(conn)? { return Ok(None); }
    let mut stmt = conn.prepare(
        "SELECT a.outcome,a.file_size,a.modified_ns,r.model_keys_json
         FROM analysis_attempts a JOIN analysis_runs r USING(run_id)
         WHERE a.track_file=?1 ORDER BY a.attempt_id DESC"
    )?;
    let mut rows = stmt.query([track])?;
    while let Some(row) = rows.next()? {
        let keys: std::collections::BTreeMap<String,String> =
            serde_json::from_str(&row.get::<_,String>(3)?)?;
        if !model_ids.iter().all(|id| keys.contains_key(*id)) { continue; }
        let outcome: String = row.get(0)?;
        if outcome == "success" { return Ok(None); }
        let size: Option<i64> = row.get(1)?;
        let modified: Option<i64> = row.get(2)?;
        return Ok(Some(size.zip(modified)));
    }
    Ok(None)
}
