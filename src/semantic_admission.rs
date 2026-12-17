//! Explicit pinned, directional reuse policy. Exact producing keys are never
//! rewritten. Unknown keys fail the gate; known but unqualified tracks are
//! withheld rather than silently replaced or reported as current.
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::{collections::{BTreeMap,BTreeSet}, fs::File, io::Read, path::Path, time::Instant};
use crate::{profile_identity::{Recipe,PIPELINE_REVISION},source_guard::{SourceEvidence,SourceReadMetrics}};

const MAX_POLICY_BYTES:u64=4*1024*1024;
const MAX_BUNDLE_BYTES:u64=32*1024*1024;
const MAX_POLICIES:usize=16;
const HEADS:[(&str,&str,usize);2]=[("genre","genre",87),("moodtheme","mood_theme",56)];
const WORKER:&str="essentia_cpp_worker_binary_sha256";
const DEPLOYMENT:&str="essentia_cpp_native_deployment_manifest_sha256";
const PREFIX:&str="experimental-essentia-cpp-dsp-v1-decoder-guard-";

fn hash(bytes:&[u8])->String {format!("{:x}",Sha256::digest(bytes))}
fn digest<T:Serialize>(v:&T)->Result<String>{Ok(hash(&serde_json::to_vec(v)?))}
fn valid_hash(s:&str)->bool{s.len()==64&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))}
fn exact_heads<T>(m:&BTreeMap<String,T>)->bool{m.len()==2&&HEADS.iter().all(|(id,_,_)|m.contains_key(*id))}

#[derive(Debug,Clone,PartialEq,Eq,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    executable_sha256:String, recipe_key:String, keys:BTreeMap<String,String>,
    label_order:BTreeMap<String,Vec<String>>, threads:usize, improvements:Vec<String>,
    decoder_policy:String, os:String, arch:String,
}
#[derive(Debug,Clone,PartialEq,Eq,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Model {
    embedding:String,classifier:String,hashes:BTreeMap<String,String>,
    preprocessing:String,aggregation:String,labels:Vec<String>,validated:bool,
}
impl Model {
    fn key(&self)->Result<String>{
        crate::storage::model_key_for(&self.embedding,&self.classifier,&self.hashes,
            &self.preprocessing,&self.aggregation,&self.labels,self.validated)
    }
    fn invariant(&self)->Self{
        let mut m=self.clone();m.hashes.remove(WORKER);m.hashes.remove(DEPLOYMENT);
        m.preprocessing.clear();m
    }
}
#[derive(Debug,Clone,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Historical {
    schema:String,source_commit:String,library_sha256:String,executable_sha256:String,
    run_settings_sha256:Vec<String>,
}

#[derive(Debug,Clone,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Side{
    sha256:String,identity:Identity,profiles:BTreeMap<String,Model>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    historical:Option<Historical>,
}
impl Side {
    fn validate(&self)->Result<u8>{
        let i=&self.identity;
        if !valid_hash(&self.sha256)||!valid_hash(&i.executable_sha256)||!valid_hash(&i.recipe_key)
            ||!exact_heads(&i.keys)||!exact_heads(&i.label_order)||!exact_heads(&self.profiles)
            ||i.threads==0||!matches!(i.decoder_policy.as_str(),"accept"|"reject")
            ||!matches!(i.os.as_str(),"windows"|"linux"|"macos")
            ||!matches!(i.arch.as_str(),"x86_64"|"aarch64"){bail!("Invalid reviewed side identity")}
        if digest(&(1,PIPELINE_REVISION,&i.keys,&i.label_order,i.threads,&i.improvements))?!=i.recipe_key{
            bail!("Reviewed recipe digest mismatch")
        }
        let prefix=format!("{PREFIX}{}-",i.decoder_policy);
        let mut rank=None;
        for (id,_,dims) in HEADS {
            let m=&self.profiles[id];
            let mut labels=i.label_order[id].clone();labels.sort();
            if m.labels.len()!=dims||m.labels!=labels||!m.labels.windows(2).all(|p|p[0]<p[1])
                ||!m.hashes.values().all(|v|valid_hash(v))
                ||!m.hashes.contains_key(&m.embedding)||!m.hashes.contains_key(&m.classifier)
                ||!m.hashes.contains_key(WORKER)||!m.hashes.contains_key(DEPLOYMENT)
                ||m.key()?!=i.keys[id]{bail!("Invalid reviewed model identity")}
            let mode=m.preprocessing.strip_prefix(&prefix).context("Unknown guarded preprocessing")?;
            let (r,improvements)=match mode{
                "v1-unvalidated"=>(0,vec![]),
                "patch-stream-v1-unvalidated"=>(1,vec!["native-patch-streaming-v1"]),
                "pcm-stream-v1-unvalidated"=>(2,vec!["native-pcm-streaming-v1"]),
                _=>bail!("Unsupported reviewed pipeline"),
            };
            if i.improvements!=improvements||rank.is_some_and(|v|v!=r){bail!("Mixed or mismatched reviewed pipeline")}
            rank=Some(r);
        }
        // Both heads must refer to the same native frontend.
        if self.profiles["genre"].hashes[WORKER]!=self.profiles["moodtheme"].hashes[WORKER]
            ||self.profiles["genre"].hashes[DEPLOYMENT]!=self.profiles["moodtheme"].hashes[DEPLOYMENT]{
            bail!("Mixed reviewed native frontend")
        }
        let rank=rank.expect("two validated heads");
        if let Some(h)=&self.historical{
            if rank!=0||h.schema!="essentia-historical-recipe-evidence-v1"
                ||h.source_commit.len()!=40||!h.source_commit.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))
                ||!valid_hash(&h.library_sha256)||h.executable_sha256!=i.executable_sha256
                ||h.run_settings_sha256.is_empty()||h.run_settings_sha256.len()>64
                ||!h.run_settings_sha256.iter().all(|v|valid_hash(v))
                ||!h.run_settings_sha256.windows(2).all(|p|p[0]<p[1])
                ||self.profiles.values().any(|m|m.validated||m.aggregation!="arithmetic_mean_of_per_patch_sigmoid_scores"){
                bail!("Invalid reviewed historical buffered recipe evidence")
            }
        }
        Ok(rank)
    }

    fn matches_run(&self,exe:&str,keys_json:&str,settings_json:&str)->Result<bool>{
        let i=&self.identity;
        let keys:BTreeMap<String,String>=serde_json::from_str(keys_json)?;
        let s:serde_json::Value=serde_json::from_str(settings_json)?;
        let recipe=&s["analysis_recipe"];
        let profile=&self.profiles["genre"];
        let common=exe==i.executable_sha256&&keys==i.keys
            &&s["threads"]==i.threads&&s["decoder_warning_policy"]==i.decoder_policy
            &&s["preprocessing_version"]==profile.preprocessing
            &&s["native_worker_sha256"]==profile.hashes[WORKER]
            &&s["native_deployment_sha256"]==profile.hashes[DEPLOYMENT]
            &&s["os"]==i.os&&s["arch"]==i.arch;
        if !common{return Ok(false)}
        if let Some(h)=&self.historical{
            if s.as_object().is_none_or(|v|v.contains_key("analysis_recipe"))
                ||!h.run_settings_sha256.contains(&hash(settings_json.as_bytes())){
                return Ok(false)
            }
            let Some(entries)=s["model_profiles"].as_array() else{return Ok(false)};
            if entries.len()!=HEADS.len(){return Ok(false)}
            for (id,_,_) in HEADS{
                let Some(p)=entries.iter().find(|p|p["model_id"]==id) else{return Ok(false)};
                let m=&self.profiles[id];
                if p["model_key"]!=i.keys[id]||p["labels"]!=serde_json::to_value(&i.label_order[id])?
                    ||p["embedding_model"]!=m.embedding||p["classification_model"]!=m.classifier
                    ||p["models_sha256"]!=serde_json::to_value(&m.hashes)?
                    ||p["aggregation"]!=m.aggregation||p["output_type"]!="sigmoid"{
                    return Ok(false)
                }
            }
            return Ok(true)
        }
        Ok(recipe["recipe_version"]==1&&recipe["pipeline_revision"]==PIPELINE_REVISION
            &&recipe["recipe_key"]==i.recipe_key
            &&recipe["exact_model_keys"]==serde_json::to_value(&i.keys)?
            &&recipe["inference_label_order"]==serde_json::to_value(&i.label_order)?
            &&recipe["effective_threads"]==i.threads&&recipe["enabled_improvements"]==serde_json::to_value(&i.improvements)?)
    }
}

