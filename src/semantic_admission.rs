//! Explicit pinned, directional reuse policy. Exact producing keys are never
//! rewritten. Unknown keys fail the gate; known but unqualified tracks are
//! withheld rather than silently replaced or reported as current.
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::{collections::{BTreeMap,BTreeSet}, fs::File, io::Read, path::Path};
use crate::{profile_identity::{Recipe,PIPELINE_REVISION},source_guard::SourceEvidence};

const MAX_POLICY_BYTES:u64=4*1024*1024;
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
struct Side{sha256:String,identity:Identity,profiles:BTreeMap<String,Model>}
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
        Ok(rank.expect("two validated heads"))
    }

    fn matches_run(&self,exe:&str,keys_json:&str,settings_json:&str)->Result<bool>{
        let i=&self.identity;
        let keys:BTreeMap<String,String>=serde_json::from_str(keys_json)?;
        let s:serde_json::Value=serde_json::from_str(settings_json)?;
        let recipe=&s["analysis_recipe"];
        let profile=&self.profiles["genre"];
        Ok(exe==i.executable_sha256&&keys==i.keys
            &&recipe["recipe_version"]==1&&recipe["pipeline_revision"]==PIPELINE_REVISION
            &&recipe["recipe_key"]==i.recipe_key
            &&recipe["exact_model_keys"]==serde_json::to_value(&i.keys)?
            &&recipe["inference_label_order"]==serde_json::to_value(&i.label_order)?
            &&recipe["effective_threads"]==i.threads&&recipe["enabled_improvements"]==serde_json::to_value(&i.improvements)?
            &&s["threads"]==i.threads&&s["decoder_warning_policy"]==i.decoder_policy
            &&s["preprocessing_version"]==profile.preprocessing
            &&s["native_worker_sha256"]==profile.hashes[WORKER]
            &&s["native_deployment_sha256"]==profile.hashes[DEPLOYMENT]
            &&s["os"]==i.os&&s["arch"]==i.arch)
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
#[derive(Debug)]
pub struct Admission{policy:Policy,pub policy_sha256:String}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Decision{NotApplicable,Admitted,Withheld}

impl Admission {
    pub fn load(path:&Path,pin:&str)->Result<Self>{
        if !valid_hash(pin){bail!("Independently trusted lowercase policy SHA-256 required")}
        let mut bytes=Vec::new();
        File::open(path)?.take(MAX_POLICY_BYTES+1).read_to_end(&mut bytes)?;
        if bytes.is_empty()||bytes.len() as u64>MAX_POLICY_BYTES||hash(&bytes)!=pin{
            bail!("Runtime policy size or trusted SHA-256 mismatch")
        }
        let policy:Policy=serde_json::from_slice(&bytes).context("Invalid runtime policy")?;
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

    /// The global gate permits only the explicitly reviewed source and target
    /// fingerprints for the two requested heads. No arbitrary mixed profile
    /// database, even if a different profile shares a semantic family.
    pub fn check_db(&self,conn:&Connection)->Result<()>{
        let version:i64=conn.pragma_query_value(None,"user_version",|r|r.get(0))?;
        if version!=crate::storage::SCHEMA_VERSION{bail!("Runtime admission requires migrated schema v4")}
        for (id,_,_) in HEADS {
            let mut stmt=conn.prepare("SELECT DISTINCT model_key FROM feature_tracks WHERE model_id=?1")?;
            let keys=stmt.query_map([id],|r|r.get::<_,String>(0))?;
            for key in keys {
                let key=key?;
                let expected=if key==self.policy.source.identity.keys[id]{&self.policy.source.profiles[id]}
                    else if key==self.policy.target.identity.keys[id]{&self.policy.target.profiles[id]}
                    else{bail!("Database contains a fingerprint outside the reviewed directional pair: {id}")};
                let stored=read_model(conn,&key)?;
                if &stored!=expected||stored.key()?!=key{bail!("Stored model metadata differs from reviewed identity")}
            }
        }
        Ok(())
    }

    /// Called only after path/stat checks. Normal exact-current tracks and new
    /// paths continue down the ordinary scanner path; foreign-key tracks are
    /// never scheduled for replacement by this policy.
    pub fn evaluate(&self,conn:&Connection,track:&str,path:&Path,state:(i64,i64))->Result<Decision>{
        let target=&self.policy.target.identity.keys;
        let source=&self.policy.source;
        let foreign:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM feature_tracks WHERE track_file=?1 AND
            ((model_id='genre' AND model_key<>?2) OR (model_id='moodtheme' AND model_key<>?3)))",
            params![track,target["genre"],target["moodtheme"]],|r|r.get(0))?;
        if !foreign{return Ok(Decision::NotApplicable)}
        if !crate::track_reconciliation::verified_links(conn,track,&["genre","moodtheme"])?{
            return Ok(Decision::Withheld)
        }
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
            let Some(row)=row else{return Ok(Decision::Withheld)};
            if !source.matches_run(&row.exe,&row.keys,&row.settings).unwrap_or(false)
                ||row.scores.len()!=dims*4||!row.scores.chunks_exact(4).all(|v|{
                    let x=f32::from_le_bytes(v.try_into().expect("four bytes"));x.is_finite()&&(0.0..=1.0).contains(&x)
                })||!valid_hash(&row.hash)||row.patches<=0||attempt.is_some_and(|a|a!=row.attempt){
                return Ok(Decision::Withheld)
            }
            // Do not conceal a later failed observation for this current path.
            let later_failure:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM analysis_attempts
                WHERE track_file=?1 AND attempt_id>?2 AND outcome<>'success')",
                params![track,row.attempt],|r|r.get(0))?;
            if later_failure{return Ok(Decision::Withheld)}
            let Some(m)=row.member(state.0,&source.identity.decoder_policy)? else{return Ok(Decision::Withheld)};
            let approved=match self.policy.scopes[id]{
                Scope::ObservedContentOnly=>self.policy.observed_content.contains(&m),
                Scope::OrdinaryClean2048=>m.diagnostic_class=="clean"&&m.patches<=2048,
            };
            if !approved||member.as_ref().is_some_and(|previous|previous!=&m){return Ok(Decision::Withheld)}
            member=Some(m);attempt=Some(row.attempt);
        }
        let member=member.context("No complete producing evidence")?;
        let proof=SourceEvidence::begin(path,Some(state))?;
        if proof.sha256()!=member.audio_sha256{return Ok(Decision::Withheld)}
        proof.verify_still_current(Some(state))?;
        Ok(Decision::Admitted)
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
