//! Separate mathematical family candidates, exact stored keys, and recipes.
//! Family equality is necessary evidence, never authority to alias exact keys.
use anyhow::{bail, Context, Result};
use serde::Serialize;
use sha2::{Digest,Sha256};
use std::collections::BTreeMap;

pub const CONTRACT_VERSION: u32 = 1;
pub const PIPELINE_REVISION: &str = "effnet-mean-patch-classification-v1";
const WORKER: &str = "essentia_cpp_worker_binary_sha256";
const DEPLOYMENT: &str = "essentia_cpp_native_deployment_manifest_sha256";

#[derive(Clone, Debug, Serialize)]
pub struct Identity {
    pub contract_version: u32,
    pub exact_model_key: String,
    /// Excludes only known executable/deployment identity fields.
    /// No numerical equivalence or validation is implied.
    pub semantic_family_key: String,
    pub preprocessing_version: String,
    pub pipeline_revision: &'static str,
}

fn digest(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

pub fn identity(
    embedding: &str, classifier: &str, hashes: &BTreeMap<String,String>,
    preprocessing: &str, aggregation: &str, labels: &[String], validated: bool,
) -> Result<Identity> {
    let exact = crate::storage::model_key_for(embedding,classifier,hashes,preprocessing,aggregation,labels,validated)?;
    let mut semantic = hashes.clone();
    semantic.remove(WORKER);
    semantic.remove(DEPLOYMENT);
    // Retain every other hash, preprocessing marker, aggregation and validation
    // state, and require both actual model hashes. Never normalize away policy.
    for model in [embedding,classifier] {
        let hash = semantic.get(model).context("Missing model content hash")?;
        if hash.len()!=64 || !hash.bytes().all(|b|b.is_ascii_hexdigit()) {
            bail!("Invalid model content hash");
        }
    }
    let family = crate::storage::model_key_for(embedding,classifier,&semantic,preprocessing,aggregation,labels,validated)?;
    Ok(Identity {
        contract_version:CONTRACT_VERSION, exact_model_key:exact,
        semantic_family_key:digest(&(CONTRACT_VERSION,PIPELINE_REVISION,family))?,
        preprocessing_version:preprocessing.to_owned(), pipeline_revision:PIPELINE_REVISION,
    })
}

#[derive(Serialize)]
pub struct Recipe {
    pub recipe_version: u32,
    pub recipe_key: String,
    pub pipeline_revision: &'static str,
    pub exact_model_keys: BTreeMap<String,String>,
    pub semantic_family_keys: BTreeMap<String,String>,
    pub effective_threads: usize,
    /// Order is the actual classifier output order, not the sorted DB order.
    pub inference_label_order: BTreeMap<String,Vec<String>>,
    pub enabled_improvements: Vec<String>,
}

pub fn recipe(
    profiles: &BTreeMap<String,Identity>, label_order: BTreeMap<String,Vec<String>>,
    threads:usize, enabled_improvements: Vec<String>,
) -> Result<Recipe> {
    let exact_model_keys:BTreeMap<_,_> = profiles.iter().map(|(id,p)|(id.clone(),p.exact_model_key.clone())).collect();
    let semantic_family_keys:BTreeMap<_,_> = profiles.iter().map(|(id,p)|(id.clone(),p.semantic_family_key.clone())).collect();
    if threads==0 || exact_model_keys.is_empty() || exact_model_keys.keys().ne(label_order.keys()) {
        bail!("Incomplete recipe identity");
    }
    let key=digest(&(CONTRACT_VERSION,PIPELINE_REVISION,&exact_model_keys,&label_order,threads,&enabled_improvements))?;
    Ok(Recipe { recipe_version:CONTRACT_VERSION,recipe_key:key,pipeline_revision:PIPELINE_REVISION,
        exact_model_keys,semantic_family_keys,effective_threads:threads,inference_label_order:label_order,enabled_improvements })
}

#[derive(Serialize)]
pub struct ProfileComparison {
    pub model_id: String,
    pub stored_model_key: String,
    pub requested_model_key: String,
    pub stored_tracks: usize,
    pub relationship: &'static str,
}

pub fn compare(
    conn:&rusqlite::Connection, requested:&BTreeMap<String,Identity>,
) -> Result<Vec<ProfileComparison>> {
    let version:i64=conn.pragma_query_value(None,"user_version",|r|r.get(0))?;
    if !crate::storage::readable_feature_schema(version) { bail!("Profile comparison requires schema v3 or v4"); }
    let mut stmt=conn.prepare(
        "SELECT t.model_id,t.model_key,COUNT(*),m.embedding_model,m.classification_model,
         m.models_sha256_json,m.preprocessing_version,m.aggregation,m.classes_json,
         m.validated_against_essentia FROM feature_tracks t JOIN feature_models m USING(model_key)
         GROUP BY t.model_id,t.model_key ORDER BY t.model_id,t.model_key")?;
    let mut rows=stmt.query([])?;
    let mut result=Vec::new();
    while let Some(row)=rows.next()? {
        let id:String=row.get(0)?;
        let Some(target)=requested.get(&id) else { continue; };
        let key:String=row.get(1)?;
        let hashes:BTreeMap<String,String>=serde_json::from_str(&row.get::<_,String>(5)?)?;
        let labels:Vec<String>=serde_json::from_str(&row.get::<_,String>(8)?)?;
        let stored=identity(&row.get::<_,String>(3)?,&row.get::<_,String>(4)?,&hashes,
            &row.get::<_,String>(6)?,&row.get::<_,String>(7)?,&labels,row.get(9)?)?;
        let relationship=if stored.exact_model_key!=key {"invalid_stored_identity"}
            else if key==target.exact_model_key {"exact_match"}
            else if stored.semantic_family_key==target.semantic_family_key {"same_family_unreviewed"}
            else {"different_family"};
        result.push(ProfileComparison{model_id:id,stored_model_key:key,
            requested_model_key:target.exact_model_key.clone(),stored_tracks:row.get(2)?,relationship});
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(worker:&str,preprocessing:&str,head:&str)->Identity {
        identity("encoder","head",&BTreeMap::from([
            ("encoder".into(),"a".repeat(64)),("head".into(),head.repeat(64)),
            (WORKER.into(),worker.repeat(64)),(DEPLOYMENT.into(),"b".repeat(64)),
        ]),preprocessing,"mean",&["a".into(),"b".into()],false).unwrap()
    }
    #[test]
    fn exact_identity_is_not_semantic_family_evidence() {
        let a=fixture("c","accept","d");
        let b=fixture("e","accept","d");
        assert_ne!(a.exact_model_key,b.exact_model_key);
        assert_eq!(a.semantic_family_key,b.semantic_family_key);
        assert_ne!(a.semantic_family_key,fixture("c","reject","d").semantic_family_key);
        assert_ne!(a.semantic_family_key,fixture("c","accept","f").semantic_family_key);
    }
    #[test]
    fn recipe_covers_effective_threads_order_and_improvements() {
        let profiles=BTreeMap::from([("genre".into(),fixture("c","accept","d"))]);
        let order=BTreeMap::from([("genre".into(),vec!["a".into(),"b".into()])]);
        let a=recipe(&profiles,order.clone(),1,vec![]).unwrap();
        assert_eq!(a.recipe_key,recipe(&profiles,order.clone(),1,vec![]).unwrap().recipe_key);
        assert_ne!(a.recipe_key,recipe(&profiles,order.clone(),2,vec![]).unwrap().recipe_key);
        assert_ne!(a.recipe_key,recipe(&profiles,order.clone(),1,vec!["future-fix-v1".into()]).unwrap().recipe_key);
        assert_ne!(a.recipe_key,recipe(&profiles,BTreeMap::from([("genre".into(),vec!["b".into(),"a".into()])]),1,vec![]).unwrap().recipe_key);
    }
}
