//! Shared catalogue maintenance for sequential, parallel and preview scans.
//! Discovery and profile validation precede this phase. Reconciliation must
//! precede deletion; the two operations deliberately have separate transactions.
use anyhow::{Context,Result};
use rusqlite::Connection;
use std::{collections::BTreeMap,path::Path};
use crate::{missing_cleanup::{self,CleanupReport},track_reconciliation::{self,MoveReport},scan_progress::ScanProgress};

pub struct Options<'a> {
    pub source_root:Option<&'a Path>,
    pub reconcile_moved:bool,
    pub remove_missing:bool,
    pub dry_run:bool,
    pub admission:Option<&'a crate::semantic_admission::Admission>,
}

pub fn prepare(conn:Option<&mut Connection>,options:Options<'_>,tracks:&[String],
    requested:&BTreeMap<String,String>,run_id:Option<i64>,progress:&mut ScanProgress,
    current:impl Fn(&Connection,&str,(i64,i64))->Result<bool>)
    ->Result<(Option<MoveReport>,Option<CleanupReport>)> {
    let Some(db)=conn else {
        return Ok((options.reconcile_moved.then(MoveReport::default),
            options.remove_missing.then(CleanupReport::default)));
    };
    let moved=if options.reconcile_moved {
        let root=options.source_root.context("Reconciliation requires --source-root")?;
        Some(track_reconciliation::reconcile(db,root,tracks,requested,run_id,progress,options.admission,current)?)
    }else{None};
    let cleanup=if options.remove_missing {
        let root=options.source_root.context("Missing cleanup requires --source-root")?;
        Some(if let Some(report)=&moved {
            missing_cleanup::reconcile_protected(db,root,tracks,options.dry_run,
                &report.protected,report.planned.keys().next().map(String::as_str),progress)?
        }else{missing_cleanup::reconcile(db,root,tracks,options.dry_run,progress)?})
    }else{None};
    Ok((moved,cleanup))
}