#[derive(Debug,Clone,Copy,PartialEq,Eq,Deserialize,Serialize)]
#[serde(rename_all="kebab-case")]
enum Scope{ObservedContentOnly,#[serde(rename="ordinary-clean-2048")]OrdinaryClean2048}
#[derive(Debug,Clone,PartialEq,Eq,PartialOrd,Ord,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Member{
    audio_sha256:String,file_size:i64,patches:i64,diagnostic_sha256:String,diagnostic_class:String,
}
#[derive(Debug,Clone,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct Policy{
    schema:String,direction:String,review_sha256:String,evidence_sha256:String,
    source:Side,target:Side,scopes:BTreeMap<String,Scope>,observed_content:Vec<Member>,
}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddedPolicy{sha256:String,json:String}

#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyBundle{schema:String,policies:Vec<EmbeddedPolicy>}

#[derive(Debug)]
struct SingleAdmission{policy:Policy,policy_sha256:String}

#[derive(Debug)]
pub struct Admission{
    policies:Vec<SingleAdmission>,
    pub policy_sha256:String,
}
/// Cumulative coordinator timings, measured only with an admission policy.
#[derive(Debug,Default,Serialize)]
pub(crate) struct AdmissionPerformance{
    pub initial_validation_seconds:f64,
    pub source_selection_seconds:f64,
    pub setup_and_maintenance_seconds:f64,
    pub path_resolution_seconds:f64,
    pub source_stat_seconds:f64,
    pub initial_stat_calls:usize,
    pub initial_stat_reused:usize,
    pub initial_path_component_checks:usize,
    pub admission_path_validation_seconds:f64,
    pub admission_path_component_checks:usize,
    pub evaluated_tracks:usize,
    /// Evaluation wall time excluding the source verification callbacks.
    /// Includes SQLite, JSON/feature validation and policy matching.
    pub stored_evidence_seconds:f64,
    pub source_verification_seconds:f64,
    /// Logical reads, which may be served from a filesystem cache.
    pub source_read_seconds:f64,
    pub source_sha256_seconds:f64,
    /// Remaining source-guard time (including open/stat/path checks).
    pub source_guard_overhead_seconds:f64,
    pub source_guard_operations:crate::source_guard::SourceFsMetrics,
    /// Successful full reads, including rejected hashes and repeat reads
    /// for distinct independently reviewed policies.
    pub source_hash_checks:usize,
    pub source_bytes_read:u64,
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Decision{NotApplicable,Admitted,Withheld(WithheldReason)}

/// One conservative blocking reason, not a proof of numerical incompatibility.
/// Multiple independently reviewed policies may produce different blockers.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum WithheldReason{
    IncompleteHeads, MissingProducingAttemptLink, UnverifiedProducingEvidence,
    SourceStatMismatch, MissingOrInconsistentRecords, ProducingRunMismatch,
    InvalidFeatureValues, DifferentProducingAttempts, LaterFailedObservation,
    InvalidDecoderDiagnostics, UnobservedContent, DecoderWarningOutsideScope,
    OtherStderrOutsideScope, PatchLimitOutsideScope, HeadEvidenceMismatch,
    SourceHashMismatch, NoMatchingPolicy, MultiplePolicyBlockers, UnverifiedRelocation,
}
impl WithheldReason{
    pub fn as_str(self)->&'static str{
        match self{
            Self::IncompleteHeads=>"incomplete_heads",
            Self::MissingProducingAttemptLink=>"missing_producing_attempt_link",
            Self::UnverifiedProducingEvidence=>"unverified_producing_evidence",
            Self::SourceStatMismatch=>"source_stat_mismatch",
            Self::MissingOrInconsistentRecords=>"missing_or_inconsistent_records",
            Self::ProducingRunMismatch=>"producing_run_mismatch",
            Self::InvalidFeatureValues=>"invalid_feature_values",
            Self::DifferentProducingAttempts=>"different_producing_attempts",
            Self::LaterFailedObservation=>"later_failed_observation",
            Self::InvalidDecoderDiagnostics=>"invalid_decoder_diagnostics",
            Self::UnobservedContent=>"unobserved_content",
            Self::DecoderWarningOutsideScope=>"decoder_warning_outside_scope",
            Self::OtherStderrOutsideScope=>"other_stderr_outside_scope",
            Self::PatchLimitOutsideScope=>"patch_limit_outside_scope",
            Self::HeadEvidenceMismatch=>"head_evidence_mismatch",
            Self::SourceHashMismatch=>"source_hash_mismatch",
            Self::NoMatchingPolicy=>"no_matching_policy",
            Self::MultiplePolicyBlockers=>"multiple_policy_blockers",
            Self::UnverifiedRelocation=>"unverified_relocation",
        }
    }
}

impl SingleAdmission {
    fn parse(bytes:&[u8],pin:&str)->Result<Self>{
        if !valid_hash(pin){bail!("Independently trusted lowercase policy SHA-256 required")}
        if bytes.is_empty()||bytes.len() as u64>MAX_POLICY_BYTES||hash(bytes)!=pin{
            bail!("Runtime policy size or trusted SHA-256 mismatch")
        }
        let policy:Policy=serde_json::from_slice(bytes).context("Invalid runtime policy")?;
        let result=Self{policy,policy_sha256:pin.to_owned()};
        result.validate()?;
        Ok(result)
    }

    fn validate(&self)->Result<()>{
        let p=&self.policy;
        if p.schema!="essentia-runtime-admission-policy-v1"||p.direction!="baseline-to-candidate"
            ||!valid_hash(&p.review_sha256)||!valid_hash(&p.evidence_sha256)
            ||!exact_heads(&p.scopes)||p.observed_content.is_empty()||p.observed_content.len()>512{
            bail!("Unsupported or incomplete directional runtime policy")
        }
        if p.target.historical.is_some(){bail!("Target must have a contemporaneous recipe")}
        if p.source.validate()? > p.target.validate()?{bail!("Unsupported reverse pipeline transition")}
        let a=&p.source.identity;let b=&p.target.identity;
        if a.label_order!=b.label_order||a.threads!=b.threads||a.decoder_policy!=b.decoder_policy
            ||a.os!=b.os||a.arch!=b.arch||p.source.sha256==p.target.sha256{
            bail!("Uncontrolled reviewed recipe/platform difference")
        }
        for (id,_,_) in HEADS{
            if a.keys[id]==b.keys[id]||p.source.profiles[id].invariant()!=p.target.profiles[id].invariant(){
                bail!("Invalid or unchanged reviewed head pair")
            }
        }
        let mut unique=BTreeSet::new();
        let mut ordinary=false;
        for m in &p.observed_content{
            if !valid_hash(&m.audio_sha256)||!valid_hash(&m.diagnostic_sha256)||m.file_size<=0||m.patches<=0
                ||!matches!(m.diagnostic_class.as_str(),"clean"|"warned"|"other-stderr")||!unique.insert(m){
                bail!("Invalid observed-content membership")
            }
            ordinary|=m.diagnostic_class=="clean"&&m.patches<=2048;
        }
        if p.scopes.values().any(|s|*s==Scope::OrdinaryClean2048)&&!ordinary{bail!("Ordinary clean scope lacks observed evidence")}
        Ok(())
    }

    pub fn check_target(&self,recipe:&Recipe,backend:&crate::essentia_worker::BackendChoice,exe_hash:&str)->Result<()>{
        let target=&self.policy.target;let i=&target.identity;let m=&target.profiles["genre"];
        if exe_hash!=i.executable_sha256||recipe.recipe_key!=i.recipe_key
            ||recipe.exact_model_keys!=i.keys||recipe.inference_label_order!=i.label_order
            ||recipe.effective_threads!=i.threads||recipe.enabled_improvements!=i.improvements
            ||backend.preprocessing()!=m.preprocessing
            ||backend.worker_hash()!=Some(m.hashes[WORKER].as_str())
            ||backend.deployment_hash()!=Some(m.hashes[DEPLOYMENT].as_str())
            ||std::env::consts::OS!=i.os||std::env::consts::ARCH!=i.arch{
            bail!("Actual scanner executable, requested recipe, native deployment or platform differs from reviewed target")
        }
        Ok(())
    }

