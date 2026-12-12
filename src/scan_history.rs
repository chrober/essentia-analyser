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
-- Retain prior vectors without exposing known-stale source identities to
-- existing v3 readers, which only read feature_tracks.
CREATE TABLE IF NOT EXISTS feature_retired_tracks (
    retired_id INTEGER PRIMARY KEY,
    track_file TEXT NOT NULL,
    model_id TEXT NOT NULL,
    model_key TEXT NOT NULL REFERENCES feature_models(model_key),
    capability TEXT NOT NULL,
    audio_sha256 TEXT NOT NULL,
    scores_f32_le BLOB NOT NULL,
    patches_analyzed INTEGER NOT NULL,
    analyzed_at TEXT NOT NULL,
    file_size INTEGER,
    modified_ns INTEGER,
    producing_attempt_id INTEGER REFERENCES analysis_attempts(attempt_id),
    retired_by_attempt_id INTEGER NOT NULL REFERENCES analysis_attempts(attempt_id),
    reason TEXT NOT NULL CHECK(reason IN ('source_hash_changed','source_stat_changed')),
    decoder_status TEXT,
    decoder_policy TEXT,
    warning_count INTEGER,
    stderr_lines INTEGER,
    warning_messages_json TEXT,
    other_stderr_messages_json TEXT,
    warning_messages_omitted INTEGER,
    other_stderr_messages_omitted INTEGER,
    diagnostic_observed_at TEXT,
    retired_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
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


/// Called inside the same transaction as the completed attempt. A failed
/// retry of unchanged audio leaves its old successful vector active. If the
/// source has a different verified hash (success) or observed stat (failure),
/// preserve the prior vector and diagnostics in the archive instead.
pub fn retire_stale_features(
    conn: &Connection, attempt_id: i64, track: &str,
    verified_hash: Option<&str>, state: Option<(i64,i64)>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO feature_retired_tracks(
            track_file,model_id,model_key,capability,audio_sha256,scores_f32_le,
            patches_analyzed,analyzed_at,file_size,modified_ns,producing_attempt_id,
            retired_by_attempt_id,reason,decoder_status,decoder_policy,warning_count,
            stderr_lines,warning_messages_json,other_stderr_messages_json,
            warning_messages_omitted,other_stderr_messages_omitted,diagnostic_observed_at)
         SELECT t.track_file,t.model_id,t.model_key,t.capability,t.audio_sha256,t.scores_f32_le,
            t.patches_analyzed,t.analyzed_at,s.file_size,s.modified_ns,l.attempt_id,?5,
            CASE WHEN ?2 IS NOT NULL THEN 'source_hash_changed' ELSE 'source_stat_changed' END,
            d.status,d.policy,d.warning_count,d.stderr_lines,m.warning_messages_json,
            m.other_stderr_messages_json,m.warning_messages_omitted,m.other_stderr_messages_omitted,d.observed_at
         FROM feature_tracks t
         LEFT JOIN feature_track_state s ON s.track_file=t.track_file AND s.model_id=t.model_id AND s.model_key=t.model_key
         LEFT JOIN feature_attempt_links l ON l.track_file=t.track_file AND l.model_id=t.model_id
         LEFT JOIN feature_decode_diagnostics d ON d.track_file=t.track_file AND d.model_id=t.model_id
             AND d.model_key=t.model_key AND d.audio_sha256=t.audio_sha256
         LEFT JOIN feature_decode_messages m ON m.track_file=d.track_file AND m.model_id=d.model_id AND m.model_key=d.model_key
         WHERE t.track_file=?1 AND (
             (?2 IS NOT NULL AND t.audio_sha256<>?2)
             OR (?2 IS NULL AND (s.file_size<>?3 OR s.modified_ns<>?4))
         )",
        params![track,verified_hash,state.map(|s|s.0),state.map(|s|s.1),attempt_id],
    )?;
    conn.execute(
        "DELETE FROM feature_attempt_links WHERE track_file=?1 AND model_id IN
         (SELECT model_id FROM feature_retired_tracks WHERE retired_by_attempt_id=?2 AND track_file=?1)",
        params![track,attempt_id],
    )?;
    conn.execute(
        "DELETE FROM feature_tracks WHERE track_file=?1 AND model_id IN
         (SELECT model_id FROM feature_retired_tracks WHERE retired_by_attempt_id=?2 AND track_file=?1)",
        params![track,attempt_id],
    )?;
    Ok(())
}
