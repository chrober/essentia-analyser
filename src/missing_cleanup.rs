//! Explicit active-catalogue cleanup. Absence from a list alone is not proof.
use anyhow::{bail, Context, Result};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;
use std::{collections::BTreeSet, fs, io::ErrorKind, path::Path};
use crate::{library_discovery, scan_progress::ScanProgress};

const TABLES: &[&str] = &["feature_decode_messages", "feature_decode_diagnostics",
    "feature_attempt_links", "feature_track_state", "feature_tracks"];

#[derive(Debug, Default, Serialize)]
pub struct CleanupReport {
    pub missing_tracks: usize,
    pub missing_feature_rows: usize,
    pub removed_tracks: usize,
    pub removed_feature_rows: usize,
    pub retained_unverified_tracks: usize,
    pub retained_reconciliation_tracks: usize,
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name], |r|r.get(0))?)
}

/// Check all components without following links. Only NotFound is evidence
/// of absence; verify that the containing directory can still be enumerated.
/// A skipped junction, nonregular entry or existing file is retained.
pub(crate) fn confirmed_missing(root: &Path, key: &str) -> Result<bool> {
    if !library_discovery::portable_key(key) { return Ok(false); }
    let mut path=root.to_path_buf();
    let mut parts=key.split('/').peekable();
    while let Some(part)=parts.next() {
        let parent=path.clone();
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if library_discovery::is_link(&meta) || (parts.peek().is_some() && !meta.is_dir()) {
                    return Ok(false);
                }
            }
            Err(err) if err.kind()==ErrorKind::NotFound => {
                // A failed stat alone can mean an offline or inaccessible share.
                // Require readable parent and no matching directory entry.
                for entry in fs::read_dir(&parent)
                    .with_context(|| format!("Cannot verify absence in {}",parent.display()))? {
                    let entry=entry?;
                    let name=entry.file_name();
                    if name==std::ffi::OsStr::new(part) {
                        return Ok(false);
                    }
                    #[cfg(windows)]
                    if name.to_string_lossy().to_lowercase()==part.to_lowercase() {
                        return Ok(false);
                    }
                }
                return match fs::symlink_metadata(&path) {
                    Err(e) if e.kind()==ErrorKind::NotFound => Ok(true),
                    Ok(_) => Ok(false),
                    Err(e) => Err(e).context("Cannot recheck missing path"),
                };
            }
            Err(e) => return Err(e).with_context(|| format!("Cannot inspect {}",path.display())),
        }
    }
    Ok(false)
}

