//! Planned improvements are not installed fixes. This report is a conservative
//! read-only cohort planner, not a retry manifest or permission to write.
use anyhow::{bail, Context, Result};
use rusqlite::{Connection,OpenFlags};
use serde::Serialize;
use std::{collections::{BTreeMap,BTreeSet},path::Path};

#[derive(Clone,Copy,Serialize)]
struct Rule {
    id:&'static str,
    diagnostic_code:&'static str,
    scope:&'static str,
    available:bool,
}
const RULES:[Rule;3]=[
    Rule{id:"container-recovery-v1",diagnostic_code:"decoder.open_failed",scope:"latest_failed_attempt",available:false},
    Rule{id:"native-streaming-v1",diagnostic_code:"native.patch_limit_exceeded",scope:"latest_failed_attempt",available:false},
    Rule{id:"packet-recovery-v1",diagnostic_code:"decoder.invalid_packet",scope:"current_warned_feature",available:false},
];

#[derive(Serialize)]
struct Cohort {
    rule:Rule,
    potential_tracks:usize,
    #[serde(skip_serializing_if="Option::is_none")]
    track_keys:Option<Vec<String>>,
}
#[derive(Serialize)]
pub struct Plan {
    contract_version:u32,
    requested_models:Vec<String>,
    history_available:bool,
    automatic_reanalysis:bool,
    executable_improvements:usize,
    cohorts:Vec<Cohort>,
}

fn table(conn:&Connection,name:&str)->Result<bool>{
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",[name],|r|r.get(0))?)
}

fn models(value:&str)->Result<Vec<String>>{
    let ids:Vec<String>=value.split(',').map(|s|s.trim().to_owned()).collect();
    if ids.is_empty() || ids.iter().any(|id|id.is_empty()) || ids.iter().collect::<BTreeSet<_>>().len()!=ids.len(){
        bail!("Specify distinct nonempty model IDs");
    }
    Ok(ids)
}

