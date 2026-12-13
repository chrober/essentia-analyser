//! Diagnostic improvement registry and conservative explicit retry selection.
//! Availability means an experimental implementation exists, not approval of
//! its output or automatic authorization to write mixed profiles.
use anyhow::{bail, Context, Result};
use rusqlite::{Connection,OpenFlags};
use serde::Serialize;
use std::{collections::{BTreeMap,BTreeSet},path::{Path,PathBuf}};
use crate::essentia_worker::{BackendChoice,guarded_policy};
use serde_json::Value;

#[derive(Clone,Copy,Serialize)]
pub(crate) struct Rule {
    pub(crate) id:&'static str,
    diagnostic_code:&'static str,
    scope:&'static str,
    available:bool,
}
const RULES:[Rule;3]=[
    Rule{id:"container-recovery-v1",diagnostic_code:"decoder.open_failed",scope:"latest_failed_attempt",available:true},
    Rule{id:"native-streaming-v1",diagnostic_code:"native.patch_limit_exceeded",scope:"latest_failed_attempt",available:true},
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
    requires_explicit_mode_and_source_check:bool,
    executable_improvements:usize,
    cohorts:Vec<Cohort>,
}

/// Both streaming protocols solve the old buffered patch limit. A completed
/// attempt with either mode consumes that benefit for the same source stat.
fn applied(rule:Rule,settings:&Value)->bool{
    let ids:&[&str]=match rule.id{
        "native-streaming-v1"=>&["native-streaming-v1","native-patch-streaming-v1","native-pcm-streaming-v1"],
        "container-recovery-v1"=>&["container-recovery-v1"],
        _=>&["packet-recovery-v1"],
    };
    let recipe=settings["analysis_recipe"]["enabled_improvements"].as_array();
    if recipe.is_some_and(|a|a.iter().any(|v|v.as_str().is_some_and(|id|ids.contains(&id)))){return true}
    let pre=settings["preprocessing_version"].as_str().unwrap_or("");
    match rule.id{
        "native-streaming-v1"=>pre.ends_with("-patch-stream-v1-unvalidated")||pre.ends_with("-pcm-stream-v1-unvalidated"),
        "container-recovery-v1"=>pre==crate::essentia_worker::RECOVERY_PREPROCESSING,
        _=>false,
    }
}

/// Select the benefit from the explicitly requested backend, never from a
/// diagnostic alone. One mode per run, same guard policy as the failed input.
pub(crate) fn enabled_rule(backend:&BackendChoice)->Result<Rule>{
    let id=if backend.recovery_enabled(){"container-recovery-v1"}
        else if backend.patch_streaming()||backend.pcm_streaming(){"native-streaming-v1"}
        else{bail!("--reanalyse improved requires --container-recovery, --native-patch-streaming or --native-pcm-streaming")};
    if guarded_policy(backend.preprocessing()).is_none(){bail!("Improvement retry requires explicit guarded native decoding")}
    Ok(*RULES.iter().find(|r|r.id==id&&r.available).expect("enabled rule"))
}

pub(crate) struct RetrySelection{
    pub rule:Rule,
    root:PathBuf,
    library_root:Option<String>,
    decoder_policy:&'static str,
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) struct RetryEvidence{
    pub attempt_id:i64,
    pub state:(i64,i64),
}

impl RetrySelection{
    pub fn new(backend:&BackendChoice,root:&Path,library_root:Option<&str>)->Result<Self>{
        let rule=enabled_rule(backend)?;
        let root=std::fs::canonicalize(root).context("Cannot resolve improvement source root")?;
        if !root.is_dir(){bail!("Improvement source root must be a directory")}
        Ok(Self{rule,root,library_root:library_root.map(str::to_owned),
            decoder_policy:guarded_policy(backend.preprocessing()).expect("guarded").name()})
    }

