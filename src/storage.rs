//! Feature sidecar schema and explicit pre-release migration.
use anyhow::{bail, Context, Result};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, time::Duration};

pub const SCHEMA_VERSION: i64 = 4;
const LEGACY_TABLES: &[&str] = &["mood_track_state","mood_tracks","mood_models"];
const FEATURE_TABLES: &[&str] = &["feature_models","feature_tracks","feature_track_state",
    "feature_decode_diagnostics","feature_decode_messages","analysis_runs","analysis_attempts",
    "feature_attempt_links","feature_retired_tracks","feature_identity_reconciliations"];
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS feature_models (
    model_key TEXT PRIMARY KEY,
    embedding_model TEXT NOT NULL,
    classification_model TEXT NOT NULL,
    models_sha256_json TEXT NOT NULL,
    preprocessing_version TEXT NOT NULL,
    aggregation TEXT NOT NULL,
    classes_json TEXT NOT NULL,
    validated_against_essentia INTEGER NOT NULL CHECK (validated_against_essentia IN (0,1))
);
CREATE TABLE IF NOT EXISTS feature_tracks (
    track_file TEXT NOT NULL,
    model_id TEXT NOT NULL,
    capability TEXT NOT NULL,
    audio_sha256 TEXT NOT NULL,
    model_key TEXT NOT NULL REFERENCES feature_models(model_key),
    scores_f32_le BLOB NOT NULL CHECK (length(scores_f32_le) > 0 AND length(scores_f32_le) % 4 = 0),
    patches_analyzed INTEGER NOT NULL CHECK (patches_analyzed > 0),
    analyzed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (track_file, model_id)
);
CREATE INDEX IF NOT EXISTS feature_tracks_model_key_idx ON feature_tracks(model_key);
CREATE TABLE IF NOT EXISTS feature_track_state (
    track_file TEXT NOT NULL,
    model_id TEXT NOT NULL,
    file_size INTEGER NOT NULL,
    modified_ns INTEGER NOT NULL,
    model_key TEXT NOT NULL,
    PRIMARY KEY (track_file, model_id),
    FOREIGN KEY (track_file, model_id) REFERENCES feature_tracks(track_file, model_id) ON DELETE CASCADE
);
-- Decoder diagnostics; rejected attempts intentionally have no
-- foreign key to feature_tracks or feature_models, since neither was written.
CREATE TABLE IF NOT EXISTS feature_decode_diagnostics (
    track_file TEXT NOT NULL,
    model_id TEXT NOT NULL,
    model_key TEXT NOT NULL,
    policy TEXT NOT NULL CHECK(policy IN ('reject','accept')),
    status TEXT NOT NULL CHECK(status IN ('clean','accepted','rejected')),
    warning_count INTEGER NOT NULL CHECK(warning_count >= 0),
    stderr_lines INTEGER NOT NULL CHECK(stderr_lines >= warning_count),
    audio_sha256 TEXT,
    file_size INTEGER,
    modified_ns INTEGER,
    observed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (track_file,model_id,model_key)
);
-- Text is separate from counts to preserve older guard observations and make
-- absence of message capture distinguishable from an observed empty list.
CREATE TABLE IF NOT EXISTS feature_decode_messages (
    track_file TEXT NOT NULL,
    model_id TEXT NOT NULL,
    model_key TEXT NOT NULL,
    warning_messages_json TEXT NOT NULL,
    other_stderr_messages_json TEXT NOT NULL,
    warning_messages_omitted INTEGER NOT NULL CHECK(warning_messages_omitted >= 0),
    other_stderr_messages_omitted INTEGER NOT NULL CHECK(other_stderr_messages_omitted >= 0),
    PRIMARY KEY (track_file,model_id,model_key),
    FOREIGN KEY (track_file,model_id,model_key)
        REFERENCES feature_decode_diagnostics(track_file,model_id,model_key) ON DELETE CASCADE
);
"#;

pub fn readable_feature_schema(version: i64) -> bool { matches!(version,3|SCHEMA_VERSION) }

fn schema_version(conn: &Connection) -> Result<i64> {
    Ok(conn.pragma_query_value(None,"user_version",|r|r.get(0))?)
}