pub fn inspect(path:&Path, selected:&str,include_tracks:bool)->Result<Plan>{
    let mut conn=Connection::open_with_flags(path,OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(||format!("Cannot open feature sidecar read-only: {}",path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    let tx=conn.transaction()?;
    let plan=inspect_connection(&tx,models(selected)?,include_tracks)?;
    tx.commit()?;
    Ok(plan)
}

fn inspect_connection(conn:&Connection,ids:Vec<String>,include_tracks:bool)->Result<Plan>{
    if !crate::storage::readable_feature_schema(conn.pragma_query_value(None,"user_version",|r|r.get::<_,i64>(0))?) || !table(conn,"feature_tracks")? {
        bail!("Improvement report requires feature schema v3 or v4");
    }
    let wanted:BTreeSet<&str>=ids.iter().map(String::as_str).collect();
    let mut current:BTreeMap<String,BTreeSet<String>>=BTreeMap::new();
    let mut stmt=conn.prepare("SELECT track_file,model_id FROM feature_tracks")?;
    let mut rows=stmt.query([])?;
    while let Some(row)=rows.next()? {
        let id:String=row.get(1)?;
        if wanted.contains(id.as_str()) { current.entry(row.get(0)?).or_default().insert(id); }
    }
    drop(rows); drop(stmt);
    let mut candidates:BTreeMap<&str,BTreeSet<String>>=RULES.iter().map(|r|(r.id,BTreeSet::new())).collect();
    // Current evidence must match exact stored head, source hash and stat.
    // Require complete requested heads with matching source identity, not merely
    // an old warning for an overwritten head or incomplete observation.
    if table(conn,"feature_decode_diagnostics")? && table(conn,"feature_decode_messages")? && table(conn,"feature_track_state")? {
        let mut stmt=conn.prepare(
            "SELECT t.track_file,t.model_id,t.audio_sha256,s.file_size,s.modified_ns,
                    d.warning_count,d.stderr_lines,m.warning_messages_json,m.warning_messages_omitted
             FROM feature_tracks t JOIN feature_track_state s ON s.track_file=t.track_file AND s.model_id=t.model_id AND s.model_key=t.model_key
             JOIN feature_decode_diagnostics d ON d.track_file=t.track_file AND d.model_id=t.model_id AND d.model_key=t.model_key
             AND d.audio_sha256=t.audio_sha256 AND d.file_size=s.file_size AND d.modified_ns=s.modified_ns
             JOIN feature_decode_messages m ON m.track_file=d.track_file AND m.model_id=d.model_id AND m.model_key=d.model_key
             WHERE d.status IN ('accepted','clean')")?;
        let mut rows=stmt.query([])?;
        type Evidence=(String,i64,i64,bool);
        let mut evidence:BTreeMap<String,BTreeMap<String,Evidence>>=BTreeMap::new();
        while let Some(row)=rows.next()?{
            let id:String=row.get(1)?;
            if !wanted.contains(id.as_str()) {continue;}
            let messages:String=row.get(7)?;
            let codes=crate::diagnostic_inventory::database_observation_codes(row.get(5)?,row.get(6)?,Some(&messages),Some(row.get(8)?));
            if codes.contains("diagnostic.capture_inconsistent"){continue;}
            evidence.entry(row.get(0)?).or_default().insert(id,(row.get(2)?,row.get(3)?,row.get(4)?,codes.contains("decoder.invalid_packet")));
        }
        for (track,heads) in evidence {
            if heads.len()!=ids.len(){continue;}
            let Some(first)=heads.values().next() else {continue;};
            if heads.values().all(|v|v.0==first.0 && v.1==first.1 && v.2==first.2)
                && heads.values().any(|v|v.3) {
                candidates.get_mut("packet-recovery-v1").unwrap().insert(track);
            }
        }
    }
    let history=table(conn,"analysis_attempts")? && table(conn,"analysis_runs")?;
    if history {
        let mut stmt=conn.prepare(
            "SELECT a.track_file,a.outcome,a.file_size,a.modified_ns,a.error_message,r.model_keys_json,r.settings_json
             FROM analysis_attempts a JOIN analysis_runs r USING(run_id)
             ORDER BY a.track_file,a.attempt_id DESC")?;
        let mut rows=stmt.query([])?;
        let mut track=String::new();
        let mut observed=BTreeSet::<String>::new();
        // A more recent observation for ANY requested head makes the older
        // full-cohort failure ambiguous; fail closed rather than retry it.
        while let Some(row)=rows.next()? {
            let key:String=row.get(0)?;
            if key!=track {track=key;observed.clear();}
            let keys:BTreeMap<String,String>=serde_json::from_str(&row.get::<_,String>(5)?)?;
            let covered: BTreeSet<String>=keys.keys().filter(|id|wanted.contains(id.as_str())).cloned().collect();
            if covered.is_empty(){continue;}
            let first=observed.is_empty();
            observed.extend(covered.iter().cloned());
            if !first || covered.len()!=ids.len() || current.contains_key(&track){continue;}
            let outcome:String=row.get(1)?;
            let size:Option<i64>=row.get(2)?;
            let modified:Option<i64>=row.get(3)?;
            if outcome!="analysis_failed" || size.is_none() || modified.is_none(){continue;}
            let error:Option<String>=row.get(4)?;
            let code=crate::diagnostic_inventory::failure_code(&outcome,error.as_deref());
            let settings:serde_json::Value=serde_json::from_str(&row.get::<_,String>(6)?)?;
            let applied=settings["analysis_recipe"]["enabled_improvements"].as_array();
            for rule in RULES.iter().filter(|r|r.scope=="latest_failed_attempt" && r.diagnostic_code==code){
                if applied.is_some_and(|a|a.iter().any(|v|v.as_str()==Some(rule.id))){continue;}
                candidates.get_mut(rule.id).unwrap().insert(track.clone());
            }
        }
    }
    let cohorts=RULES.iter().map(|rule|{
        let keys=candidates.remove(rule.id).unwrap();
        Cohort{rule:*rule,potential_tracks:keys.len(),track_keys:include_tracks.then(||keys.into_iter().collect())}
    }).collect();
    Ok(Plan{contract_version:1,requested_models:ids,history_available:history,
        automatic_reanalysis:false,executable_improvements:0,cohorts})
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn report_excludes_superseded_partial_unknown_and_already_attempted_failures(){
        let conn=Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA user_version=3;
            CREATE TABLE feature_tracks(track_file TEXT,model_id TEXT);
            CREATE TABLE analysis_runs(run_id INTEGER,model_keys_json TEXT,settings_json TEXT);
            CREATE TABLE analysis_attempts(attempt_id INTEGER,run_id INTEGER,track_file TEXT,outcome TEXT,file_size INTEGER,modified_ns INTEGER,error_message TEXT);
            INSERT INTO analysis_runs VALUES(1,'{\"genre\":\"g\",\"moodtheme\":\"m\"}','{}'),(2,'{\"genre\":\"g\"}','{}'),
                (3,'{\"genre\":\"g\",\"moodtheme\":\"m\"}','{\"analysis_recipe\":{\"enabled_improvements\":[\"native-streaming-v1\"]}}');
            INSERT INTO feature_tracks VALUES('recovered','genre');").unwrap();
        let error="Native response failed: Essentia C++ frontend error: song exceeds native IPC patch cap; specify a smaller explicit max-patches";
        for (i,key,run,outcome,size) in [
            (1,"eligible",1,"analysis_failed",Some(100)),
            (2,"superseded",1,"analysis_failed",Some(100)),
            (3,"superseded",1,"success",Some(100)),
            (4,"partial",1,"analysis_failed",Some(100)),
            (5,"partial",2,"analysis_failed",Some(100)),
            (6,"unknown",1,"analysis_failed",None),
            (7,"recovered",1,"analysis_failed",Some(100)),
            (8,"applied",3,"analysis_failed",Some(100)),
        ] {
            conn.execute("INSERT INTO analysis_attempts VALUES(?1,?2,?3,?4,?5,1,?6)",
                rusqlite::params![i,run,key,outcome,size,error]).unwrap();
        }
        let plan=inspect_connection(&conn,models("genre,moodtheme").unwrap(),true).unwrap();
        let cohort=plan.cohorts.iter().find(|c|c.rule.id=="native-streaming-v1").unwrap();
        assert_eq!(cohort.potential_tracks,1);
        assert_eq!(cohort.track_keys.as_ref().unwrap(),&vec!["eligible".to_owned()]);
        assert_eq!(plan.executable_improvements,0);
        assert!(!plan.automatic_reanalysis);
    }
}