    fn same_root(&self,settings:&Value)->bool{
        settings["library_root"].as_str()==self.library_root.as_deref()
            && settings["source_root"].as_str().and_then(|s|std::fs::canonicalize(s).ok())
                .is_some_and(|p|p==self.root)
    }

    /// The original failure has only a stat, not a verified source digest.
    /// Require the latest relevant failure to match every selected head and
    /// the recorded mapping. Never replace any active result in this mode.
    /// A later completed attempt of the same benefit at the same stat
    /// consumes the retry, even if a subsequent ordinary retry failed again.
    pub fn evidence(&self,conn:&Connection,track:&str,ids:&[&str])->Result<Option<RetryEvidence>>{
        if !crate::scan_history::has_history(conn)?{return Ok(None)}
        let active:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM feature_tracks WHERE track_file=?1)",[track],|r|r.get(0))?;
        if active{return Ok(None)}
        let mut stmt=conn.prepare_cached("SELECT a.attempt_id,a.outcome,a.file_size,a.modified_ns,a.error_message,
            r.model_keys_json,r.settings_json FROM analysis_attempts a JOIN analysis_runs r USING(run_id)
            WHERE a.track_file=?1 ORDER BY a.attempt_id DESC")?;
        let mut rows=stmt.query([track])?;
        let mut latest:Option<RetryEvidence>=None;
        while let Some(row)=rows.next()?{
            let keys:BTreeMap<String,String>=serde_json::from_str(&row.get::<_,String>(5)?)?;
            if !ids.iter().any(|id|keys.contains_key(*id)){continue}
            let settings:Value=serde_json::from_str(&row.get::<_,String>(6)?)?;
            let state=row.get::<_,Option<i64>>(2)?.zip(row.get::<_,Option<i64>>(3)?);
            if let Some(first)=latest{
                if state==Some(first.state)&&applied(self.rule,&settings){return Ok(None)}
                continue
            }
            if !ids.iter().all(|id|keys.contains_key(*id)){return Ok(None)}
            let outcome:String=row.get(1)?;
            let error:Option<String>=row.get(4)?;
            let Some(state)=state.filter(|s|s.0>0&&s.1>=0) else{return Ok(None)};
            let pre=settings["preprocessing_version"].as_str().unwrap_or("");
            if outcome!="analysis_failed"
                ||crate::diagnostic_inventory::failure_code(&outcome,error.as_deref())!=self.rule.diagnostic_code
                ||applied(self.rule,&settings)
                ||guarded_policy(pre).map(|p|p.name())!=Some(self.decoder_policy)
                ||settings["decoder_warning_policy"].as_str()!=Some(self.decoder_policy)
                ||!self.same_root(&settings){
                return Ok(None)
            }
            latest=Some(RetryEvidence{attempt_id:row.get(0)?,state});
        }
        Ok(latest)
    }

