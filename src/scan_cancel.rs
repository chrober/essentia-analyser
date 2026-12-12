//! Cooperative local cancellation. The supervisor owns a unique private
//! marker path. The scanner never creates, reads contents of, or removes it.
use anyhow::{bail,Context,Result};
use std::path::{Path,PathBuf};

#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{write!(f,"Feature scan cancelled")}
}
impl std::error::Error for Cancelled {}

pub struct Control {
    path:PathBuf,
    requested:bool,
}
impl Control {
    pub fn new(path:&Path)->Result<Self>{
        let name=path.file_name().context("Cancellation marker must have a filename")?;
        let parent=path.parent().filter(|p|!p.as_os_str().is_empty()).unwrap_or_else(||Path::new("."));
        let parent=std::fs::canonicalize(parent).context("Cancellation marker parent must exist")?;
        if !parent.is_dir(){bail!("Cancellation marker parent must be a directory");}
        let path=parent.join(name);
        match std::fs::symlink_metadata(&path){
            Ok(_)=>bail!("Cancellation marker already exists; choose a fresh per-run path"),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>(),
            Err(e)=>return Err(e).context("Cannot inspect cancellation marker"),
        }
        Ok(Self{path,requested:false})
    }

    pub fn poll(&mut self)->bool{
        if self.requested{return true;}
        match std::fs::symlink_metadata(&self.path){
            Ok(_)=>self.requested=true,
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>(),
            Err(e)=>{
                // Losing the control channel is a reason to stop admission,
                // never a reason to abort transactions or kill active workers.
                eprintln!("WARNING: cancellation marker cannot be checked: {e}; stopping admission");
                self.requested=true;
            }
        }
        self.requested
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn marker_is_per_run_latched_and_never_deleted_by_scanner(){
        let dir=std::env::temp_dir().join(format!("essentia-cancel-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&dir).unwrap();
        let marker=dir.join("stop");
        let mut ctl=Control::new(&marker).unwrap();
        assert!(!ctl.poll());
        std::fs::write(&marker,b"").unwrap();
        assert!(ctl.poll());
        assert!(Control::new(&marker).is_err());
        assert!(marker.exists());
        std::fs::remove_file(&marker).unwrap();
        assert!(ctl.poll());
        std::fs::remove_dir(dir).unwrap();
    }
}
