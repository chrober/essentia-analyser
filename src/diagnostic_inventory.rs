//! Stable diagnostic taxonomy derived from existing observations. Read-only:
//! this also works on databases produced before the taxonomy was introduced.
use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::{collections::{BTreeMap, BTreeSet}, path::Path};

const TAXONOMY_VERSION: u32 = 1;
type Codes = BTreeSet<&'static str>;

#[derive(Debug, Serialize)]
pub struct Bucket {
    pub tracks: usize,
    /// Feature-head observations in current/legacy buckets; completed attempt
    /// observations in history buckets. Do not interpret as warning occurrences.
    pub observations: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_keys: Option<Vec<String>>,
}

#[derive(Default)]
struct Accumulator {
    keys: BTreeSet<String>,
    observations: usize,
}
type Buckets = BTreeMap<&'static str, Accumulator>;

fn add(buckets: &mut Buckets, track: &str, codes: Codes) {
    for code in codes {
        let bucket = buckets.entry(code).or_default();
        bucket.keys.insert(track.to_owned());
        bucket.observations += 1;
    }
}

fn finish(buckets: Buckets, include_tracks: bool) -> BTreeMap<&'static str, Bucket> {
    buckets.into_iter().map(|(code, bucket)| (code, Bucket {
        tracks: bucket.keys.len(), observations: bucket.observations,
        track_keys: include_tracks.then(|| bucket.keys.into_iter().collect()),
    })).collect()
}

#[derive(Debug, Serialize)]
pub struct DiagnosticReport {
    pub taxonomy_version: u32,
    pub current_feature_tracks: usize,
    pub current_feature_heads: usize,
    pub current_warned_tracks: usize,
    pub current_unknown_diagnostic_tracks: usize,
    pub current_feature_codes: BTreeMap<&'static str, Bucket>,
    pub attempt_history_available: bool,
    pub completed_attempts: usize,
    pub failed_attempts: usize,
    pub failed_attempt_codes: BTreeMap<&'static str, Bucket>,
    /// Older strict-guard records without a successful vector may overlap
    /// attempt history. These are historical observations, not retry decisions.
    pub legacy_rejection_codes: BTreeMap<&'static str, Bucket>,
}

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name], |r| r.get(0),
    )?)
}

/// Remove only recognized Essentia logger prefixes, not arbitrary text.
/// Codes describe observed messages, not inferred file damage or severity.
fn warning_code(message: &str) -> &'static str {
    let message = message.trim();
    let message = if let Some((prefix, body)) = message.strip_prefix('[').and_then(|s| s.split_once(']')) {
        if matches!(prefix.trim(), "WARNING" | "ERROR") { body.trim_start() } else { message }
    } else { message };
    match message {
        "AudioLoader: avcodec_send_packet error: Invalid data found when processing input" =>
            "decoder.invalid_packet",
        m if m.starts_with("AudioLoader: avcodec_send_packet error:") =>
            "decoder.send_packet_error",
        m if m.starts_with("AudioLoader: avcodec_receive_frame error:") =>
            "decoder.receive_frame_error",
        m if m.starts_with("AudioLoader: Error reading frame") =>
            "decoder.read_frame_error",
        _ => "decoder.warning_unclassified",
    }
}

fn observation_codes(
    warnings: i64, stderr_lines: i64,
    messages: Option<&[String]>, omitted: Option<i64>,
) -> Codes {
    let mut codes = Codes::new();
    if warnings < 0 || stderr_lines < warnings {
        codes.insert("diagnostic.capture_inconsistent");
        return codes;
    }
    if warnings == 0 {
        codes.insert("decoder.no_warnings_observed");
    } else {
        codes.insert("decoder.warnings_present");
    }
    if stderr_lines > warnings { codes.insert("native.other_stderr_present"); }
    match (messages, omitted) {
        (Some(messages), Some(omitted)) if omitted >= 0 &&
            i64::try_from(messages.len()).ok().and_then(|n| n.checked_add(omitted)) == Some(warnings) =>
        {
            for message in messages { codes.insert(warning_code(message)); }
            if omitted > 0 { codes.insert("decoder.warning_not_captured"); }
        }
        (None, None) => {
            codes.insert("diagnostic.message_capture_unknown");
            if warnings > 0 { codes.insert("decoder.warning_not_captured"); }
        }
        _ => { codes.insert("diagnostic.capture_inconsistent"); }
    }
    codes
}

pub(crate) fn database_observation_codes(
    warnings: i64, stderr: i64, messages: Option<&str>, omitted: Option<i64>,
) -> Codes {
    let parsed = messages.and_then(|m| serde_json::from_str::<Vec<String>>(m).ok());
    if messages.is_some() && parsed.is_none() {
        let mut codes = observation_codes(warnings, stderr, None, None);
        codes.insert("diagnostic.capture_inconsistent");
        return codes;
    }
    observation_codes(warnings, stderr, parsed.as_deref(), omitted)
}