    /// Check mapped paths too, not only filesystem discovery. No descendant
    /// symlink or reparse traversal, and no changing root alias.
    pub fn checked_source(&self,path:&Path,configured_root:&Path)->Result<PathBuf>{
        if std::fs::canonicalize(configured_root)?!=self.root{bail!("Improvement source root changed")}
        let relative=path.strip_prefix(configured_root).context("Improvement source is outside configured root")?;
        let parts=relative.components().map(|p|match p{
            std::path::Component::Normal(s)=>s.to_str().context("Non-UTF8 improvement source"),
            _=>bail!("Unsafe improvement source component"),
        }).collect::<Result<Vec<_>>>()?;
        crate::library_discovery::checked_path(&self.root,&parts.join("/"))
    }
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
    let mut current:BTreeSet<String>=BTreeSet::new();
    let mut stmt=conn.prepare("SELECT DISTINCT track_file FROM feature_tracks")?;
    let mut rows=stmt.query([])?;
    while let Some(row)=rows.next()? {
        current.insert(row.get(0)?);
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
        let mut latest_candidates:BTreeMap<&str,(i64,i64)>=BTreeMap::new();
        // A more recent observation for ANY requested head makes the older
        // full-cohort failure ambiguous; fail closed rather than retry it.
        while let Some(row)=rows.next()? {
            let key:String=row.get(0)?;
            if key!=track {track=key;observed.clear();latest_candidates.clear();}
            let keys:BTreeMap<String,String>=serde_json::from_str(&row.get::<_,String>(5)?)?;
            let covered: BTreeSet<String>=keys.keys().filter(|id|wanted.contains(id.as_str())).cloned().collect();
            if covered.is_empty(){continue;}
            let first=observed.is_empty();
            observed.extend(covered.iter().cloned());
            let state=row.get::<_,Option<i64>>(2)?.zip(row.get::<_,Option<i64>>(3)?);
            let settings:Value=serde_json::from_str(&row.get::<_,String>(6)?)?;
            if !first {
                for rule in RULES.iter().filter(|r|r.scope=="latest_failed_attempt"){
                    if state.is_some()&&state==latest_candidates.get(rule.id).copied()&&applied(*rule,&settings){
                        candidates.get_mut(rule.id).unwrap().remove(&track);
                        latest_candidates.remove(rule.id);
                    }
                }
                continue;
            }
            if covered.len()!=ids.len() || current.contains(&track){continue;}
            let outcome:String=row.get(1)?;
            let Some(state)=state.filter(|s|s.0>0&&s.1>=0) else{continue};
            if outcome!="analysis_failed"{continue;}
            let error:Option<String>=row.get(4)?;
            let code=crate::diagnostic_inventory::failure_code(&outcome,error.as_deref());
            for rule in RULES.iter().filter(|r|r.scope=="latest_failed_attempt" && r.diagnostic_code==code){
                if applied(*rule,&settings){continue;}
                candidates.get_mut(rule.id).unwrap().insert(track.clone());
                latest_candidates.insert(rule.id,state);
            }
        }
    }
    let cohorts=RULES.iter().map(|rule|{
        let keys=candidates.remove(rule.id).unwrap();
        Cohort{rule:*rule,potential_tracks:keys.len(),track_keys:include_tracks.then(||keys.into_iter().collect())}
    }).collect();
    Ok(Plan{contract_version:2,requested_models:ids,history_available:history,
        automatic_reanalysis:false,requires_explicit_mode_and_source_check:true,
        executable_improvements:RULES.iter().filter(|r|r.available).count(),cohorts})
}