    /// Called only after path/stat checks. Normal exact-current tracks and new
    /// paths continue down the ordinary scanner path; foreign-key tracks are
    /// never scheduled for replacement by this policy.
    fn evaluate(&self,conn:&Connection,track:&str,state:(i64,i64),destination:Option<&str>,
        verify:&mut impl FnMut(&str)->Result<bool>)->Result<Decision>{
        let source=&self.policy.source;
        let mut member=None;
        let mut attempt=None;
        for (id,cap,dims) in HEADS {
            // Validate current guarded diagnostic records against the actual
            // successful producing attempt, not just against a status label.
            let row=conn.query_row("SELECT t.audio_sha256,t.patches_analyzed,t.scores_f32_le,
                a.attempt_id,a.diagnostics_json,r.executable_sha256,r.model_keys_json,r.settings_json,
                d.policy,d.status,d.warning_count,d.stderr_lines,
                m.warning_messages_json,m.other_stderr_messages_json,m.warning_messages_omitted,m.other_stderr_messages_omitted
                FROM feature_tracks t
                JOIN feature_track_state st ON st.track_file=t.track_file AND st.model_id=t.model_id AND st.model_key=t.model_key
                JOIN feature_attempt_links l ON l.track_file=t.track_file AND l.model_id=t.model_id
                JOIN analysis_attempts a ON a.attempt_id=l.attempt_id
                JOIN analysis_runs r ON r.run_id=a.run_id
                JOIN feature_decode_diagnostics d ON d.track_file=t.track_file AND d.model_id=t.model_id AND d.model_key=t.model_key
                JOIN feature_decode_messages m ON m.track_file=d.track_file AND m.model_id=d.model_id AND m.model_key=d.model_key
                WHERE t.track_file=?1 AND t.model_id=?2 AND t.model_key=?3 AND t.capability=?4
                AND st.file_size=?5 AND st.modified_ns=?6 AND d.audio_sha256=t.audio_sha256
                AND d.file_size=st.file_size AND d.modified_ns=st.modified_ns
                AND a.outcome='success' AND a.diagnostics_json IS NOT NULL AND r.executable_sha256 IS NOT NULL",
                params![track,id,source.identity.keys[id],cap,state.0,state.1],|r|Ok(Row{
                    hash:r.get(0)?,patches:r.get(1)?,scores:r.get(2)?,attempt:r.get(3)?,
                    diagnostic:r.get(4)?,exe:r.get(5)?,keys:r.get(6)?,settings:r.get(7)?,
                    policy:r.get(8)?,status:r.get(9)?,warnings:r.get(10)?,stderr:r.get(11)?,
                    warning_messages:r.get(12)?,other_messages:r.get(13)?,warning_omitted:r.get(14)?,other_omitted:r.get(15)?,
                })).optional()?;
            let Some(row)=row else{
                // Diagnose the already-rejected join without weakening it.
                let stat_mismatch:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM feature_track_state
                    WHERE track_file=?1 AND model_id=?2 AND model_key=?3
                    AND (file_size<>?4 OR modified_ns<>?5))",
                    params![track,id,source.identity.keys[id],state.0,state.1],|r|r.get(0))?;
                return Ok(Decision::Withheld(if stat_mismatch{WithheldReason::SourceStatMismatch}
                    else{WithheldReason::MissingOrInconsistentRecords}))
            };
            if !source.matches_run(&row.exe,&row.keys,&row.settings).unwrap_or(false){
                return Ok(Decision::Withheld(WithheldReason::ProducingRunMismatch))
            }
            if row.scores.len()!=dims*4||!row.scores.chunks_exact(4).all(|v|{
                let x=f32::from_le_bytes(v.try_into().expect("four bytes"));x.is_finite()&&(0.0..=1.0).contains(&x)
            })||!valid_hash(&row.hash)||row.patches<=0{
                return Ok(Decision::Withheld(WithheldReason::InvalidFeatureValues))
            }
            if attempt.is_some_and(|a|a!=row.attempt){
                return Ok(Decision::Withheld(WithheldReason::DifferentProducingAttempts))
            }
            // Do not conceal a later failed observation for this current path.
            let later_failure:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM analysis_attempts
                WHERE (track_file=?1 OR track_file=?3) AND attempt_id>?2 AND outcome<>'success')",
                params![track,row.attempt,destination],|r|r.get(0))?;
            if later_failure{return Ok(Decision::Withheld(WithheldReason::LaterFailedObservation))}
            let Some(m)=row.member(state.0,&source.identity.decoder_policy)? else{
                return Ok(Decision::Withheld(WithheldReason::InvalidDecoderDiagnostics))
            };
            let blocker=match self.policy.scopes[id]{
                Scope::ObservedContentOnly if !self.policy.observed_content.contains(&m)=>Some(WithheldReason::UnobservedContent),
                Scope::OrdinaryClean2048 if m.diagnostic_class=="warned"=>Some(WithheldReason::DecoderWarningOutsideScope),
                Scope::OrdinaryClean2048 if m.diagnostic_class!="clean"=>Some(WithheldReason::OtherStderrOutsideScope),
                Scope::OrdinaryClean2048 if m.patches>2048=>Some(WithheldReason::PatchLimitOutsideScope),
                _=>None,
            };
            if let Some(reason)=blocker{return Ok(Decision::Withheld(reason))}
            if member.as_ref().is_some_and(|previous|previous!=&m){
                return Ok(Decision::Withheld(WithheldReason::HeadEvidenceMismatch))
            }
            member=Some(m);attempt=Some(row.attempt);
        }
        let member=member.context("No complete producing evidence")?;
        Ok(if verify(&member.audio_sha256)?{Decision::Admitted}else{Decision::Withheld(WithheldReason::SourceHashMismatch)})
    }
}

impl Admission{
    /// One independently pinned file, or a pinned bundle containing the exact
    /// bytes and independent pins of each previously reviewed policy.
    pub fn load(path:&Path,pin:&str)->Result<Self>{
        if !valid_hash(pin){bail!("Independently trusted lowercase policy SHA-256 required")}
        let mut bytes=Vec::new();
        File::open(path)?.take(MAX_BUNDLE_BYTES+1).read_to_end(&mut bytes)?;
        if bytes.is_empty()||bytes.len() as u64>MAX_BUNDLE_BYTES||hash(&bytes)!=pin{
            bail!("Runtime policy size or trusted SHA-256 mismatch")
        }
        let header:serde_json::Value=serde_json::from_slice(&bytes)?;
        let policies=match header["schema"].as_str(){
            Some("essentia-runtime-admission-policy-v1")=>vec![SingleAdmission::parse(&bytes,pin)?],
            Some("essentia-runtime-admission-bundle-v1")=>{
                let bundle:PolicyBundle=serde_json::from_slice(&bytes)?;
                if bundle.schema!="essentia-runtime-admission-bundle-v1"
                    || !(2..=MAX_POLICIES).contains(&bundle.policies.len()){
                    bail!("Invalid runtime admission bundle size or schema")
                }
                bundle.policies.into_iter().map(|p|SingleAdmission::parse(p.json.as_bytes(),&p.sha256))
                    .collect::<Result<Vec<_>>>()?
            }
            _=>bail!("Unsupported runtime admission policy schema"),
        };
        let target=&policies[0].policy.target;
        let mut pins=BTreeSet::new();
        for (index,member) in policies.iter().enumerate(){
            let p=&member.policy;
            // DB digests may differ for separate validation cohorts. The
            // actual target implementation and recipe must be identical.
            if p.target.identity!=target.identity||p.target.profiles!=target.profiles{
                bail!("All admission policies must bind the same exact target")
            }
            if !pins.insert(&member.policy_sha256)
                || policies[..index].iter().any(|other|other.policy.source.identity==p.source.identity){
                bail!("Duplicate source identity or policy in admission bundle")
            }
        }
        Ok(Self{policies,policy_sha256:pin.to_owned()})
    }

