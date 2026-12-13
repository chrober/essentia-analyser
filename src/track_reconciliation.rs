//! Explicit, exact-byte, one-to-one relocation of active feature identities.
//! Original producing attempts and run recipes remain immutable.
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Serialize;
use std::{collections::{BTreeMap,BTreeSet}, fs, path::Path};
use crate::{library_discovery, missing_cleanup, scan_progress::ScanProgress,
    source_guard::SourceEvidence};

pub const TABLE: &str = "feature_identity_reconciliations";
// Required in schema v4; v3 previews may have no relocation table.
pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS feature_identity_reconciliations(
    reconciliation_id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES analysis_runs(run_id),
    producing_attempt_id INTEGER NOT NULL REFERENCES analysis_attempts(attempt_id),
    model_id TEXT NOT NULL,
    model_key TEXT NOT NULL REFERENCES feature_models(model_key),
    audio_sha256 TEXT NOT NULL,
    from_track TEXT NOT NULL,
    to_track TEXT NOT NULL,
    file_size INTEGER NOT NULL,
    from_modified_ns INTEGER NOT NULL,
    to_modified_ns INTEGER NOT NULL,
    previous_id INTEGER REFERENCES feature_identity_reconciliations(reconciliation_id),
    observed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    CHECK(from_track<>to_track)
);
CREATE INDEX IF NOT EXISTS feature_identity_reconciliations_attempt_idx
ON feature_identity_reconciliations(producing_attempt_id,model_id,reconciliation_id);
"#;

#[derive(Debug,Default,Serialize)]
pub struct MoveReport {
    pub hashed_candidates: usize,
    pub matched_tracks: usize,
    pub matched_feature_rows: usize,
    pub moved_tracks: usize,
    pub admitted_matches: usize,
    pub withheld_admission_matches: usize,
    pub ambiguous_hash_groups: usize,
    pub retained_unverified_tracks: usize,
    #[serde(skip)]
    pub planned: BTreeMap<String,(i64,i64)>,
    #[serde(skip)]
    pub planned_admitted: BTreeSet<String>,
    #[serde(skip)]
    pub withheld_destinations: BTreeSet<String>,
    #[serde(skip)]
    pub protected: BTreeSet<String>,
}

#[derive(Debug)]
struct Head {
    id:String, key:String, hash:String, size:Option<i64>, modified:Option<i64>,
    attempt:Option<i64>, origin:Option<String>, outcome:Option<String>,
    origin_hash:Option<String>, origin_size:Option<i64>, origin_modified:Option<i64>,
    patches:i64, origin_patches:Option<i64>, sample_rate:Option<i64>, run_keys:Option<String>,
}

fn table_exists(conn:&Connection,name:&str)->Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],|r|r.get(0))?)
}