fn tables(conn:&Connection)->Result<Vec<String>> {
    let mut stmt=conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
    let rows=stmt.query_map([],|r|r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn validate_tables(conn:&Connection,version:i64)->Result<Vec<String>> {
    let names=tables(conn)?;
    if names.iter().any(|n|!FEATURE_TABLES.contains(&n.as_str())
        && !(version==3 && LEGACY_TABLES.contains(&n.as_str()))) {
        bail!("Refusing to alter unrelated SQLite database or unknown tables");
    }
    if version==0 && !names.is_empty() {bail!("Nonempty unversioned database refused")}
    if version==3 && FEATURE_TABLES[..3].iter().any(|name|!names.iter().any(|n|n==name)) {
        bail!("Schema v3 lacks required feature tables");
    }
    if version==SCHEMA_VERSION && FEATURE_TABLES.iter().any(|name|!names.iter().any(|n|n==name)) {
        bail!("Schema v4 lacks required feature tables");
    }
    Ok(names)
}

fn create_feature_tables(conn:&Connection)->Result<()> {
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(crate::scan_history::SCHEMA)?;
    conn.execute_batch(crate::track_reconciliation::SCHEMA)?;
    Ok(())
}

fn integrity(conn:&Connection)->Result<()> {
    let mut stmt=conn.prepare("PRAGMA quick_check")?;
    let results=stmt.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if results!=["ok"] {bail!("SQLite quick_check failed")}
    let mut stmt=conn.prepare("PRAGMA foreign_key_check")?;
    if stmt.query([])?.next()?.is_some() {bail!("SQLite foreign_key_check failed")}
    Ok(())
}

fn configure(conn:&Connection)->Result<()> {
    conn.busy_timeout(Duration::from_secs(10))?;
    conn.pragma_update(None,"foreign_keys",true)?;
    Ok(())
}

#[derive(Debug,Serialize)]
pub struct MigrationReport {
    pub from_version:i64,
    pub target_version:i64,
    pub dry_run:bool,
    pub migrated:bool,
    pub preserved_rows:BTreeMap<String,i64>,
    pub empty_legacy_tables_removed:Vec<String>,
}

fn migration_plan(conn:&Connection,dry_run:bool)->Result<MigrationReport> {
    let version=schema_version(conn)?;
    if !readable_feature_schema(version) {bail!("Migration requires a schema v3 or v4 feature database; found v{version}")}
    let names=validate_tables(conn,version)?;
    integrity(conn)?;
    let mut preserved_rows=BTreeMap::new();
    let mut legacy=Vec::new();
    for name in names {
        // Names are checked against the fixed allowlist above.
        let count:i64=conn.query_row(&format!("SELECT COUNT(*) FROM {name}"),[],|r|r.get(0))?;
        if LEGACY_TABLES.contains(&name.as_str()) {
            if count!=0 {bail!("Legacy table {name} contains {count} rows; migration refused to avoid loss of analysis data")}
            legacy.push(name);
        } else {preserved_rows.insert(name,count);}
    }
    Ok(MigrationReport{from_version:version,target_version:SCHEMA_VERSION,dry_run,migrated:false,
        preserved_rows,empty_legacy_tables_removed:legacy})
}

/// Explicit migration only, no audio/model access. No v1/v2 legacy conversion
/// or destructive drop of nonempty tables. Existing feature records are not
/// rewritten; the schema changes are committed in one SQLite transaction.
pub fn migrate_db(path:&Path,dry_run:bool)->Result<MigrationReport> {
    let flags=if dry_run {OpenFlags::SQLITE_OPEN_READ_ONLY} else {OpenFlags::SQLITE_OPEN_READ_WRITE};
    let mut conn=Connection::open_with_flags(path,flags)
        .with_context(||format!("Cannot open existing feature database {}",path.display()))?;
    configure(&conn)?;
    let tx=conn.transaction_with_behavior(if dry_run{TransactionBehavior::Deferred}else{TransactionBehavior::Immediate})?;
    let mut report=migration_plan(&tx,dry_run)?;
    if dry_run || report.from_version==SCHEMA_VERSION {
        tx.rollback()?;
        return Ok(report)
    }
    // Dependents first. Only empty tables can reach this point.
    for name in LEGACY_TABLES {
        tx.execute_batch(&format!("DROP TABLE IF EXISTS {name}"))?;
    }
    create_feature_tables(&tx)?;
    tx.pragma_update(None,"user_version",SCHEMA_VERSION)?;
    let after=migration_plan(&tx,false)?;
    for (name,count) in &report.preserved_rows {
        if after.preserved_rows.get(name)!=Some(count) {bail!("Migration changed row count for {name}")}
    }
    tx.commit()?;
    report.migrated=true;
    Ok(report)
}

pub fn model_key_for(
    embedding: &str,
    classifier: &str,
    hashes: &std::collections::BTreeMap<String,String>,
    preprocessing: &str,
    aggregation: &str,
    labels: &[String],
    validated: bool,
) -> Result<String> {
    let mut labels_sorted = labels.to_vec();
    labels_sorted.sort();
    if labels_sorted.is_empty() || labels_sorted.len() > 2048
        || labels_sorted.iter().any(|label| label.is_empty())
        || labels_sorted.windows(2).any(|w| w[0] == w[1]) {
        bail!("Model requires 1..2048 unique, nonempty class labels");
    }
    let fingerprint = serde_json::to_vec(&(
        embedding, classifier, hashes, preprocessing, aggregation, &labels_sorted, validated
    ))?;
    Ok(format!("{:x}", Sha256::digest(&fingerprint)))
}

pub fn open_scan_db(path:&Path)->Result<Connection> {
    let mut conn=Connection::open(path)
        .with_context(||format!("Cannot open feature database {}",path.display()))?;
    configure(&conn)?;
    let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version=schema_version(&tx)?;
    match version {
        0=>{validate_tables(&tx,version)?;create_feature_tables(&tx)?;
            tx.pragma_update(None,"user_version",SCHEMA_VERSION)?;}
        SCHEMA_VERSION=>{validate_tables(&tx,version)?;}
        3=>bail!("Schema v3 requires explicit migrate-db --db <path> before writing; preview with --dry-run"),
        _=>bail!("Unsupported writable feature schema v{version}"),
    }
    tx.commit()?;
    Ok(conn)
}

/// Existing v3 analysis evidence remains readable before migration. No writes
/// or schema changes are allowed through this entry point.
pub fn open_readonly_scan_db(path:&Path)->Result<Option<Connection>> {
    if !path.try_exists()? {return Ok(None)}
    let conn=Connection::open_with_flags(path,OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(||format!("Cannot read feature database {}",path.display()))?;
    conn.busy_timeout(Duration::from_secs(10))?;
    let version=schema_version(&conn)?;
    if !readable_feature_schema(version) {bail!("Unsupported readable feature schema v{version}")}
    validate_tables(&conn,version)?;
    Ok(Some(conn))
}

/// Optional Bliss catalogue, always read-only.
pub fn bliss_files(bliss_path: &Path) -> Result<Vec<String>> {
    let bliss = Connection::open_with_flags(bliss_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("Cannot read Bliss DB {}", bliss_path.display()))?;
    let mut stmt = bliss.prepare(
        "SELECT File FROM TracksV2 WHERE Ignore IS NOT 1 ORDER BY File"
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_schema_has_no_legacy_tables() {
        let c=open_scan_db(Path::new(":memory:")).unwrap();
        assert_eq!(schema_version(&c).unwrap(),4);
        assert_eq!(tables(&c).unwrap().len(),FEATURE_TABLES.len());
    }
    #[test]
    fn refuses_foreign_and_future_databases() {
        let temp=tempfile::tempdir().unwrap();
        let db=temp.path().join("other.db");
        let c=Connection::open(&db).unwrap();
        c.execute_batch("CREATE TABLE TracksV2(File TEXT);").unwrap();
        drop(c);
        let before=std::fs::read(&db).unwrap();
        assert!(open_scan_db(&db).is_err());
        assert_eq!(before,std::fs::read(&db).unwrap());
        let c=Connection::open(&db).unwrap();
        c.pragma_update(None,"user_version",5).unwrap();
        drop(c);
        assert!(open_scan_db(&db).is_err());
        assert!(migrate_db(&db,false).is_err());
        assert!(migrate_db(&temp.path().join("absent.db"),false).is_err());
    }
    fn snapshot(conn:&Connection)->BTreeMap<String,Vec<Vec<rusqlite::types::Value>>> {
        let mut result=BTreeMap::new();
        for table in FEATURE_TABLES {
            let mut stmt=conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid")).unwrap();
            let columns=stmt.column_count();
            let rows=stmt.query_map([],|r|(0..columns).map(|i|r.get(i)).collect::<rusqlite::Result<Vec<_>>>()).unwrap()
                .collect::<rusqlite::Result<Vec<_>>>().unwrap();
            result.insert(table.to_string(),rows);
        }
        result
    }

    #[test]
    fn v3_migration_preserves_every_feature_record_and_is_idempotent() {
        let temp=tempfile::tempdir().unwrap();
        let db=temp.path().join("feature-v3.db");
        let conn=open_scan_db(&db).unwrap();
        conn.execute_batch("INSERT INTO feature_models VALUES('key','embedding','classifier','{}','profile','mean','[]',0);
            INSERT INTO analysis_runs(run_id,analyser_version,settings_json,model_keys_json) VALUES(1,'fixture','{}','{\"genre\":\"key\"}');
            INSERT INTO analysis_attempts(attempt_id,run_id,track_file,outcome,audio_sha256,file_size,modified_ns,patches_analyzed,sample_rate)
                VALUES(1,1,'original.mp3','success','hash',100,1,7,16000),(2,1,'older.mp3','source_unavailable',NULL,NULL,NULL,NULL,NULL);
            INSERT INTO feature_tracks(track_file,model_id,capability,audio_sha256,model_key,scores_f32_le,patches_analyzed)
                VALUES('moved.mp3','genre','genre','hash','key',X'0000803E',7);
            INSERT INTO feature_track_state VALUES('moved.mp3','genre',100,2,'key');
            INSERT INTO feature_attempt_links VALUES('moved.mp3','genre',1);
            INSERT INTO feature_decode_diagnostics(track_file,model_id,model_key,policy,status,warning_count,stderr_lines,audio_sha256,file_size,modified_ns)
                VALUES('moved.mp3','genre','key','accept','accepted',1,1,'hash',100,2);
            INSERT INTO feature_decode_messages VALUES('moved.mp3','genre','key','[\"warning\"]','[]',0,0);
            INSERT INTO feature_identity_reconciliations(run_id,producing_attempt_id,model_id,model_key,audio_sha256,from_track,to_track,file_size,from_modified_ns,to_modified_ns)
                VALUES(1,1,'genre','key','hash','original.mp3','moved.mp3',100,1,2);
            INSERT INTO feature_retired_tracks(track_file,model_id,model_key,capability,audio_sha256,scores_f32_le,patches_analyzed,analyzed_at,retired_by_attempt_id,reason)
                VALUES('older.mp3','genre','key','genre','other',X'0000003F',4,'2026-01-01',2,'source_stat_changed');
            CREATE TABLE mood_models(model_key TEXT PRIMARY KEY);
            CREATE TABLE mood_tracks(track_file TEXT PRIMARY KEY, model_key TEXT REFERENCES mood_models(model_key));
            CREATE TABLE mood_track_state(track_file TEXT REFERENCES mood_tracks(track_file));
            PRAGMA user_version=3;").unwrap();
        let expected=snapshot(&conn);
        drop(conn);
        let before=std::fs::read(&db).unwrap();
        let preview=migrate_db(&db,true).unwrap();
        assert_eq!((preview.from_version,preview.target_version,preview.migrated),(3,4,false));
        assert_eq!(preview.empty_legacy_tables_removed.len(),3);
        assert!(open_scan_db(&db).is_err());
        assert_eq!(before,std::fs::read(&db).unwrap());
        assert!(migrate_db(&db,false).unwrap().migrated);
        let conn=open_scan_db(&db).unwrap();
        assert_eq!(snapshot(&conn),expected);
        assert_eq!(schema_version(&conn).unwrap(),4);
        integrity(&conn).unwrap();
        drop(conn);
        let before=std::fs::read(&db).unwrap();
        assert!(!migrate_db(&db,false).unwrap().migrated);
        assert_eq!(before,std::fs::read(&db).unwrap());
    }

    #[test]
    fn nonempty_legacy_is_never_discarded() {
        let temp=tempfile::tempdir().unwrap();
        let db=temp.path().join("legacy.db");
        let c=open_scan_db(&db).unwrap();
        c.execute_batch("PRAGMA user_version=3; CREATE TABLE mood_tracks(track_file TEXT);
            INSERT INTO mood_tracks VALUES('old.mp3');").unwrap();
        drop(c);
        let before=std::fs::read(&db).unwrap();
        assert!(migrate_db(&db,true).is_err());
        assert!(migrate_db(&db,false).is_err());
        assert_eq!(before,std::fs::read(&db).unwrap());
    }
    #[test]
    fn model_keys_still_distinguish_label_counts() {
        let hashes=BTreeMap::from([("head.onnx".into(),"1".repeat(64))]);
        let a=(0..56).map(|i|format!("label{i}")).collect::<Vec<_>>();
        let b=(0..87).map(|i|format!("label{i}")).collect::<Vec<_>>();
        assert_ne!(model_key_for("encoder","head",&hashes,"v4","mean",&a,false).unwrap(),
            model_key_for("encoder","head",&hashes,"v4","mean",&b,false).unwrap());
    }
}