    pub fn member_pins(&self)->Vec<String>{
        self.policies.iter().map(|p|p.policy_sha256.clone()).collect()
    }

    pub fn check_target(&self,recipe:&Recipe,backend:&crate::essentia_worker::BackendChoice,exe_hash:&str)->Result<()>{
        for p in &self.policies{p.check_target(recipe,backend,exe_hash)?}
        Ok(())
    }

    /// The database gate accepts the union of explicitly reviewed exact
    /// head keys. Per-track admission is stricter: one whole policy must
    /// cover both heads and their single producing attempt.
    pub fn check_db(&self,conn:&Connection)->Result<()>{
        let version:i64=conn.pragma_query_value(None,"user_version",|r|r.get(0))?;
        if version!=crate::storage::SCHEMA_VERSION{bail!("Runtime admission requires migrated schema v4")}
        for (id,_,_) in HEADS{
            let mut stmt=conn.prepare("SELECT DISTINCT model_key FROM feature_tracks WHERE model_id=?1")?;
            let keys=stmt.query_map([id],|r|r.get::<_,String>(0))?;
            for key in keys{
                let key=key?;
                let stored=read_model(conn,&key)?;
                let matching=self.policies.iter().flat_map(|p|[&p.policy.source,&p.policy.target])
                    .filter(|side|side.identity.keys[id]==key).collect::<Vec<_>>();
                if matching.is_empty(){bail!("Database contains a fingerprint outside the reviewed directional policies: {id}")}
                if stored.key()?!=key||matching.iter().any(|side|side.profiles[id]!=stored){
                    bail!("Stored model metadata differs from reviewed identity")
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn evaluate(&self,conn:&Connection,track:&str,path:&Path,state:(i64,i64))->Result<Decision>{
        self.evaluate_measured(conn,track,path,state,&mut AdmissionPerformance::default())
    }

    pub(crate) fn evaluate_measured(&self,conn:&Connection,track:&str,path:&Path,state:(i64,i64),
        performance:&mut AdmissionPerformance)->Result<Decision>{
        let started=Instant::now();
        let mut verification_seconds=0.0;
        let decision=self.evaluate_with(conn,track,state,None,&mut |hash|{
            let verification_started=Instant::now();
            let mut reads=SourceReadMetrics::default();
            let proof=SourceEvidence::begin_measured(path,Some(state),&mut reads)?;
            let matches=proof.sha256()==hash;
            if matches{proof.verify_measured(Some(state),&mut reads.fs)?}
            let elapsed=verification_started.elapsed().as_secs_f64();
            verification_seconds+=elapsed;
            performance.source_verification_seconds+=elapsed;
            performance.source_read_seconds+=reads.read_seconds;
            performance.source_sha256_seconds+=reads.sha256_seconds;
            performance.source_guard_overhead_seconds+=(elapsed-reads.read_seconds-reads.sha256_seconds).max(0.0);
            performance.source_hash_checks+=1;
            performance.source_bytes_read+=reads.bytes_read;
            performance.source_guard_operations.add(reads.fs);
            Ok(matches)
        })?;
        performance.evaluated_tracks+=1;
        performance.stored_evidence_seconds+=(started.elapsed().as_secs_f64()-verification_seconds).max(0.0);
        Ok(decision)
    }

    /// Relocation proves the old stored identity using the new file's exact
    /// bytes, not its timestamp. Do not mask later failures at either path.
    pub(crate) fn evaluate_relocation(&self,conn:&Connection,old:&str,stored_state:(i64,i64),
        new:&str,new_state:(i64,i64),proof:&SourceEvidence)->Result<Decision>{
        if stored_state.0!=new_state.0{return Ok(Decision::Withheld(WithheldReason::SourceStatMismatch))}
        self.evaluate_with(conn,old,stored_state,Some(new),&mut |hash|{
            if proof.sha256()!=hash{return Ok(false)}
            proof.verify_still_current(Some(new_state))?;
            Ok(true)
        })
    }

    fn evaluate_with(&self,conn:&Connection,track:&str,state:(i64,i64),destination:Option<&str>,
        verify:&mut impl FnMut(&str)->Result<bool>)->Result<Decision>{
        let target=&self.policies[0].policy.target.identity.keys;
        let mut stmt=conn.prepare_cached("SELECT model_id,model_key FROM feature_tracks
            WHERE track_file=?1 AND model_id IN ('genre','moodtheme')")?;
        let keys=stmt.query_map([track],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_,_>>>()?;
        if keys.iter().all(|(id,key)|target.get(id)==Some(key)){return Ok(Decision::NotApplicable)}
        if !exact_heads(&keys){return Ok(Decision::Withheld(WithheldReason::IncompleteHeads))}
        if !crate::track_reconciliation::verified_links(conn,track,&["genre","moodtheme"])?{
            let links:i64=conn.query_row("SELECT COUNT(DISTINCT model_id) FROM feature_attempt_links
                WHERE track_file=?1 AND model_id IN ('genre','moodtheme')",[track],|r|r.get(0))?;
            return Ok(Decision::Withheld(if links<2{WithheldReason::MissingProducingAttemptLink}
                else{WithheldReason::UnverifiedProducingEvidence}))
        }
        // Never join scopes across policies, heads or intermediary profiles.
        // Policies sharing keys but differing in producing executable/recipe
        // are independently evaluated against the actual producing run.
        let mut blocker=None;
        for p in &self.policies{
            if p.policy.source.identity.keys!=keys{continue}
            match p.evaluate(conn,track,state,destination,verify)?{
                Decision::Admitted=>return Ok(Decision::Admitted),
                Decision::Withheld(reason)=>{
                    blocker=Some(match blocker{
                        Some(previous) if previous!=reason=>WithheldReason::MultiplePolicyBlockers,
                        _=>reason,
                    });
                }
                Decision::NotApplicable=>{}
            }
        }
        Ok(Decision::Withheld(blocker.unwrap_or(WithheldReason::NoMatchingPolicy)))
    }
}

fn read_model(conn:&Connection,key:&str)->Result<Model>{
    let row=conn.query_row("SELECT embedding_model,classification_model,models_sha256_json,preprocessing_version,
        aggregation,classes_json,validated_against_essentia FROM feature_models WHERE model_key=?1",[key],
        |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,
            r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,bool>(6)?)))?;
    Ok(Model{embedding:row.0,classifier:row.1,hashes:serde_json::from_str(&row.2)?,
        preprocessing:row.3,aggregation:row.4,labels:serde_json::from_str(&row.5)?,validated:row.6})
}
struct Row{
    hash:String,patches:i64,scores:Vec<u8>,attempt:i64,diagnostic:String,exe:String,keys:String,settings:String,
    policy:String,status:String,warnings:i64,stderr:i64,warning_messages:String,other_messages:String,
    warning_omitted:i64,other_omitted:i64,
}
impl Row{
    fn member(&self,size:i64,policy:&str)->Result<Option<Member>>{
        let d:serde_json::Value=match serde_json::from_str(&self.diagnostic){Ok(v)=>v,Err(_)=>return Ok(None)};
        let Some(obj)=d.as_object() else{return Ok(None)};
        // The current guarded native contract has exactly these five fields.
        if obj.len()!=5||obj.contains_key("recovery")||d["policy"]!=policy
            ||self.policy!=policy||self.warnings<0||self.stderr<self.warnings
            ||self.warning_omitted!=0||self.other_omitted!=0
            ||d["warning_count"]!=self.warnings||d["stderr_lines"]!=self.stderr{
            return Ok(None)
        }
        let (Ok(w),Ok(o))=(serde_json::from_str::<Vec<String>>(&self.warning_messages),
            serde_json::from_str::<Vec<String>>(&self.other_messages)) else{return Ok(None)};
        if w.len() as i64!=self.warnings||o.len() as i64!=self.stderr-self.warnings
            ||d["warning_messages"]!=serde_json::to_value(&w)?
            ||d["other_stderr_messages"]!=serde_json::to_value(&o)?
            ||(self.warnings==0&&self.status!="clean")
            ||(self.warnings>0&&(self.status!="accepted"||policy!="accept")){
            return Ok(None)
        }
        Ok(Some(Member{audio_sha256:self.hash.clone(),file_size:size,patches:self.patches,
            diagnostic_sha256:digest(&d)?,
            diagnostic_class:if self.stderr==0{"clean"}else if self.warnings>0{"warned"}else{"other-stderr"}.into()}))
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::{essentia_worker::{BackendChoice,DecoderPolicy},features::{self,ScanOptions},scan_progress::{ScanProgress,ProgressMode}};
    use std::{fs,path::PathBuf};
    fn side(candidate:bool,exe:&str)->Side{
        let mode=if candidate{"patch-stream-v1-unvalidated"}else{"v1-unvalidated"};
        let mut profiles=BTreeMap::new();let mut keys=BTreeMap::new();let mut order=BTreeMap::new();
        for (id,_,dims) in HEADS{
            let labels=(0..dims).map(|i|format!("label{i:03}")).collect::<Vec<_>>();
            let m=Model{embedding:"encoder.onnx".into(),classifier:format!("{id}.onnx"),
                hashes:BTreeMap::from([("encoder.onnx".into(),hash(b"encoder")),
                    (format!("{id}.onnx"),hash(id.as_bytes())),(WORKER.into(),if candidate{"b"}else{"a"}.repeat(64)),
                    (DEPLOYMENT.into(),if candidate{"d"}else{"c"}.repeat(64))]),
                preprocessing:format!("{PREFIX}accept-{mode}"),
                aggregation:"arithmetic_mean_of_per_patch_sigmoid_scores".into(),labels:labels.clone(),validated:false};
            keys.insert(id.to_owned(),m.key().unwrap());order.insert(id.to_owned(),labels);profiles.insert(id.to_owned(),m);
        }
        let improvements:Vec<String>=if candidate{vec!["native-patch-streaming-v1".into()]}else{vec![]};
        let recipe_key=digest(&(1,PIPELINE_REVISION,&keys,&order,1usize,&improvements)).unwrap();
        Side{sha256:if candidate{"e"}else{"f"}.repeat(64),profiles,historical:None,identity:Identity{
            executable_sha256:exe.into(),recipe_key,keys,label_order:order,threads:1,improvements,
            decoder_policy:"accept".into(),os:std::env::consts::OS.into(),arch:std::env::consts::ARCH.into()}}
    }
    fn diagnostic(warned:bool)->serde_json::Value{
        serde_json::json!({"policy":"accept","warning_count":usize::from(warned),"stderr_lines":usize::from(warned),
            "warning_messages":if warned{vec!["decoder warning"]}else{vec![]},"other_stderr_messages":[]})
    }
    fn member(audio:&[u8],warned:bool)->Member{
        Member{audio_sha256:hash(audio),file_size:audio.len() as i64,patches:5,
            diagnostic_sha256:digest(&diagnostic(warned)).unwrap(),
            diagnostic_class:if warned{"warned"}else{"clean"}.into()}
    }
    fn fixture_policy(audio:&[u8])->Policy{
        Policy{schema:"essentia-runtime-admission-policy-v1".into(),direction:"baseline-to-candidate".into(),
            review_sha256:"1".repeat(64),evidence_sha256:"2".repeat(64),
            source:side(false,&"3".repeat(64)),
            target:side(true,&crate::sha256_file(&std::env::current_exe().unwrap()).unwrap()),
            scopes:BTreeMap::from([("genre".into(),Scope::OrdinaryClean2048),("moodtheme".into(),Scope::ObservedContentOnly)]),
            observed_content:vec![member(audio,false)]}
    }
    fn store_model(conn:&Connection,m:&Model,key:&str){
        conn.execute("INSERT OR IGNORE INTO feature_models VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![key,m.embedding,m.classifier,serde_json::to_string(&m.hashes).unwrap(),m.preprocessing,
                m.aggregation,serde_json::to_string(&m.labels).unwrap(),m.validated]).unwrap();
    }
    fn populate(conn:&Connection,p:&Policy,track:&str,state:(i64,i64),audio:&[u8],warned:bool){
        let s=&p.source;let i=&s.identity;let model=&s.profiles["genre"];
        let settings=serde_json::json!({"analysis_recipe":{
            "recipe_version":1,"pipeline_revision":PIPELINE_REVISION,"recipe_key":i.recipe_key,
            "exact_model_keys":i.keys,"inference_label_order":i.label_order,"effective_threads":i.threads,
            "enabled_improvements":i.improvements},
            "threads":i.threads,"decoder_warning_policy":i.decoder_policy,"preprocessing_version":model.preprocessing,
            "native_worker_sha256":model.hashes[WORKER],"native_deployment_sha256":model.hashes[DEPLOYMENT],
            "os":i.os,"arch":i.arch});
        conn.execute("INSERT INTO analysis_runs(analyser_version,executable_sha256,settings_json,model_keys_json)
            VALUES('fixture',?1,?2,?3)",params![i.executable_sha256,settings.to_string(),serde_json::to_string(&i.keys).unwrap()]).unwrap();
        let run=conn.last_insert_rowid();let d=diagnostic(warned);let h=hash(audio);
        conn.execute("INSERT INTO analysis_attempts(run_id,track_file,outcome,file_size,modified_ns,audio_sha256,
            patches_analyzed,sample_rate,diagnostics_json) VALUES(?1,?2,'success',?3,?4,?5,5,16000,?6)",
            params![run,track,state.0,state.1,h,d.to_string()]).unwrap();
        let attempt=conn.last_insert_rowid();
        for (id,cap,dims) in HEADS{
            let k=&i.keys[id];store_model(conn,&s.profiles[id],k);
            conn.execute("INSERT INTO feature_tracks(track_file,model_id,capability,audio_sha256,model_key,scores_f32_le,patches_analyzed)
                VALUES(?1,?2,?3,?4,?5,?6,5)",params![track,id,cap,h,k,vec![0u8;dims*4]]).unwrap();
            conn.execute("INSERT INTO feature_track_state VALUES(?1,?2,?3,?4,?5)",params![track,id,state.0,state.1,k]).unwrap();
            conn.execute("INSERT INTO feature_attempt_links VALUES(?1,?2,?3)",params![track,id,attempt]).unwrap();
            conn.execute("INSERT INTO feature_decode_diagnostics(track_file,model_id,model_key,policy,status,warning_count,
                stderr_lines,audio_sha256,file_size,modified_ns) VALUES(?1,?2,?3,'accept',?4,?5,?5,?6,?7,?8)",
                params![track,id,k,if warned{"accepted"}else{"clean"},i64::from(warned),h,state.0,state.1]).unwrap();
            conn.execute("INSERT INTO feature_decode_messages VALUES(?1,?2,?3,?4,'[]',0,0)",
                params![track,id,k,d["warning_messages"].to_string()]).unwrap();
        }
    }

    fn write_policy(path:&Path,p:&Policy)->String{
        let bytes=serde_json::to_vec(p).unwrap();fs::write(path,&bytes).unwrap();hash(&bytes)
    }

    fn distinct_source(p:&Policy,worker:&str,exe:&str)->Policy{
        let mut p=p.clone();
        p.source.identity.executable_sha256=exe.repeat(64);
        p.source.sha256="6".repeat(64);
        for (id,m) in &mut p.source.profiles{
            m.hashes.insert(WORKER.into(),worker.repeat(64));
            p.source.identity.keys.insert(id.clone(),m.key().unwrap());
        }
        let i=&mut p.source.identity;
        i.recipe_key=digest(&(1,PIPELINE_REVISION,&i.keys,&i.label_order,i.threads,&i.improvements)).unwrap();
        p
    }

    fn bundle_value(policies:&[&Policy])->serde_json::Value{
        let entries=policies.iter().map(|p|{
            let json=serde_json::to_string(p).unwrap();
            serde_json::json!({"sha256":hash(json.as_bytes()),"json":json})
        }).collect::<Vec<_>>();
        serde_json::json!({"schema":"essentia-runtime-admission-bundle-v1","policies":entries})
    }

    fn write_bundle(path:&Path,bundle:&serde_json::Value)->String{
        let bytes=serde_json::to_vec(bundle).unwrap();fs::write(path,&bytes).unwrap();hash(&bytes)
    }

    #[test]
    fn bundle_requires_independent_pins_and_identical_target_and_distinct_sources(){
        let dir=tempfile::tempdir().unwrap();
        let file=dir.path().join("bundle.json");
        let p=fixture_policy(b"audio");
        let q=distinct_source(&p,"9","8");
        let mut q_other_cohort=q.clone();q_other_cohort.target.sha256="7".repeat(64);
        let bundle=bundle_value(&[&p,&q_other_cohort]);
        let pin=write_bundle(&file,&bundle);
        let a=Admission::load(&file,&pin).unwrap();
        assert_eq!(a.member_pins().len(),2);
        assert!(Admission::load(&file,&"0".repeat(64)).is_err());

        let mut tampered=bundle.clone();tampered["policies"][1]["sha256"]="0".repeat(64).into();
        assert!(Admission::load(&file,&write_bundle(&file,&tampered)).is_err());
        let mut wrong=q.clone();wrong.target.identity.executable_sha256="7".repeat(64);
        assert!(Admission::load(&file,&write_bundle(&file,&bundle_value(&[&p,&wrong]))).is_err());
        let mut duplicate=p.clone();duplicate.review_sha256="5".repeat(64);
        assert!(Admission::load(&file,&write_bundle(&file,&bundle_value(&[&p,&duplicate]))).is_err());
        assert!(Admission::load(&file,&write_bundle(&file,&bundle_value(&[&p]))).is_err());
        let mut nested=bundle.clone();
        let json=serde_json::to_string(&bundle).unwrap();
        nested["policies"][1]=serde_json::json!({"sha256":hash(json.as_bytes()),"json":json});
        assert!(Admission::load(&file,&write_bundle(&file,&nested)).is_err());
    }

    #[test]
    fn bundle_admits_whole_producing_policies_not_a_union_of_head_scopes(){
        let dir=tempfile::tempdir().unwrap();
        let audio=b"original audio";
        let path=dir.path().join("song.mp3");fs::write(&path,audio).unwrap();
        let state=crate::batch::file_stat(&path).unwrap();
        let p=fixture_policy(audio);
        let q=distinct_source(&p,"9","8");
        // Same model keys, different producing executable: independent review.
        let mut r=p.clone();r.source.identity.executable_sha256="7".repeat(64);
        r.source.sha256="5".repeat(64);
        r.observed_content=vec![member(b"other audio",false)];
        let file=dir.path().join("bundle.json");
        let pin=write_bundle(&file,&bundle_value(&[&r,&q,&p]));
        let a=Admission::load(&file,&pin).unwrap();
        let conn=crate::storage::open_scan_db(Path::new(":memory:")).unwrap();
        populate(&conn,&p,"a.mp3",state,audio,false);
        populate(&conn,&q,"b.mp3",state,audio,false);
        populate(&conn,&r,"c.mp3",state,audio,false);
        a.check_db(&conn).unwrap();
        assert_eq!(a.evaluate(&conn,"a.mp3",&path,state).unwrap(),Decision::Admitted);
        assert_eq!(a.evaluate(&conn,"b.mp3",&path,state).unwrap(),Decision::Admitted);
        assert_eq!(a.evaluate(&conn,"c.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::MultiplePolicyBlockers));
        assert_eq!(a.evaluate(&conn,"new.mp3",&path,state).unwrap(),Decision::NotApplicable);
        // All head keys are known, but their mixed pair is not approved.
        conn.execute("UPDATE feature_tracks SET model_key=?1 WHERE track_file='a.mp3' AND model_id='genre'",
            [&q.source.identity.keys["genre"]]).unwrap();
        a.check_db(&conn).unwrap();
        assert_eq!(a.evaluate(&conn,"a.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::UnverifiedProducingEvidence));
        // A -> B and B -> target cannot be used as A -> target.
        let mut intermediary=p.clone();intermediary.target=q.source.clone();
        assert!(Admission::load(&file,&write_bundle(&file,&bundle_value(&[&intermediary,&q]))).is_err());
        // Removing the only direct approval for B makes its keys unknown.
        let pin=write_policy(&file,&p);
        assert!(Admission::load(&file,&pin).unwrap().check_db(&conn).is_err());
    }

    #[test]
    fn historical_admission_requires_explicit_pinned_original_settings_and_complete_links(){
        let dir=tempfile::tempdir().unwrap();
        let audio=b"historical audio";let path=dir.path().join("song.mp3");
        fs::write(&path,audio).unwrap();let state=crate::batch::file_stat(&path).unwrap();
        let mut p=fixture_policy(audio);
        let conn=crate::storage::open_scan_db(Path::new(":memory:")).unwrap();
        populate(&conn,&p,"song.mp3",state,audio,false);
        let raw:String=conn.query_row("SELECT settings_json FROM analysis_runs",[],|r|r.get(0)).unwrap();
        let mut settings:serde_json::Value=serde_json::from_str(&raw).unwrap();
        settings.as_object_mut().unwrap().remove("analysis_recipe");
        settings["model_profiles"]=serde_json::Value::Array(HEADS.iter().map(|(id,_,_)|{
            let m=&p.source.profiles[*id];let i=&p.source.identity;
            serde_json::json!({"model_id":id,"model_key":i.keys[*id],"labels":i.label_order[*id],
                "embedding_model":m.embedding,"classification_model":m.classifier,
                "models_sha256":m.hashes,"aggregation":m.aggregation,"output_type":"sigmoid"})
        }).collect());
        let old=settings.to_string();
        conn.execute("UPDATE analysis_runs SET settings_json=?1",[&old]).unwrap();
        let file=dir.path().join("policy.json");
        let a=Admission::load(&file,&write_policy(&file,&p)).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::ProducingRunMismatch));
        p.source.historical=Some(Historical{schema:"essentia-historical-recipe-evidence-v1".into(),
            source_commit:"a".repeat(40),library_sha256:"b".repeat(64),
            executable_sha256:p.source.identity.executable_sha256.clone(),
            run_settings_sha256:vec![hash(old.as_bytes())]});
        let a=Admission::load(&file,&write_policy(&file,&p)).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Admitted);
        conn.execute("UPDATE analysis_runs SET settings_json=settings_json || ' '",[]).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::ProducingRunMismatch));
        conn.execute("UPDATE analysis_runs SET settings_json=?1",[&old]).unwrap();
        conn.execute("DELETE FROM feature_attempt_links WHERE model_id='genre'",[]).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::MissingProducingAttemptLink));
        // Even a re-pinned record cannot change the actual label order.
        conn.execute("INSERT INTO feature_attempt_links VALUES('song.mp3','genre',1)",[]).unwrap();
        settings["model_profiles"][0]["labels"].as_array_mut().unwrap().reverse();
        let changed=settings.to_string();
        conn.execute("UPDATE analysis_runs SET settings_json=?1",[&changed]).unwrap();
        p.source.historical.as_mut().unwrap().run_settings_sha256=vec![hash(changed.as_bytes())];
        let a=Admission::load(&file,&write_policy(&file,&p)).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::ProducingRunMismatch));
        p.target.historical=p.source.historical.clone();
        assert!(Admission::load(&file,&write_policy(&file,&p)).is_err());
    }