pub(crate) fn failure_code(outcome: &str, error: Option<&str>) -> &'static str {
    match outcome {
        "source_unavailable" => return "source.unavailable",
        "mapping_failed" => return "source.mapping_failed",
        "storage_failed" => return "storage.failed",
        "analysis_failed" => (),
        _ => return "analysis.failure_unclassified",
    }
    let error = error.unwrap_or("");
    // Recognize only exact known source-guard messages and native error
    // envelope prefixes. Do not search arbitrary track paths or error text
    // for words such as "patch cap" or infer the cause of transport errors.
    if matches!(error,
        "Source changed after scan task was admitted" |
        "Audio source changed while hashing before decode" |
        "Original audio bytes differ before and after decode" |
        "Audio source changed between analysis and storage") {
        return "source.changed_during_analysis";
    }
    let native = error.strip_prefix("Native response failed: Essentia C++ frontend error: ")
        .or_else(|| error.strip_prefix("Essentia C++ frontend error: "));
    if let Some(native) = native {
        return match native {
            "song exceeds native IPC patch cap; specify a smaller explicit max-patches" =>
                "native.patch_limit_exceeded",
            "empty decoded audio" => "decoder.empty_audio",
            "audio too short" | "audio too short for EffNet patch" => "native.audio_too_short",
            n if n.starts_with("AudioLoader: Could not open file ") => "decoder.open_failed",
            _ => "native.frontend_failed",
        };
    }
    if error.starts_with("Guarded native worker response deadline or transport failure") ||
        error.starts_with("Guarded native decoder diagnostics deadline or transport failure") {
        return "native.deadline_or_transport_failure";
    }
    if error.starts_with("Native response failed") { return "native.response_failed"; }
    "analysis.failure_unclassified"
}

fn history_codes(outcome: &str, error: Option<&str>, diagnostics: Option<&str>) -> Codes {
    let mut codes = Codes::from([failure_code(outcome,error)]);
    if let Some(raw) = diagnostics {
        // DecoderDiagnostics is serialized in PR #9's attempt history.
        #[derive(serde::Deserialize)]
        struct Captured {
            policy: String,
            warning_count: i64,
            stderr_lines: i64,
            warning_messages: Vec<String>,
        }
        match serde_json::from_str::<Captured>(raw) {
            Ok(d) => {
                let omitted = i64::try_from(d.warning_messages.len()).ok()
                    .and_then(|n| d.warning_count.checked_sub(n));
                codes.extend(observation_codes(d.warning_count,d.stderr_lines,Some(&d.warning_messages),omitted));
                if d.policy == "reject" && d.warning_count > 0 {
                    codes.insert("decoder.warnings_rejected");
                    // A typed rejection is more precise than a generic
                    // unknown failure, while any known error envelope remains.
                    codes.remove("analysis.failure_unclassified");
                }
            }
            Err(_) => { codes.insert("diagnostic.capture_inconsistent"); }
        }
    }
    codes
}

pub fn inspect(database: &Path, include_tracks: bool) -> Result<DiagnosticReport> {
    let mut conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Cannot open feature sidecar read-only: {}", database.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    let tx = conn.transaction()?;
    let report = inspect_connection(&tx, include_tracks)?;
    tx.commit()?;
    Ok(report)
}