fn load_heads(conn:&Connection,track:Option<&str>)->Result<BTreeMap<String,Vec<Head>>> {
    let mut result:BTreeMap<String,Vec<Head>>=BTreeMap::new();
    let filter=if track.is_some(){" WHERE t.track_file=?1"}else{""};
    let mut stmt=conn.prepare(&format!("SELECT t.track_file,t.model_id,t.model_key,t.audio_sha256,
        s.file_size,s.modified_ns,l.attempt_id,a.track_file,a.outcome,a.audio_sha256,
        a.file_size,a.modified_ns,t.patches_analyzed,a.patches_analyzed,a.sample_rate,r.model_keys_json
        FROM feature_tracks t
        LEFT JOIN feature_track_state s ON s.track_file=t.track_file AND s.model_id=t.model_id AND s.model_key=t.model_key
        LEFT JOIN feature_attempt_links l ON l.track_file=t.track_file AND l.model_id=t.model_id
        LEFT JOIN analysis_attempts a ON a.attempt_id=l.attempt_id
        LEFT JOIN analysis_runs r ON r.run_id=a.run_id{filter} ORDER BY t.track_file,t.model_id"))?;
    let bind:Vec<&str>=track.into_iter().collect();
    let rows=stmt.query_map(rusqlite::params_from_iter(bind),|r| Ok((r.get::<_,String>(0)?,Head{
        id:r.get(1)?,key:r.get(2)?,hash:r.get(3)?,size:r.get(4)?,modified:r.get(5)?,
        attempt:r.get(6)?,origin:r.get(7)?,outcome:r.get(8)?,origin_hash:r.get(9)?,
        origin_size:r.get(10)?,origin_modified:r.get(11)?,patches:r.get(12)?,
        origin_patches:r.get(13)?,sample_rate:r.get(14)?,run_keys:r.get(15)?,
    })))?;
    for row in rows { let (track,head)=row?; result.entry(track).or_default().push(head); }
    Ok(result)
}

// Return the previous verified relocation, if any. The latest relocation
// must match the current path/stat and the same immutable producing attempt.
// A subsequent real analysis has a different attempt ID.
fn prior(conn:&Connection, track:&str, h:&Head)->Result<Option<Option<i64>>> {
    let Some(attempt)=h.attempt else {return Ok(None)};
    let valid=h.outcome.as_deref()==Some("success") && h.origin_hash.as_deref()==Some(h.hash.as_str())
        && h.origin_size==h.size && h.size.is_some_and(|s|s>0)
        && h.modified.is_some() && h.patches>0 && h.origin_patches==Some(h.patches)
        && h.sample_rate==Some(16000)
        && h.run_keys.as_ref().and_then(|v|serde_json::from_str::<BTreeMap<String,String>>(v).ok())
            .is_some_and(|m|m.get(&h.id)==Some(&h.key));
    if !valid {return Ok(None)}
    let uses:i64=conn.query_row("SELECT COUNT(*) FROM feature_attempt_links WHERE attempt_id=?1 AND model_id=?2",
        params![attempt,h.id],|r|r.get(0))?;
    if uses!=1 {return Ok(None)}
    let (Some(mut path),Some(mut ns))=(h.origin.clone(),h.origin_modified) else {return Ok(None)};
    let mut previous:Option<i64>=None;
    if table_exists(conn,TABLE)? {
        let mut stmt=conn.prepare("SELECT reconciliation_id,from_track,to_track,model_key,audio_sha256,
            file_size,from_modified_ns,to_modified_ns,previous_id
            FROM feature_identity_reconciliations WHERE producing_attempt_id=?1 AND model_id=?2
            ORDER BY reconciliation_id")?;
        let mut rows=stmt.query(params![attempt,h.id])?;
        while let Some(row)=rows.next()? {
            let from:String=row.get(1)?;
            let to:String=row.get(2)?;
            if from!=path || from==to || row.get::<_,String>(3)?!=h.key
                || row.get::<_,String>(4)?!=h.hash || Some(row.get::<_,i64>(5)?)!=h.size
                || row.get::<_,i64>(6)?!=ns || row.get::<_,Option<i64>>(8)?!=previous {
                return Ok(None)
            }
            previous=Some(row.get(0)?);
            path=to;
            ns=row.get(7)?;
        }
    }
    Ok((path==track && Some(ns)==h.modified).then_some(previous))
}

/// Shared proof of direct or relocated producing-attempt identity for the
/// selected active heads. Does not itself authorize cross-profile reuse.
pub(crate) fn verified_links(conn:&Connection,track:&str,ids:&[&str])->Result<bool>{
    let rows=load_heads(conn,Some(track))?;
    let Some(heads)=rows.get(track) else{return Ok(false)};
    for id in ids {
        let Some(h)=heads.iter().find(|h|h.id==*id) else{return Ok(false)};
        if prior(conn,track,h)?.is_none(){return Ok(false)}
    }
    Ok(true)
}

fn clean_side_records(conn:&Connection, track:&str)->Result<bool> {
    // Refuse to silently transfer or discard stale/extra diagnostic records.
    for table in ["feature_track_state","feature_attempt_links","feature_decode_diagnostics","feature_decode_messages"] {
        if !table_exists(conn,table)? {continue}
        let key_test=if table=="feature_attempt_links" {""} else {" AND t.model_key=x.model_key"};
        let n:i64=conn.query_row(&format!("SELECT COUNT(*) FROM {table} x WHERE x.track_file=?1
            AND NOT EXISTS(SELECT 1 FROM feature_tracks t WHERE t.track_file=x.track_file AND t.model_id=x.model_id{key_test})"),
            [track],|r|r.get(0))?;
        if n!=0 {return Ok(false)}
    }
    if table_exists(conn,"feature_decode_diagnostics")? {
        let n:i64=conn.query_row("SELECT COUNT(*) FROM feature_decode_diagnostics d
            JOIN feature_tracks t ON t.track_file=d.track_file AND t.model_id=d.model_id AND t.model_key=d.model_key
            JOIN feature_track_state s ON s.track_file=t.track_file AND s.model_id=t.model_id AND s.model_key=t.model_key
            WHERE d.track_file=?1 AND (d.audio_sha256 IS NOT t.audio_sha256 OR d.file_size IS NOT s.file_size
            OR d.modified_ns IS NOT s.modified_ns OR d.status NOT IN ('clean','accepted'))",
            [track],|r|r.get(0))?;
        if n!=0 {return Ok(false)}
    }
    Ok(true)
}

fn occupied_keys(conn:&Connection)->Result<BTreeSet<String>> {
    let mut keys=BTreeSet::new();
    for table in ["feature_tracks","feature_track_state","feature_attempt_links",
        "feature_decode_diagnostics","feature_decode_messages"] {
        if !table_exists(conn,table)? {continue}
        let mut stmt=conn.prepare(&format!("SELECT DISTINCT track_file FROM {table}"))?;
        for key in stmt.query_map([],|r|r.get::<_,String>(0))? {keys.insert(key?);}
    }
    Ok(keys)
}

fn move_rows(conn:&Connection,run:i64,old:&str,new:&str,heads:&[Head],state:(i64,i64))->Result<()> {
    for h in heads {
        let previous=prior(conn,old,h)?.context("Producing attempt no longer matches relocation source")?;
        conn.execute("INSERT INTO feature_identity_reconciliations(run_id,producing_attempt_id,model_id,model_key,
            audio_sha256,from_track,to_track,file_size,from_modified_ns,to_modified_ns,previous_id)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![run,h.attempt,h.id,h.key,h.hash,old,new,state.0,h.modified,state.1,previous])?;
    }
    // Insert parents first, then dependents. Delete old dependents first.
    // Keep original analyzed_at, observed_at and producing_attempt_id.
    conn.execute("INSERT INTO feature_tracks(track_file,model_id,capability,audio_sha256,model_key,scores_f32_le,patches_analyzed,analyzed_at)
        SELECT ?2,model_id,capability,audio_sha256,model_key,scores_f32_le,patches_analyzed,analyzed_at
        FROM feature_tracks WHERE track_file=?1",params![old,new])?;
    conn.execute("INSERT INTO feature_track_state(track_file,model_id,file_size,modified_ns,model_key)
        SELECT ?2,model_id,?3,?4,model_key FROM feature_track_state WHERE track_file=?1",
        params![old,new,state.0,state.1])?;
    conn.execute("INSERT INTO feature_attempt_links(track_file,model_id,attempt_id)
        SELECT ?2,model_id,attempt_id FROM feature_attempt_links WHERE track_file=?1",params![old,new])?;
    conn.execute("INSERT INTO feature_decode_diagnostics(track_file,model_id,model_key,policy,status,warning_count,
        stderr_lines,audio_sha256,file_size,modified_ns,observed_at)
        SELECT ?2,model_id,model_key,policy,status,warning_count,stderr_lines,audio_sha256,?3,?4,observed_at
        FROM feature_decode_diagnostics WHERE track_file=?1",params![old,new,state.0,state.1])?;
    conn.execute("INSERT INTO feature_decode_messages(track_file,model_id,model_key,warning_messages_json,
        other_stderr_messages_json,warning_messages_omitted,other_stderr_messages_omitted)
        SELECT ?2,model_id,model_key,warning_messages_json,other_stderr_messages_json,
        warning_messages_omitted,other_stderr_messages_omitted FROM feature_decode_messages WHERE track_file=?1",
        params![old,new])?;
    for table in ["feature_decode_messages","feature_decode_diagnostics","feature_attempt_links","feature_track_state","feature_tracks"] {
        conn.execute(&format!("DELETE FROM {table} WHERE track_file=?1"),[old])?;
    }
    Ok(())
}

struct Candidate { key:String, state:(i64,i64), proof:SourceEvidence }

fn inner(conn:&Connection,root:&Path,tracks:&[String],requested:&BTreeMap<String,String>,
    run:Option<i64>,progress:&mut ScanProgress,admission:Option<&crate::semantic_admission::Admission>,
    current:impl Fn(&Connection,&str,(i64,i64))->Result<bool>)->Result<MoveReport> {
    let mut report=MoveReport::default();
    if conn.pragma_query_value(None,"user_version",|r|r.get::<_,i64>(0))?<3 {return Ok(report)}
    // Pre-provenance databases are not silently upgraded or accepted for reuse.
    if !crate::scan_history::has_history(conn)? {return Ok(report)}
    let root_real=fs::canonicalize(root).context("Cannot resolve reconciliation root")?;
    if tracks.is_empty() || !root_real.is_dir() {bail!("Reconciliation requires complete nonempty discovery")}
    let catalogue:BTreeSet<&str>=tracks.iter().map(String::as_str).collect();
    let old=load_heads(conn,None)?;
    let occupied=occupied_keys(conn)?;
    let mut absent:BTreeMap<String,Vec<String>>=BTreeMap::new();
    let mut sizes=BTreeSet::new();
    progress.event_phase("reconciling_tracks");
    for (key,heads) in &old {
        progress.check_cancel()?;
        if catalogue.contains(key.as_str()) || !missing_cleanup::confirmed_missing(&root_real,key)? {continue}
        if heads.iter().any(|h|h.size.is_none_or(|v|v<=0) || h.hash.len()!=64 || !h.hash.bytes().all(|b|b.is_ascii_hexdigit())) {
            report.protected.insert(key.clone());
            report.retained_unverified_tracks+=1;
        }
        // Count all absent hash owners, including ones whose provenance is
        // inadequate. They must not be used to resolve an ambiguous match.
        for h in heads {
            if h.hash.len()==64 && h.hash.bytes().all(|b|b.is_ascii_hexdigit()) {
                let owners=absent.entry(h.hash.to_ascii_lowercase()).or_default();
                if owners.last()!=Some(key) {owners.push(key.clone())}
                if let Some(size)=h.size.filter(|s|*s>0) {sizes.insert(size);}
            }
        }
    }
    if absent.is_empty() || sizes.is_empty() {return Ok(report)}
    missing_cleanup::verify_root(conn,&root_real)?;
    let mut candidates:BTreeMap<String,Vec<Candidate>>=BTreeMap::new();
    for (i,key) in tracks.iter().enumerate() {
        progress.check_cancel()?;
        progress.update(format_args!("RECONCILE: {i}/{} paths checked; {} hashed",tracks.len(),report.hashed_candidates),false,true);
        if occupied.contains(key) {continue}
        let path=library_discovery::checked_path(&root_real,key)?;
        let state=crate::batch::file_stat(&path)?;
        if !sizes.contains(&state.0) {continue}
        let proof=SourceEvidence::begin(&path,Some(state))?;
        report.hashed_candidates+=1;
        let hash=proof.sha256().to_owned();
        if absent.contains_key(&hash) {
            candidates.entry(hash).or_default().push(Candidate{key:key.clone(),state,proof});
        }
    }
    let mut matched_sources=Vec::new();
    for (hash,new) in candidates {
        progress.check_cancel()?;
        let owners=&absent[&hash];
        if owners.len()!=1 || new.len()!=1 {
            report.ambiguous_hash_groups+=1;
            report.protected.extend(owners.iter().cloned());
            continue;
        }
        let old_key=&owners[0];
        let candidate=new.into_iter().next().expect("unique candidate");
        let heads=&old[old_key];
        let exact:BTreeMap<String,String>=heads.iter().map(|h|(h.id.clone(),h.key.clone())).collect();
        let same=heads.iter().all(|h|h.hash==hash && h.size==Some(candidate.state.0)
            && h.modified==heads[0].modified);
        let mut valid=same && heads[0].modified.is_some() && clean_side_records(conn,old_key)?;
        let mut admitted=false;
        if valid {
            let stored=(candidate.state.0,heads[0].modified.unwrap());
            for h in heads {valid &= prior(conn,old_key,h)?.is_some();}
            if valid && exact==*requested{
                valid=current(conn,old_key,stored)?;
            }else if valid && exact.keys().eq(requested.keys()){
                admitted=if let Some(policy)=admission{
                    policy.evaluate_relocation(conn,old_key,stored,&candidate.key,candidate.state,&candidate.proof)?
                        ==crate::semantic_admission::Decision::Admitted
                }else{false};
                valid=admitted;
            }else{valid=false}
        }
        if !valid {
            report.protected.insert(old_key.clone());
            report.retained_unverified_tracks+=1;
            // Do not silently replace an unresolved older-profile relocation
            // by analysing its destination as a new independent identity.
            if admission.is_some() && exact!=*requested{
                report.withheld_admission_matches+=1;
                report.withheld_destinations.insert(candidate.key.clone());
            }
            continue;
        }
        if !missing_cleanup::confirmed_missing(&root_real,old_key)? {
            report.protected.insert(old_key.clone());
            report.retained_unverified_tracks+=1;
            continue;
        }
        library_discovery::checked_path(&root_real,&candidate.key)?;
        candidate.proof.verify_still_current(Some(candidate.state))?;
        if let Some(run_id)=run {
            move_rows(conn,run_id,old_key,&candidate.key,heads,candidate.state)?;
            report.moved_tracks+=1;
        }
        report.matched_tracks+=1;
        report.matched_feature_rows+=heads.len();
        report.planned.insert(candidate.key.clone(),candidate.state);
        if admitted{
            report.admitted_matches+=1;
            report.planned_admitted.insert(candidate.key.clone());
        }
        report.protected.insert(old_key.clone());
        progress.detail(format_args!("RECONCILE {old_key} -> {}",candidate.key));
        matched_sources.push((old_key.clone(),candidate));
    }
    // Recheck all proposed moves close to commit, not just when each move
    // was staged. No claim of an atomic filesystem snapshot.
    for (old_key,candidate) in &matched_sources {
        progress.check_cancel()?;
        if !missing_cleanup::confirmed_missing(&root_real,old_key)? {
            bail!("Old source reappeared during reconciliation");
        }
        library_discovery::checked_path(&root_real,&candidate.key)?;
        candidate.proof.verify_still_current(Some(candidate.state))?;
    }
    progress.check_cancel()?;
    if fs::canonicalize(root)?!=root_real {bail!("Music root changed during reconciliation")}
    Ok(report)
}

pub fn reconcile(conn:&mut Connection,root:&Path,tracks:&[String],requested:&BTreeMap<String,String>,
    run:Option<i64>,progress:&mut ScanProgress,admission:Option<&crate::semantic_admission::Admission>,
    current:impl Fn(&Connection,&str,(i64,i64))->Result<bool>)->Result<MoveReport> {
    let tx=conn.transaction_with_behavior(if run.is_some(){TransactionBehavior::Immediate}else{TransactionBehavior::Deferred})?;
    let report=inner(&tx,root,tracks,requested,run,progress,admission,current)?;
    progress.check_cancel()?;
    if run.is_some(){tx.commit()?}else{tx.rollback()?}
    progress.message(format_args!("RECONCILE: {} exact matches ({} feature rows); {} moved; {} ambiguous groups; {} candidate files hashed",
        report.matched_tracks,report.matched_feature_rows,report.moved_tracks,report.ambiguous_hash_groups,report.hashed_candidates));
    Ok(report)
}