    #[test]
    fn pinned_policy_checks_source_and_target_provenance_and_scope(){
        let dir=tempfile::tempdir().unwrap();
        let audio=b"original audio";
        let path=dir.path().join("song.mp3");fs::write(&path,audio).unwrap();
        let state=crate::batch::file_stat(&path).unwrap();
        let p=fixture_policy(audio);
        let file=dir.path().join("policy.json");let pin=write_policy(&file,&p);
        assert!(Admission::load(&file,&"0".repeat(64)).is_err());
        let a=Admission::load(&file,&pin).unwrap();
        let conn=crate::storage::open_scan_db(Path::new(":memory:")).unwrap();
        populate(&conn,&p,"song.mp3",state,audio,false);
        a.check_db(&conn).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Admitted);
        assert_eq!(a.evaluate_with(&conn,"song.mp3",state,None,&mut |_|Ok(false)).unwrap(),
            Decision::Withheld(WithheldReason::SourceHashMismatch));
        assert_eq!(a.evaluate(&conn,"new.mp3",&path,state).unwrap(),Decision::NotApplicable);
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,(state.0,state.1+1)).unwrap(),Decision::Withheld(WithheldReason::SourceStatMismatch));
        conn.execute("UPDATE analysis_runs SET executable_sha256=?1",[&"8".repeat(64)]).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::ProducingRunMismatch));
        conn.execute("UPDATE analysis_runs SET executable_sha256=?1",[&p.source.identity.executable_sha256]).unwrap();
        conn.execute("DELETE FROM feature_attempt_links WHERE model_id='genre'",[]).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::MissingProducingAttemptLink));
        conn.execute("INSERT INTO feature_attempt_links VALUES('song.mp3','genre',1)",[]).unwrap();
        let model=&p.target.profiles["genre"];let k=&p.target.identity.keys["genre"];
        store_model(&conn,model,k);
        conn.execute("UPDATE feature_tracks SET model_key=?1 WHERE model_id='genre'",[k]).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::UnverifiedProducingEvidence));
        conn.execute("UPDATE feature_tracks SET model_key=?1 WHERE model_id='genre'",[&p.source.identity.keys["genre"]]).unwrap();
        let mut unknown=model.clone();unknown.hashes.insert(WORKER.into(),"9".repeat(64));
        let unknown_key=unknown.key().unwrap();store_model(&conn,&unknown,&unknown_key);
        conn.execute("UPDATE feature_tracks SET model_key=?1 WHERE model_id='genre'",[&unknown_key]).unwrap();
        assert!(a.check_db(&conn).is_err());
    }

    #[test]
    fn observed_content_requires_exact_tuple_and_clean_scope_never_admits_warnings(){
        let dir=tempfile::tempdir().unwrap();let audio=b"warned audio";let path=dir.path().join("song.mp3");
        fs::write(&path,audio).unwrap();let state=crate::batch::file_stat(&path).unwrap();
        let mut p=fixture_policy(audio);p.observed_content.push(member(audio,true));
        let conn=crate::storage::open_scan_db(Path::new(":memory:")).unwrap();
        populate(&conn,&p,"song.mp3",state,audio,true);
        let file=dir.path().join("policy.json");let pin=write_policy(&file,&p);
        let a=Admission::load(&file,&pin).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::DecoderWarningOutsideScope));
        p.scopes.insert("genre".into(),Scope::ObservedContentOnly);
        let pin=write_policy(&file,&p);let a=Admission::load(&file,&pin).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Admitted);
        conn.execute("UPDATE feature_decode_messages SET warning_messages_omitted=1 WHERE model_id='genre'",[]).unwrap();
        assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::InvalidDecoderDiagnostics));
        conn.execute("UPDATE feature_decode_messages SET warning_messages_omitted=0",[]).unwrap();
        // Preserve the stored stat but change the actual source bytes.
        let modified=fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path,vec![b'x';audio.len()]).unwrap();
        File::options().write(true).open(&path).unwrap().set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
        let now=crate::batch::file_stat(&path).unwrap();
        if now==state {assert_eq!(a.evaluate(&conn,"song.mp3",&path,state).unwrap(),Decision::Withheld(WithheldReason::SourceHashMismatch))}
        else {assert_eq!(a.evaluate(&conn,"song.mp3",&path,now).unwrap(),Decision::Withheld(WithheldReason::SourceStatMismatch))}
    }

    #[test]
    fn actual_scanner_preview_and_serial_parallel_reuse_never_load_onnx(){
        let dir=tempfile::tempdir().unwrap();let music=dir.path().join("music");let models=dir.path().join("models");
        fs::create_dir(&music).unwrap();fs::create_dir(&models).unwrap();
        let audio=b"fixture audio";
        let path=music.join("song.mp3");fs::write(&path,audio).unwrap();
        let state=crate::batch::file_stat(&path).unwrap();let p=fixture_policy(audio);
        fs::write(models.join("encoder.onnx"),b"encoder").unwrap();
        let mut descriptors=Vec::new();
        for (id,cap,dims) in HEADS{
            fs::write(models.join(format!("{id}.onnx")),id.as_bytes()).unwrap();
            let meta=format!("{id}.json");
            fs::write(models.join(&meta),serde_json::json!({"classes":p.target.profiles[id].labels}).to_string()).unwrap();
            descriptors.push(serde_json::json!({"id":id,"capability":cap,"embedding_model":"encoder.onnx",
                "classification_model":format!("{id}.onnx"),"metadata":meta,"embedding_dimensions":1280,
                "expected_classes":dims,"output_type":"sigmoid"}));
        }
        let registry=dir.path().join("registry.json");
        fs::write(&registry,serde_json::json!({"schema_version":2,"models":descriptors}).to_string()).unwrap();
        let q=distinct_source(&p,"9","8");
        let other_path=music.join("other.mp3");fs::write(&other_path,audio).unwrap();
        let other_state=crate::batch::file_stat(&other_path).unwrap();
        let file=dir.path().join("policy.json");let pin=write_bundle(&file,&bundle_value(&[&p,&q]));
        let db=dir.path().join("features.db");
        let conn=crate::storage::open_scan_db(&db).unwrap();
        populate(&conn,&p,"song.mp3",state,audio,false);
        populate(&conn,&q,"other.mp3",other_state,audio,false);
        drop(conn);
        let backend=BackendChoice::Essentia{executable:PathBuf::from("nonexistent-worker-fixture"),
            worker_sha256:"b".repeat(64),deployment_sha256:Some("d".repeat(64)),timeout_seconds:900,
            decoder_policy:Some(DecoderPolicy::Accept),container_recovery:false,patch_streaming:true,pcm_streaming:false};
        let make_options=|workers,dry_run,with_policy|ScanOptions{
            bliss_db:None,tracks_file:None,excludes:&[],remove_missing:false,reconcile_moved:false,
            admission_policy:if with_policy{Some(file.as_path())}else{None},
            admission_policy_sha256:if with_policy{Some(pin.as_str())}else{None},
            embedding_dir:None,db:&db,models_dir:&models,registry:Some(&registry),models:"genre,moodtheme",
            source_root:Some(&music),library_root:None,only_track:None,reanalyse:None,allow_profile_migration:false,
            requested_priority:None,max_new:None,max_errors:1,threads:1,workers,dry_run,backend:backend.clone(),
            inference_provider:crate::inference_runtime::Provider::Cpu,
        };
        let mut progress=ScanProgress::new(ProgressMode::Quiet,false);
        assert!(features::scan(make_options(1,true,false),&mut progress).is_err());
        let before=fs::read(&db).unwrap();
        let mut modes=vec![(1,true),(1,false)];
        if crate::parallel::available_worker_capacity()>=2{modes.push((2,false))}
        for (workers,dry_run) in modes{
            let summary=serde_json::to_value(features::scan(make_options(workers,dry_run,true),&mut progress).unwrap()).unwrap();
            assert_eq!(summary["semantic_admission"]["admitted_tracks"],2);
            assert_eq!(summary["semantic_admission"]["member_policy_sha256s"].as_array().unwrap().len(),2);
            assert_eq!(summary["semantic_admission"]["withheld_tracks"],0);
            assert_eq!(summary["semantic_admission"]["withheld_reasons"],serde_json::json!({}));
            let performance=&summary["semantic_admission"]["performance"];
            assert_eq!(performance["evaluated_tracks"],2);
            assert_eq!(performance["source_hash_checks"],2);
            assert_eq!(performance["source_bytes_read"],(2*audio.len()) as u64);
            assert_eq!(performance["initial_stat_calls"],0);
            assert_eq!(performance["initial_stat_reused"],2);
            assert_eq!(performance["initial_path_component_checks"],2);
            assert_eq!(performance["admission_path_component_checks"],2);
            for (op,calls) in [("open",2),("handle_metadata",4),("path_metadata",4),("canonicalize",6)]{
                assert_eq!(performance["source_guard_operations"][op]["calls"],calls);
                let seconds=performance["source_guard_operations"][op]["seconds"].as_f64().unwrap();
                assert!(seconds.is_finite()&&seconds>=0.0);
            }
            for field in ["initial_validation_seconds","source_selection_seconds","setup_and_maintenance_seconds",
                "path_resolution_seconds","source_stat_seconds","admission_path_validation_seconds",
                "stored_evidence_seconds","source_verification_seconds","source_read_seconds",
                "source_sha256_seconds","source_guard_overhead_seconds"]{
                let value=performance[field].as_f64().unwrap();
                assert!(value.is_finite()&&value>=0.0,"{field}: {value}");
            }
            assert_eq!(summary["up_to_date"],2);assert_eq!(summary["pending"],0);
            assert_eq!(summary["analyzed"],0);assert_eq!(summary["model_sessions_initialized"],false);
            if dry_run{assert_eq!(before,fs::read(&db).unwrap())}
            let conn=crate::storage::open_scan_db(&db).unwrap();
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts",[],|r|r.get::<_,i64>(0)).unwrap(),2);
            assert_eq!(conn.query_row("SELECT model_key FROM feature_tracks WHERE track_file='song.mp3' AND model_id='genre'",[],|r|r.get::<_,String>(0)).unwrap(),p.source.identity.keys["genre"]);
        }
        // A missing attempt link is reported by the real scanner, without
        // changing the stored features or starting any inference.
        let conn=crate::storage::open_scan_db(&db).unwrap();
        conn.execute("DELETE FROM feature_attempt_links WHERE track_file='song.mp3' AND model_id='genre'",[]).unwrap();
        drop(conn);
        let withheld_before=fs::read(&db).unwrap();
        let summary=serde_json::to_value(features::scan(make_options(1,true,true),&mut progress).unwrap()).unwrap();
        assert_eq!(summary["semantic_admission"]["withheld_tracks"],1);
        assert_eq!(summary["semantic_admission"]["withheld_reasons"],serde_json::json!({"missing_producing_attempt_link":1}));
        let performance=&summary["semantic_admission"]["performance"];
        assert_eq!(performance["evaluated_tracks"],2);
        assert_eq!(performance["source_hash_checks"],1);
        assert_eq!(performance["source_bytes_read"],audio.len() as u64);
        assert_eq!(performance["initial_stat_calls"],0);
        assert_eq!(performance["initial_stat_reused"],2);
        assert_eq!(performance["source_guard_operations"]["open"]["calls"],1);
        assert_eq!(summary["semantic_admission"]["admitted_tracks"],1);
        assert_eq!(summary["pending"],0);
        assert_eq!(summary["model_sessions_initialized"],false);
        assert_eq!(withheld_before,fs::read(&db).unwrap());
        let conn=crate::storage::open_scan_db(&db).unwrap();
        conn.execute("INSERT INTO feature_attempt_links VALUES('song.mp3','genre',1)",[]).unwrap();
        drop(conn);
        // Exercise the combined maintenance phase against the same target
        // and bundle, with a fresh identical starting DB in every mode.
        let moved=music.join("renamed.mp3");
        fs::rename(&other_path,&moved).unwrap();
        // Destination mtime need not be equal to the original stored stat.
        let modified=fs::metadata(&moved).unwrap().modified().unwrap();
        File::options().write(true).open(&moved).unwrap().set_times(
            fs::FileTimes::new().set_modified(modified+std::time::Duration::from_secs(60))).unwrap();
        let moved_state=crate::batch::file_stat(&moved).unwrap();
        let withheld_audio=b"not an observed cohort member";
        let withheld=music.join("withheld-new.mp3");fs::write(&withheld,withheld_audio).unwrap();
        let withheld_state=crate::batch::file_stat(&withheld).unwrap();
        let conn=crate::storage::open_scan_db(&db).unwrap();
        populate(&conn,&p,"withheld-old.mp3",withheld_state,withheld_audio,false);
        populate(&conn,&q,"deleted.mp3",(123,100),b"deleted file",false);
        // Same destination keys as a previous failed observation must not
        // be treated as clean merely because the old path was successful.
        let later_audio=b"later failure";
        let later=music.join("later-new.mp3");fs::write(&later,later_audio).unwrap();
        let later_state=crate::batch::file_stat(&later).unwrap();
        let mut later_p=p.clone();later_p.observed_content.push(member(later_audio,false));
        populate(&conn,&later_p,"later-old.mp3",later_state,later_audio,false);
        let last_run:i64=conn.query_row("SELECT MAX(run_id) FROM analysis_runs",[],|r|r.get(0)).unwrap();
        conn.execute("INSERT INTO analysis_attempts(run_id,track_file,outcome,file_size,modified_ns)
            VALUES(?1,'later-new.mp3','analysis_failed',?2,?3)",params![last_run,later_state.0,later_state.1]).unwrap();
        conn.execute("UPDATE analysis_runs SET settings_json=json_set(settings_json,'$.source_root',?1)",
            [music.to_str().unwrap()]).unwrap();
        drop(conn);
        let pin=write_bundle(&file,&bundle_value(&[&later_p,&q]));
        let before=fs::read(&db).unwrap();
        let mut modes=vec![(1,true),(1,false)];
        if crate::parallel::available_worker_capacity()>=2{modes.push((2,false))}
        for (workers,dry_run) in modes{
            fs::write(&db,&before).unwrap();
            let mut opts=make_options(workers,dry_run,true);
            opts.admission_policy_sha256=Some(&pin);
            opts.reconcile_moved=true;opts.remove_missing=true;
            let summary=serde_json::to_value(features::scan(opts,&mut progress).unwrap()).unwrap();
            assert_eq!(summary["track_reconciliation"]["matched_tracks"],1);
            assert_eq!(summary["track_reconciliation"]["admitted_matches"],1);
            assert_eq!(summary["track_reconciliation"]["withheld_admission_matches"],2);
            assert_eq!(summary["track_reconciliation"]["moved_tracks"],usize::from(!dry_run));
            assert_eq!(summary["missing_cleanup"]["missing_tracks"],1);
            assert_eq!(summary["missing_cleanup"]["removed_tracks"],usize::from(!dry_run));
            assert_eq!(summary["semantic_admission"]["admitted_tracks"],2);
            assert_eq!(summary["semantic_admission"]["withheld_tracks"],2);
            assert_eq!(summary["semantic_admission"]["withheld_reasons"],serde_json::json!({"unverified_relocation":2}));
            assert_eq!(summary["up_to_date"],2);
            assert_eq!(summary["retained_unverified"],2);
            assert_eq!(summary["pending"],0);
            assert_eq!(summary["model_sessions_initialized"],false);
            if dry_run{
                assert_eq!(before,fs::read(&db).unwrap());
            }else{
                let conn=crate::storage::open_scan_db(&db).unwrap();
                assert_eq!(conn.query_row("SELECT COUNT(*) FROM analysis_attempts",[],|r|r.get::<_,i64>(0)).unwrap(),6);
                assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_identity_reconciliations",[],|r|r.get::<_,i64>(0)).unwrap(),2);
                assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file IN ('other.mp3','deleted.mp3','withheld-new.mp3','later-new.mp3')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
                assert_eq!(conn.query_row("SELECT COUNT(*) FROM feature_tracks WHERE track_file IN ('withheld-old.mp3','later-old.mp3')",[],|r|r.get::<_,i64>(0)).unwrap(),4);
                let actual:(String,i64,i64)=conn.query_row("SELECT t.model_key,s.modified_ns,l.attempt_id
                    FROM feature_tracks t JOIN feature_track_state s USING(track_file,model_id)
                    JOIN feature_attempt_links l USING(track_file,model_id)
                    WHERE t.track_file='renamed.mp3' AND t.model_id='genre'",[],
                    |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
                assert_eq!(actual,(q.source.identity.keys["genre"].clone(),moved_state.1,2));
                assert_eq!(conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            }
        }
        let mut changed=p.clone();changed.target.identity.executable_sha256="7".repeat(64);
        let wrong_pin=write_policy(&file,&changed);
        let mut opts=make_options(1,true,true);opts.admission_policy_sha256=Some(&wrong_pin);
        assert!(features::scan(opts,&mut progress).is_err());
    }
}