fn inspect_connection(conn: &Connection, include_tracks: bool) -> Result<DiagnosticReport> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if !crate::storage::readable_feature_schema(version) || !has_table(conn,"feature_tracks")? || !has_table(conn,"feature_track_state")? {
        bail!("Diagnostic inventory requires a feature sidecar with schema v3 or v4");
    }
    let has_diagnostics = has_table(conn,"feature_decode_diagnostics")?;
    let has_messages = has_diagnostics && has_table(conn,"feature_decode_messages")?;
    let has_history = has_table(conn,"analysis_attempts")?;
    let mut current = Buckets::new();
    let mut legacy = Buckets::new();
    let mut failures = Buckets::new();
    let mut tracks = BTreeSet::new();
    let mut warned_tracks = BTreeSet::new();
    let mut unknown_tracks = BTreeSet::new();
    let mut heads = 0usize;

    let diagnostic_columns = if has_diagnostics { "d.warning_count,d.stderr_lines" } else { "NULL,NULL" };
    let message_columns = if has_messages { "m.warning_messages_json,m.warning_messages_omitted" } else { "NULL,NULL" };
    let join_diagnostics = if has_diagnostics {
        "LEFT JOIN feature_decode_diagnostics d ON d.track_file=t.track_file AND d.model_id=t.model_id
         AND d.model_key=t.model_key AND d.audio_sha256=t.audio_sha256
         AND d.status IN ('clean','accepted')
         AND ((s.track_file IS NULL AND d.file_size IS NULL AND d.modified_ns IS NULL)
             OR (s.model_key=t.model_key AND s.file_size=d.file_size AND s.modified_ns=d.modified_ns))"
    } else { "" };
    let join_messages = if has_messages {
        "LEFT JOIN feature_decode_messages m ON m.track_file=d.track_file AND m.model_id=d.model_id AND m.model_key=d.model_key"
    } else { "" };
    let sql = format!(
        "SELECT t.track_file,{diagnostic_columns},{message_columns}
         FROM feature_tracks t
         LEFT JOIN feature_track_state s ON s.track_file=t.track_file AND s.model_id=t.model_id
         {join_diagnostics} {join_messages}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let track: String = row.get(0)?;
        heads += 1;
        let warnings: Option<i64> = row.get(1)?;
        let stderr: Option<i64> = row.get(2)?;
        let messages: Option<String> = row.get(3)?;
        let omitted: Option<i64> = row.get(4)?;
        let codes = match (warnings,stderr) {
            (Some(w),Some(s)) => {
                if w > 0 { warned_tracks.insert(track.clone()); }
                database_observation_codes(w,s,messages.as_deref(),omitted)
            }
            _ => {
                unknown_tracks.insert(track.clone());
                Codes::from(["diagnostic.observation_unknown"])
            }
        };
        add(&mut current,&track,codes);
        tracks.insert(track);
    }
    drop(rows);
    drop(stmt);

    if has_diagnostics {
        let sql = format!(
            "SELECT d.track_file,d.warning_count,d.stderr_lines,{message_columns}
             FROM feature_decode_diagnostics d {join_messages}
             WHERE d.status='rejected'
               AND NOT EXISTS(SELECT 1 FROM feature_tracks t
                   WHERE t.track_file=d.track_file AND t.model_id=d.model_id)"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let track: String = row.get(0)?;
            let messages: Option<String> = row.get(3)?;
            let mut codes = database_observation_codes(row.get(1)?,row.get(2)?,messages.as_deref(),row.get(4)?);
            codes.insert("decoder.warnings_rejected");
            add(&mut legacy,&track,codes);
        }
    }

    let mut completed_attempts = 0usize;
    let mut failed_attempts = 0usize;
    if has_history {
        let mut stmt = conn.prepare("SELECT track_file,outcome,error_message,diagnostics_json FROM analysis_attempts")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            completed_attempts += 1;
            let outcome: String = row.get(1)?;
            if outcome == "success" { continue; }
            failed_attempts += 1;
            let track: String = row.get(0)?;
            let error: Option<String> = row.get(2)?;
            let diagnostics: Option<String> = row.get(3)?;
            add(&mut failures,&track,history_codes(&outcome,error.as_deref(),diagnostics.as_deref()));
        }
    }
    Ok(DiagnosticReport {
        taxonomy_version: TAXONOMY_VERSION,
        current_feature_tracks: tracks.len(), current_feature_heads: heads,
        current_warned_tracks: warned_tracks.len(), current_unknown_diagnostic_tracks: unknown_tracks.len(),
        current_feature_codes: finish(current,include_tracks),
        attempt_history_available: has_history, completed_attempts, failed_attempts,
        failed_attempt_codes: finish(failures,include_tracks),
        legacy_rejection_codes: finish(legacy,include_tracks),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVALID: &str = "[ WARNING  ] AudioLoader: avcodec_send_packet error: Invalid data found when processing input";

    #[test]
    fn taxonomy_is_conservative_and_records_missing_capture() {
        assert_eq!(warning_code(INVALID),"decoder.invalid_packet");
        assert_eq!(warning_code("AudioLoader: avcodec_receive_frame error: corrupt"),"decoder.receive_frame_error");
        assert_eq!(warning_code("unrelated log: AudioLoader: avcodec_send_packet error: Invalid data found when processing input"),"decoder.warning_unclassified");
        let codes = observation_codes(3,4,Some(&[INVALID.into()]),Some(2));
        assert!(codes.contains("decoder.invalid_packet"));
        assert!(codes.contains("decoder.warning_not_captured"));
        assert!(codes.contains("native.other_stderr_present"));
        assert!(!codes.contains("decoder.no_warnings_observed"));
        assert!(database_observation_codes(1,1,Some("not json"),Some(0)).contains("diagnostic.capture_inconsistent"));
        assert_eq!(failure_code("analysis_failed",Some("Native response failed: Essentia C++ frontend error: song exceeds native IPC patch cap; specify a smaller explicit max-patches")),"native.patch_limit_exceeded");
        assert_eq!(failure_code("analysis_failed",Some("Native response failed: Essentia C++ frontend error: AudioLoader: Could not open file \"track\"")),"decoder.open_failed");
        assert_eq!(failure_code("analysis_failed",Some("Native response failed")),"native.response_failed");
        assert_eq!(failure_code("analysis_failed",Some("path /song exceeds native IPC patch cap; specify a smaller explicit max-patches")),"analysis.failure_unclassified");
        assert!(history_codes("analysis_failed",None,Some(&serde_json::json!({
            "policy":"reject","warning_count":1,"stderr_lines":1,"warning_messages":[INVALID]
        }).to_string())).contains("decoder.warnings_rejected"));
    }

    fn legacy_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA user_version=3;
             CREATE TABLE feature_tracks(track_file TEXT,model_id TEXT,model_key TEXT,audio_sha256 TEXT);
             CREATE TABLE feature_track_state(track_file TEXT,model_id TEXT,model_key TEXT,file_size INTEGER,modified_ns INTEGER);
             INSERT INTO feature_tracks VALUES('warn.mp3','genre','g','hash'),('warn.mp3','moodtheme','m','hash'),('unknown.mp3','genre','g','new');
             INSERT INTO feature_track_state VALUES('warn.mp3','genre','g',100,1),('warn.mp3','moodtheme','m',100,1),('unknown.mp3','genre','g',100,1);"
        ).unwrap();
        conn
    }

    #[test]
    fn no_history_or_guard_diagnostics_are_unknown_not_clean() {
        let conn = legacy_db();
        let report = inspect_connection(&conn,false).unwrap();
        assert_eq!(report.current_feature_tracks,2);
        assert_eq!(report.current_feature_heads,3);
        assert_eq!(report.current_unknown_diagnostic_tracks,2);
        assert!(!report.attempt_history_available);
        assert_eq!(report.current_feature_codes["diagnostic.observation_unknown"].tracks,2);
        assert!(report.current_feature_codes["diagnostic.observation_unknown"].track_keys.is_none());
        assert!(!report.current_feature_codes.contains_key("decoder.no_warnings_observed"));
    }

    #[test]
    fn inventory_deduplicates_heads_and_separates_historical_failures() {
        let conn = legacy_db();
        conn.execute_batch(
            "CREATE TABLE feature_decode_diagnostics(track_file TEXT,model_id TEXT,model_key TEXT,audio_sha256 TEXT,file_size INTEGER,modified_ns INTEGER,status TEXT,warning_count INTEGER,stderr_lines INTEGER);
             CREATE TABLE feature_decode_messages(track_file TEXT,model_id TEXT,model_key TEXT,warning_messages_json TEXT,warning_messages_omitted INTEGER);
             INSERT INTO feature_decode_diagnostics VALUES
              ('warn.mp3','genre','g','hash',100,1,'accepted',1,1),
              ('warn.mp3','moodtheme','m','hash',100,1,'accepted',1,1),
              ('unknown.mp3','genre','g','old',100,1,'accepted',1,1),
              ('rejected.mp3','genre','g',NULL,100,1,'rejected',1,1);
             CREATE TABLE analysis_attempts(track_file TEXT,outcome TEXT,error_message TEXT,diagnostics_json TEXT);
             INSERT INTO analysis_attempts VALUES
              ('warn.mp3','success',NULL,NULL),
              ('long.mp3','analysis_failed','Native response failed: Essentia C++ frontend error: song exceeds native IPC patch cap; specify a smaller explicit max-patches',NULL),
              ('long.mp3','analysis_failed','Native response failed',NULL),
              ('missing.mp3','source_unavailable','file missing',NULL);"
        ).unwrap();
        for (track,model,key) in [("warn.mp3","genre","g"),("warn.mp3","moodtheme","m"),("rejected.mp3","genre","g")] {
            conn.execute("INSERT INTO feature_decode_messages VALUES(?1,?2,?3,?4,0)",
                rusqlite::params![track,model,key,serde_json::to_string(&[INVALID]).unwrap()]).unwrap();
        }
        let report = inspect_connection(&conn,true).unwrap();
        assert_eq!(report.current_warned_tracks,1);
        assert_eq!(report.current_unknown_diagnostic_tracks,1);
        assert_eq!(report.current_feature_codes["decoder.invalid_packet"].tracks,1);
        assert_eq!(report.current_feature_codes["decoder.invalid_packet"].observations,2);
        assert_eq!(report.current_feature_codes["decoder.invalid_packet"].track_keys.as_deref().unwrap(), &["warn.mp3"]);
        assert_eq!(report.completed_attempts,4);
        assert_eq!(report.failed_attempts,3);
        assert_eq!(report.failed_attempt_codes["native.patch_limit_exceeded"].tracks,1);
        assert_eq!(report.failed_attempt_codes["native.response_failed"].tracks,1);
        assert_eq!(report.failed_attempt_codes["source.unavailable"].tracks,1);
        assert_eq!(report.legacy_rejection_codes["decoder.warnings_rejected"].tracks,1);
    }
}