/// Require recorded source-root provenance from currently linked features.
/// Older unlinked rows may be considered only when the sidecar has a known
/// matching root and at least one still-present exact active track.
pub(crate) fn verify_root(conn: &Connection, root: &Path) -> Result<()> {
    if !table_exists(conn,"analysis_runs")? || !table_exists(conn,"analysis_attempts")?
        || !table_exists(conn,"feature_attempt_links")? {
        bail!("Missing cleanup requires recorded source-root provenance");
    }
    let mut stmt=conn.prepare("SELECT DISTINCT r.settings_json FROM feature_attempt_links l
        JOIN feature_tracks t ON t.track_file=l.track_file AND t.model_id=l.model_id
        JOIN analysis_attempts a ON a.attempt_id=l.attempt_id
        JOIN analysis_runs r ON r.run_id=a.run_id")?;
    let settings=stmt.query_map([],|r|r.get::<_,String>(0))?;
    let mut roots=BTreeSet::new();
    for row in settings {
        let value:serde_json::Value=serde_json::from_str(&row?)?;
        let source=value["source_root"].as_str().context("Linked feature run has no recorded source root")?;
        if !value["library_root"].is_null() {
            bail!("Missing cleanup does not support mapped legacy absolute identities");
        }
        roots.insert(source.to_owned());
    }
    if roots.is_empty() { bail!("Missing cleanup requires at least one linked producing run"); }
    for old in roots {
        if fs::canonicalize(&old).context("Cannot resolve recorded source root")?!=root {
            bail!("Missing cleanup refused: recorded source root differs from selected root");
        }
    }
    Ok(())
}

fn cleanup_inner(conn: &Connection, root: &Path, discovered: &[String], dry_run: bool,
    protected:&BTreeSet<String>, preview_anchor:Option<&str>, progress: &mut ScanProgress) -> Result<CleanupReport> {
    let root_real=fs::canonicalize(root).context("Cannot resolve cleanup music root")?;
    if !root_real.is_dir() || discovered.is_empty() {
        bail!("Missing cleanup requires a nonempty complete filesystem discovery");
    }
    let catalogue:BTreeSet<&str>=discovered.iter().map(String::as_str).collect();
    let mut keys=BTreeSet::new();
    let mut tables=Vec::new();
    for &table in TABLES {
        if !table_exists(conn,table)? { continue; }
        tables.push(table);
        let mut stmt=conn.prepare(&format!("SELECT DISTINCT track_file FROM {table}"))?;
        for key in stmt.query_map([],|r|r.get::<_,String>(0))? { keys.insert(key?); }
    }
    let mut report=CleanupReport::default();
    let mut missing=Vec::new();
    progress.event_phase("checking_missing_files");
    progress.phase(format_args!("CLEANUP: checking {} stored identities",keys.len()));
    for (index,key) in keys.iter().enumerate() {
        progress.check_cancel()?;
        progress.update(format_args!("CLEANUP: {index}/{} stored identities checked",keys.len()),false,true);
        if catalogue.contains(key.as_str()) { continue; }
        if protected.contains(key) { report.retained_reconciliation_tracks+=1; continue; }
        if confirmed_missing(&root_real,key)? {
            missing.push(key);
        } else {
            report.retained_unverified_tracks+=1;
        }
    }
    if missing.is_empty() { return Ok(report); }
    verify_root(conn,&root_real)?;
    let mut anchor=None;
    if table_exists(conn,"feature_tracks")? {
        let mut stmt=conn.prepare("SELECT DISTINCT track_file FROM feature_tracks ORDER BY track_file")?;
        for row in stmt.query_map([],|r|r.get::<_,String>(0))? {
            let key=row?;
            if catalogue.contains(key.as_str()) {
                library_discovery::checked_path(&root_real,&key)?;
                anchor=Some(key);
                break;
            }
        }
    }
    if anchor.is_none() && dry_run {
        if let Some(key)=preview_anchor.filter(|k|catalogue.contains(*k)) {
            library_discovery::checked_path(&root_real,key)?;
            anchor=Some(key.to_owned());
        }
    }
    let anchor=anchor.context("Missing cleanup refused: no existing active track overlaps the discovered catalogue")?;
    for key in missing {
        progress.check_cancel()?;
        if !confirmed_missing(&root_real,key)? {
            report.retained_unverified_tracks+=1;
            continue;
        }
        progress.detail(format_args!("CLEANUP CANDIDATE {key}"));
        report.missing_tracks+=1;
        let feature_rows:i64=if tables.contains(&"feature_tracks") {
            conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file=?1",[key.as_str()],|r|r.get(0))?
        } else { 0 };
        report.missing_feature_rows+=feature_rows as usize;
        if !dry_run {
            // Explicit deletes also work with pre-existing optional v3 tables.
            // No model metadata, historical attempts, retired or legacy rows are deleted.
            for table in &tables {
                conn.execute(&format!("DELETE FROM {table} WHERE track_file=?1"),params![key])?;
            }
            report.removed_tracks+=1;
            report.removed_feature_rows+=feature_rows as usize;
        }
    }
    progress.check_cancel()?;
    if fs::canonicalize(root)?!=root_real { bail!("Music root changed during cleanup"); }
    library_discovery::checked_path(&root_real,&anchor)?;
    Ok(report)
}

/// Transaction covers all active removals. Cancellation or an error rolls
/// back all deletions; a read-only preview uses the same candidate checks.
pub fn reconcile(conn: &mut Connection, root: &Path, discovered: &[String], dry_run: bool,
    progress: &mut ScanProgress) -> Result<CleanupReport> {
    reconcile_protected(conn,root,discovered,dry_run,&BTreeSet::new(),None,progress)
}

pub(crate) fn reconcile_protected(conn:&mut Connection,root:&Path,discovered:&[String],dry_run:bool,
    protected:&BTreeSet<String>,preview_anchor:Option<&str>,progress:&mut ScanProgress)->Result<CleanupReport> {
    let report=if dry_run {
        let tx=conn.transaction()?;
        let report=cleanup_inner(&tx,root,discovered,true,protected,preview_anchor,progress)?;
        tx.rollback()?;
        report
    } else {
        let tx=conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let report=cleanup_inner(&tx,root,discovered,false,protected,None,progress)?;
        progress.check_cancel()?;
        tx.commit()?;
        report
    };
    progress.message(format_args!("CLEANUP: {} missing identities ({} active feature rows); {} removed; {} unverified retained; {} protected by reconciliation",
        report.missing_tracks,report.missing_feature_rows,report.removed_tracks,report.retained_unverified_tracks,report.retained_reconciliation_tracks));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan_progress::ProgressMode;

    fn fixture(root: &Path) -> Connection {
        let conn=Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE feature_tracks(track_file TEXT, model_id TEXT);
            CREATE TABLE feature_track_state(track_file TEXT);
            CREATE TABLE feature_decode_diagnostics(track_file TEXT);
            CREATE TABLE feature_decode_messages(track_file TEXT);
            CREATE TABLE feature_attempt_links(track_file TEXT, model_id TEXT, attempt_id INTEGER);
            CREATE TABLE analysis_runs(run_id INTEGER, settings_json TEXT);
            CREATE TABLE analysis_attempts(attempt_id INTEGER, run_id INTEGER);
            CREATE TABLE feature_retired_tracks(track_file TEXT);
            CREATE TABLE mood_tracks(track_file TEXT);
            INSERT INTO analysis_attempts VALUES(1,1);
            INSERT INTO feature_tracks VALUES('keep.mp3','genre'),('gone/a.mp3','genre'),('gone/a.mp3','moodtheme');
            INSERT INTO feature_attempt_links VALUES('keep.mp3','genre',1),('gone/a.mp3','genre',1);
            INSERT INTO feature_retired_tracks VALUES('gone/a.mp3');
            INSERT INTO mood_tracks VALUES('gone/a.mp3');").unwrap();
        for table in ["feature_track_state","feature_decode_diagnostics","feature_decode_messages"] {
            conn.execute(&format!("INSERT INTO {table} VALUES('gone/a.mp3')"),[]).unwrap();
        }
        conn.execute("INSERT INTO analysis_runs VALUES(1,?1)",
            [serde_json::json!({"source_root":root}).to_string()]).unwrap();
        conn
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"),[],|r|r.get(0)).unwrap()
    }

    #[test]
    fn preview_then_remove_all_active_heads_and_keep_history() {
        let root=tempfile::tempdir().unwrap();
        fs::write(root.path().join("keep.mp3"),b"fixture").unwrap();
        let mut conn=fixture(root.path());
        let keys=vec!["keep.mp3".into()];
        let mut p=ScanProgress::new(ProgressMode::Quiet,false);
        let preview=reconcile(&mut conn,root.path(),&keys,true,&mut p).unwrap();
        assert_eq!((preview.missing_tracks,preview.missing_feature_rows,preview.removed_tracks),(1,2,0));
        assert_eq!(count(&conn,"feature_tracks"),3);
        let applied=reconcile(&mut conn,root.path(),&keys,false,&mut p).unwrap();
        assert_eq!((applied.removed_tracks,applied.removed_feature_rows),(1,2));
        for (table,n) in [("feature_tracks",1),("feature_attempt_links",1),("feature_track_state",0),
            ("feature_decode_diagnostics",0),("feature_decode_messages",0),("analysis_attempts",1),
            ("analysis_runs",1),("feature_retired_tracks",1),("mood_tracks",1)] {
            assert_eq!(count(&conn,table),n, "{table}");
        }
        assert_eq!(reconcile(&mut conn,root.path(),&keys,false,&mut p).unwrap().removed_tracks,0);
    }

    #[test]
    fn wrong_root_and_zero_overlap_fail_without_mutation() {
        let root=tempfile::tempdir().unwrap();
        let wrong=tempfile::tempdir().unwrap();
        fs::write(wrong.path().join("keep.mp3"),b"fixture").unwrap();
        fs::write(root.path().join("new.mp3"),b"fixture").unwrap();
        let mut conn=fixture(root.path());
        let mut p=ScanProgress::new(ProgressMode::Quiet,false);
        assert!(reconcile(&mut conn,wrong.path(),&["keep.mp3".into()],false,&mut p).is_err());
        assert!(reconcile(&mut conn,root.path(),&["new.mp3".into()],false,&mut p).is_err());
        assert_eq!(count(&conn,"feature_tracks"),3);
    }

    #[test]
    fn actual_schema_readonly_preview_and_atomic_rollback() {
        let temp=tempfile::tempdir().unwrap();
        let music=temp.path().join("music");
        fs::create_dir(&music).unwrap();
        fs::write(music.join("keep.mp3"),b"fixture").unwrap();
        let db=temp.path().join("features.db");
        let mut conn=crate::storage::open_scan_db(&db).unwrap();
        conn.execute("INSERT INTO analysis_runs(run_id,analyser_version,settings_json,model_keys_json) VALUES(1,'fixture',?1,'{}')",
            [serde_json::json!({"source_root":music}).to_string()]).unwrap();
        conn.execute_batch("INSERT INTO feature_models VALUES('key','embedding','classifier','{}','profile','mean','[]',0);
            INSERT INTO analysis_attempts(attempt_id,run_id,track_file,outcome) VALUES
                (1,1,'keep.mp3','success'),(2,1,'gone-a.mp3','success'),(3,1,'gone-b.mp3','success');
            INSERT INTO feature_tracks(track_file,model_id,capability,audio_sha256,model_key,scores_f32_le,patches_analyzed)
                VALUES('keep.mp3','genre','genre','hash','key',zeroblob(4),1),
                ('gone-a.mp3','genre','genre','hash','key',zeroblob(4),1),
                ('gone-b.mp3','genre','genre','hash','key',zeroblob(4),1);
            INSERT INTO feature_attempt_links VALUES('keep.mp3','genre',1),('gone-a.mp3','genre',2),('gone-b.mp3','genre',3);
            INSERT INTO feature_track_state VALUES('gone-a.mp3','genre',1,1,'key');
            INSERT INTO feature_decode_diagnostics(track_file,model_id,model_key,policy,status,warning_count,stderr_lines)
                VALUES('gone-a.mp3','genre','key','accept','clean',0,0);
            INSERT INTO feature_decode_messages VALUES('gone-a.mp3','genre','key','[]','[]',0,0);
            CREATE TRIGGER reject_second_removal BEFORE DELETE ON feature_tracks
                WHEN OLD.track_file='gone-b.mp3' BEGIN SELECT RAISE(ABORT,'test rollback'); END;").unwrap();
        drop(conn);
        let before=fs::read(&db).unwrap();
        let mut ro=crate::storage::open_readonly_scan_db(&db).unwrap().unwrap();
        let mut progress=ScanProgress::new(ProgressMode::Quiet,false);
        let keys=vec!["keep.mp3".to_owned()];
        assert_eq!(reconcile(&mut ro,&music,&keys,true,&mut progress).unwrap().missing_tracks,2);
        drop(ro);
        assert_eq!(before,fs::read(&db).unwrap());
        conn=crate::storage::open_scan_db(&db).unwrap();
        assert!(reconcile(&mut conn,&music,&keys,false,&mut progress).is_err());
        assert_eq!(count(&conn,"feature_tracks"),3);
        assert_eq!(count(&conn,"feature_attempt_links"),3);
        assert_eq!(count(&conn,"feature_decode_messages"),1);
        assert_eq!(count(&conn,"feature_track_state"),1);
        conn.execute_batch("DROP TRIGGER reject_second_removal").unwrap();
        assert_eq!(reconcile(&mut conn,&music,&keys,false,&mut progress).unwrap().removed_tracks,2);
        assert_eq!(count(&conn,"feature_tracks"),1);
        assert_eq!(count(&conn,"feature_decode_messages"),0);
        assert_eq!(count(&conn,"analysis_attempts"),3);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    }

    #[test]
    fn absent_from_discovery_but_existing_is_not_missing() {
        let root=tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("gone")).unwrap();
        fs::write(root.path().join("gone/a.mp3"),b"fixture").unwrap();
        assert!(!confirmed_missing(root.path(),"gone/a.mp3").unwrap());
        assert!(!confirmed_missing(root.path(),"../outside.mp3").unwrap());
        assert!(confirmed_missing(root.path(),"gone/b.mp3").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn skipped_link_is_not_absence() {
        let root=tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(root.path().join("not-found"),root.path().join("alias")).unwrap();
        assert!(!confirmed_missing(root.path(),"alias/a.mp3").unwrap());
    }
}