#[cfg(test)]
mod tests{
    use super::*;
    const CAP:&str="Native response failed: Essentia C++ frontend error: song exceeds native IPC patch cap; specify a smaller explicit max-patches";
    const OPEN:&str="Native response failed: Essentia C++ frontend error: AudioLoader: Could not open file fixture";
    fn backend(mode:&str)->BackendChoice{
        BackendChoice::Essentia{executable:PathBuf::from("fixture"),worker_sha256:"a".repeat(64),deployment_sha256:None,
            timeout_seconds:900,decoder_policy:Some(crate::essentia_worker::DecoderPolicy::Accept),
            container_recovery:mode=="recovery",patch_streaming:mode=="patch",pcm_streaming:mode=="pcm"}
    }
    fn run(conn:&Connection,root:&Path,keys:&str,backend:&BackendChoice,improvements:&[&str])->i64{
        let settings=serde_json::json!({"source_root":root,"library_root":null,
            "preprocessing_version":backend.preprocessing(),"decoder_warning_policy":"accept",
            "analysis_recipe":{"enabled_improvements":improvements}});
        conn.execute("INSERT INTO analysis_runs(analyser_version,settings_json,model_keys_json) VALUES('fixture',?1,?2)",
            rusqlite::params![settings.to_string(),keys]).unwrap();
        conn.last_insert_rowid()
    }
    fn failure(conn:&Connection,run:i64,key:&str,state:Option<(i64,i64)>,error:&str)->i64{
        crate::scan_history::record(conn,run,key,state,"analysis_failed",None,Some(&anyhow::anyhow!("{}",error))).unwrap()
    }
    #[test]
    fn exact_benefit_selection_rejects_stale_superseded_and_already_attempted_evidence(){
        let temp=tempfile::tempdir().unwrap();
        let other=tempfile::tempdir().unwrap();
        let root=temp.path();
        let db=crate::storage::open_scan_db(Path::new(":memory:")).unwrap();
        let keys=r#"{"genre":"g","moodtheme":"m"}"#;
        let old=run(&db,root,keys,&backend("buffered"),&[]);
        let partial=run(&db,root,r#"{"genre":"g"}"#,&backend("buffered"),&[]);
        let wrong=run(&db,other.path(),keys,&backend("buffered"),&[]);
        let patched=run(&db,root,keys,&backend("patch"),&["native-patch-streaming-v1"]);
        let recovered=run(&db,root,keys,&backend("recovery"),&["container-recovery-v1"]);
        let state=Some((100,42));
        let id=failure(&db,old,"long",state,CAP);
        failure(&db,old,"container",state,OPEN);
        failure(&db,old,"unknown",None,CAP);
        failure(&db,wrong,"wrong_root",state,CAP);
        failure(&db,old,"transport",state,"Native response failed");
        failure(&db,old,"partial",state,CAP);
        failure(&db,partial,"partial",state,CAP);
        failure(&db,old,"repeat",state,CAP);
        failure(&db,patched,"repeat",state,CAP);
        failure(&db,old,"repeat",state,CAP);
        failure(&db,recovered,"repeat_recovery",state,OPEN);
        failure(&db,old,"repeat_recovery",state,OPEN);
        failure(&db,patched,"changed",Some((99,41)),CAP);
        failure(&db,old,"changed",state,CAP);
        failure(&db,old,"superseded",state,CAP);
        crate::scan_history::record(&db,old,"superseded",state,"success",None,None).unwrap();
        let ids=["genre","moodtheme"];
        let pcm=RetrySelection::new(&backend("pcm"),root,None).unwrap();
        assert_eq!(pcm.evidence(&db,"long",&ids).unwrap(),Some(RetryEvidence{attempt_id:id,state:state.unwrap()}));
        assert!(pcm.evidence(&db,"changed",&ids).unwrap().is_some());
        for key in ["container","unknown","wrong_root","transport","partial","repeat","superseded","new"]{
            assert_eq!(pcm.evidence(&db,key,&ids).unwrap(),None,"{key}");
        }
        let recover=RetrySelection::new(&backend("recovery"),root,None).unwrap();
        assert!(recover.evidence(&db,"container",&ids).unwrap().is_some());
        assert_eq!(recover.evidence(&db,"repeat_recovery",&ids).unwrap(),None);
        assert_eq!(recover.evidence(&db,"long",&ids).unwrap(),None);
        assert!(RetrySelection::new(&backend("buffered"),root,None).is_err());
        assert!(RetrySelection::new(&BackendChoice::Rust,root,None).is_err());
        // Packet recovery remains report-only.
        assert!(!RULES.iter().find(|r|r.id=="packet-recovery-v1").unwrap().available);
    }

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
            (9,"already_retried",3,"analysis_failed",Some(100)),
            (10,"already_retried",1,"analysis_failed",Some(100)),
        ] {
            conn.execute("INSERT INTO analysis_attempts VALUES(?1,?2,?3,?4,?5,1,?6)",
                rusqlite::params![i,run,key,outcome,size,error]).unwrap();
        }
        let plan=inspect_connection(&conn,models("genre,moodtheme").unwrap(),true).unwrap();
        let cohort=plan.cohorts.iter().find(|c|c.rule.id=="native-streaming-v1").unwrap();
        assert_eq!(cohort.potential_tracks,1);
        assert_eq!(cohort.track_keys.as_ref().unwrap(),&vec!["eligible".to_owned()]);
        assert_eq!(plan.executable_improvements,2);
        assert!(!plan.automatic_reanalysis);
    }
}
