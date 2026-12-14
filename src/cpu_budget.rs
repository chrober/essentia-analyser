//! Explicit CPU reserve policy. No service discovery or privileged operations.
//! Affinity is a scheduling constraint, not a sandbox against hostile code.
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{collections::BTreeSet, process::{Child, Command, Output, Stdio}, sync::OnceLock};

const AUTO_WORKER_CAP: usize = 8;
type CpuIds = BTreeSet<usize>;

#[derive(Debug, Clone, Serialize)]
pub struct BudgetReport {
    pub requested: String,
    pub inherited_cpu_ids: Option<Vec<usize>>,
    pub inherited_parallelism_estimate: usize,
    pub requested_reserve: usize,
    pub analysis_budget: usize,
    pub planned_cpu_ids: Option<Vec<usize>>,
    pub applied_cpu_ids: Option<Vec<usize>>,
    pub topology_complete: bool,
    pub partial_core_reservation: Option<bool>,
    pub enforcement: &'static str,
    pub dry_run: bool,
    pub planned_workers: usize,
    pub threads_per_worker: usize,
    pub implementation_worker_cap: usize,
}

#[derive(Debug)]
struct Topology {
    // Each group contains the permitted logical siblings of a physical core.
    groups: Vec<CpuIds>,
    complete: bool,
}

struct Platform {
    allowed: Option<CpuIds>,
    topology: Topology,
    mode: &'static str,
}

static ACTIVE: OnceLock<CpuIds> = OnceLock::new();

pub fn explicit_reserve(spec: &str) -> Result<Option<usize>> {
    let lower=spec.to_ascii_lowercase();
    let Some(value)=lower.strip_prefix("auto-") else { return Ok(None) };
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        bail!("--workers auto-N requires a nonnegative decimal integer");
    }
    Ok(Some(value.parse().context("CPU reserve out of range")?))
}

fn budget(capacity: usize, reserve: usize, threads: usize) -> Result<(usize, usize)> {
    if capacity == 0 || reserve >= capacity {
        bail!("CPU reserve {reserve} leaves no analysis capacity (available {capacity})");
    }
    let remaining=capacity-reserve;
    if threads == 0 || threads > remaining {
        bail!("--threads {threads} exceeds or is invalid for analysis budget {remaining}");
    }
    // Existing scanner cannot mix multiple workers with multiple intra-op
    // threads. Honor explicit threads and retain that guard; no autotuning.
    let workers=if threads > 1 { 1 } else { remaining.min(AUTO_WORKER_CAP) };
    Ok((remaining,workers))
}

/// Prefer complete sibling groups. A subset-sum search maximizes the count
/// reserved as whole groups without exceeding N. Stable ordering is only a
/// tie-break, not a claim that one CPU type is universally preferable.
fn select(allowed: &CpuIds, topology: &Topology, reserve: usize) -> Result<(CpuIds, Option<bool>)> {
    if reserve >= allowed.len() { bail!("Reserve exceeds permitted CPU set"); }
    let mut groups=Vec::new();
    let mut seen=CpuIds::new();
    for g in &topology.groups {
        let local:CpuIds=g.intersection(allowed).copied().collect();
        if local.is_empty() { continue; }
        if !seen.is_disjoint(&local) { bail!("Overlapping CPU topology groups"); }
        seen.extend(local.iter().copied());
        groups.push(local);
    }
    let complete=topology.complete && seen==*allowed;
    for id in allowed.difference(&seen) { groups.push(CpuIds::from([*id])); }
    groups.sort_by(|a,b| b.len().cmp(&a.len()).then_with(||b.iter().next_back().cmp(&a.iter().next_back())));
    let mut previous=vec![None;reserve+1];
    let mut reachable=vec![false;reserve+1];
    reachable[0]=true;
    for (i,g) in groups.iter().enumerate() {
        let size=g.len();
        if size>reserve { continue; }
        for n in (size..=reserve).rev() {
            if !reachable[n] && reachable[n-size] {
                reachable[n]=true;
                previous[n]=Some((n-size,i));
            }
        }
    }
    let mut n=(0..=reserve).rev().find(|&n|reachable[n]).unwrap();
    let partial=n!=reserve;
    let mut reserved=CpuIds::new();
    while n>0 {
        let (before,i)=previous[n].context("Invalid CPU topology selection")?;
        reserved.extend(groups[i].iter().copied());
        n=before;
    }
    if reserved.len()<reserve {
        let extra:Vec<_>=allowed.iter().rev().filter(|id|!reserved.contains(*id)).take(reserve-reserved.len()).copied().collect();
        reserved.extend(extra);
    }
    let result=allowed.difference(&reserved).copied().collect();
    Ok((result,complete.then_some(partial)))
}

pub fn configure(spec: &str, threads: usize, dry_run: bool) -> Result<Option<BudgetReport>> {
    let Some(reserve)=explicit_reserve(spec)? else {return Ok(None)};
    let estimate=std::thread::available_parallelism().context("Determine available CPU capacity")?.get();
    let p=native::discover(reserve)?;
    let cap=p.allowed.as_ref().map_or(estimate,|ids|estimate.min(ids.len()));
    let (remaining,workers)=budget(cap,reserve,threads)?;
    let (planned,partial)=match &p.allowed {
        Some(ids)=>{let (chosen,partial)=select(ids,&p.topology,reserve)?;(Some(chosen),partial)},
        None=>(None,None),
    };
    let mut applied=None;
    if !dry_run && reserve>0 {
        if let Some(ids)=&planned {
            native::apply(ids)?;
            native::verify_self(ids)?;
            ACTIVE.set(ids.clone()).map_err(|_|anyhow::anyhow!("CPU reserve already configured"))?;
            applied=Some(ids.iter().copied().collect());
        }
    }
    let enforcement=if reserve==0 {"inherited_only"} else if dry_run && planned.is_some() {"planned_affinity"} else {p.mode};
    Ok(Some(BudgetReport{
        requested:spec.to_owned(), inherited_cpu_ids:p.allowed.map(|x|x.into_iter().collect()),
        inherited_parallelism_estimate:estimate, requested_reserve:reserve,
        analysis_budget:remaining, planned_cpu_ids:planned.map(|x|x.into_iter().collect()),
        applied_cpu_ids:applied, topology_complete:p.topology.complete,
        partial_core_reservation:partial, enforcement,dry_run,planned_workers:workers,
        threads_per_worker:threads,implementation_worker_cap:AUTO_WORKER_CAP,
    }))
}

/// At session creation and track boundaries, detect an unexpected expansion.
/// Verification is sampled, not continuous monitoring.
pub fn verify_self() -> Result<()> {
    if let Some(ids)=ACTIVE.get() { native::verify_self(ids)?; }
    Ok(())
}

pub fn verify_child(child: &Child) -> Result<()> {
    if let Some(ids)=ACTIVE.get() { native::verify_child(child,ids)?; }
    Ok(())
}

/// FFmpeg/ffprobe are external children in the Rust frontend. Preserve the
/// existing output() path unless an explicit hard affinity is active.
pub fn checked_output(command: &mut Command) -> Result<Output> {
    if ACTIVE.get().is_none() { return Ok(command.output()?); }
    verify_self()?;
    let mut child=command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Err(e)=verify_child(&child) {
        let _=child.kill();
        let _=child.wait();
        return Err(e);
    }
    Ok(child.wait_with_output()?)
}

#[cfg(target_os="linux")]
mod native {
    use super::*;
    use std::{fs, io};
    // Dynamically size the kernel affinity mask; avoid CPU_SETSIZE truncation.
    fn get(pid: libc::pid_t) -> Result<CpuIds> {
        let mut words=16usize;
        loop {
            let mut mask=vec![0usize;words];
            let bytes=mask.len()*std::mem::size_of::<usize>();
            let result=unsafe{libc::sched_getaffinity(pid,bytes,mask.as_mut_ptr().cast())};
            if result==0 {
                let ids=(0..words*usize::BITS as usize)
                    .filter(|&i|mask[i/usize::BITS as usize] & (1usize<<(i%usize::BITS as usize))!=0)
                    .collect::<CpuIds>();
                if ids.is_empty(){bail!("Empty Linux CPU affinity");}
                return Ok(ids);
            }
            let err=io::Error::last_os_error();
            if err.raw_os_error()!=Some(libc::EINVAL) || words>=16384 {
                return Err(err).context("sched_getaffinity");
            }
            words*=2;
        }
    }

    fn set(ids:&CpuIds)->Result<()> {
        let top=*ids.last().context("Empty requested affinity")?;
        let mut mask=vec![0usize;(top/usize::BITS as usize+1).max(16)];
        for &id in ids { mask[id/usize::BITS as usize]|=1usize<<(id%usize::BITS as usize); }
        let bytes=mask.len()*std::mem::size_of::<usize>();
        if unsafe{libc::sched_setaffinity(0,bytes,mask.as_ptr().cast())}!=0 {
            return Err(io::Error::last_os_error()).context("sched_setaffinity");
        }
        Ok(())
    }

    fn parse_list(s:&str)->Option<CpuIds> {
        let mut out=CpuIds::new();
        for part in s.trim().split(',') {
            let (lo,hi)=if let Some((a,b))=part.split_once('-') {(a.parse::<usize>().ok()?,b.parse::<usize>().ok()?)}else{let n=part.parse().ok()?;(n,n)};
            if hi<lo || hi>1_048_575 { return None; }
            out.extend(lo..=hi);
        }
        Some(out)
    }

    fn topology(ids:&CpuIds)->Topology {
        let mut groups=Vec::new();
        let mut seen=CpuIds::new();
        for &id in ids {
            if seen.contains(&id){continue;}
            let path=format!("/sys/devices/system/cpu/cpu{id}/topology/thread_siblings_list");
            let Some(siblings)=fs::read_to_string(path).ok().and_then(|s|parse_list(&s)) else {continue};
            let g:CpuIds=siblings.intersection(ids).copied().collect();
            if !g.contains(&id) || !seen.is_disjoint(&g) {return Topology{groups:vec![],complete:false};}
            seen.extend(g.iter().copied());
            groups.push(g);
        }
        Topology{complete:seen==*ids,groups}
    }

    pub(super) fn discover(_:usize)->Result<Platform>{
        let ids=get(0)?;
        Ok(Platform{topology:topology(&ids),allowed:Some(ids),mode:"linux_affinity"})
    }

    pub(super) fn apply(ids:&CpuIds)->Result<()>{
        // Call before progress notifier, sessions and worker construction.
        // Do not race existing unrelated threads in this process.
        if fs::read_dir("/proc/self/task")?.count()!=1 {bail!("CPU reserve must be applied before scanner threads start");}
        if !ids.is_subset(&get(0)?){bail!("Requested CPU affinity would expand inherited set");}
        set(ids)?;
        if get(0)?!=*ids{bail!("Linux CPU affinity differs from requested set");}
        Ok(())
    }

    fn verify_tasks(root:&str,ids:&CpuIds)->Result<()>{
        let mut checked=0;
        for entry in fs::read_dir(root).with_context(||format!("Inspect CPU affinity tasks: {root}"))? {
            let entry=entry?;
            let tid:libc::pid_t=entry.file_name().to_string_lossy().parse()?;
            match get(tid) {
                Ok(actual)=>{if !actual.is_subset(ids){bail!("Thread {tid} escaped CPU reserve");}checked+=1;},
                Err(e) if e.downcast_ref::<io::Error>().is_some_and(|x|x.raw_os_error()==Some(libc::ESRCH))=>continue,
                Err(e)=>return Err(e),
            }
        }
        if checked==0 {bail!("No live threads available for CPU affinity verification");}
        Ok(())
    }
    pub(super) fn verify_self(ids:&CpuIds)->Result<()>{verify_tasks("/proc/self/task",ids)}
    pub(super) fn verify_child(child:&Child,ids:&CpuIds)->Result<()>{verify_tasks(&format!("/proc/{}/task",child.id()),ids)}
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{ffi::c_void,io,os::windows::io::AsRawHandle};
    type Handle=*mut c_void;
    #[repr(C)]
    struct GroupAffinity { mask:usize, group:u16, reserved:[u16;3] }
    #[link(name="kernel32")]
    extern "system" {
        fn GetCurrentProcess()->Handle;
        fn GetCurrentThread()->Handle;
        fn GetThreadGroupAffinity(thread:Handle,affinity:*mut GroupAffinity)->i32;
        fn GetActiveProcessorGroupCount()->u16;
        fn GetProcessAffinityMask(process:Handle,process_mask:*mut usize,system_mask:*mut usize)->i32;
        fn SetProcessAffinityMask(process:Handle,mask:usize)->i32;
        fn GetLogicalProcessorInformationEx(relationship:u32,buffer:*mut c_void,length:*mut u32)->i32;
    }

    fn ids(mask:usize)->CpuIds {
        (0..usize::BITS as usize).filter(|&n|mask&(1usize<<n)!=0).collect()
    }
    fn get(handle:Handle)->Result<CpuIds>{
        let(mut own,mut system)=(0usize,0usize);
        if unsafe{GetProcessAffinityMask(handle,&mut own,&mut system)}==0 {
            return Err(io::Error::last_os_error()).context("GetProcessAffinityMask");
        }
        if own==0 || own & !system !=0 {bail!("Invalid Windows process affinity mask");}
        Ok(ids(own))
    }

    fn current_thread_ids()->Result<CpuIds>{
        let mut group=GroupAffinity{mask:0,group:0,reserved:[0;3]};
        if unsafe{GetThreadGroupAffinity(GetCurrentThread(),&mut group)}==0 {
            return Err(io::Error::last_os_error()).context("GetThreadGroupAffinity");
        }
        if group.group!=0 || group.mask==0 {bail!("Unexpected Windows thread group affinity");}
        Ok(ids(group.mask))
    }
    fn inherited_ids()->Result<CpuIds>{
        let process=get(unsafe{GetCurrentProcess()})?;
        let thread=current_thread_ids()?;
        let allowed:CpuIds=process.intersection(&thread).copied().collect();
        if allowed.is_empty(){bail!("Empty inherited Windows thread/process affinity intersection");}
        Ok(allowed)
    }

    // RelationProcessorCore variable-length records; parse only a single
    // group on supported 64-bit Windows. Fall back to unknown topology if
    // the API/record layout is unavailable, not to an invented SMT mapping.
    fn topology(allowed:&CpuIds)->Topology{
        let unknown=||Topology{groups:vec![],complete:false};
        if usize::BITS!=64{return unknown();}
        let mut len=0u32;
        unsafe{GetLogicalProcessorInformationEx(0,std::ptr::null_mut(),&mut len)};
        if len==0 || len>4*1024*1024{return unknown();}
        let mut buf=vec![0u64;(len as usize+7)/8];
        if unsafe{GetLogicalProcessorInformationEx(0,buf.as_mut_ptr().cast(),&mut len)}==0{return unknown();}
        let bytes=unsafe{std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(),len as usize)};
        let mut offset=0usize;
        let mut groups=Vec::new();
        let mut seen=CpuIds::new();
        while offset<bytes.len(){
            let Some(header)=bytes.get(offset..offset+8) else{return unknown()};
            let kind=u32::from_ne_bytes(header[..4].try_into().unwrap());
            let size=u32::from_ne_bytes(header[4..8].try_into().unwrap()) as usize;
            if size<48 || kind!=0{return unknown();}
            let Some(r)=bytes.get(offset..offset+size) else{return unknown()};
            let count=u16::from_ne_bytes(r[30..32].try_into().unwrap());
            let group=u16::from_ne_bytes(r[40..42].try_into().unwrap());
            if count!=1 || group!=0{return unknown();}
            let mask=u64::from_ne_bytes(r[32..40].try_into().unwrap()) as usize;
            let g:CpuIds=ids(mask).intersection(allowed).copied().collect();
            if !seen.is_disjoint(&g){return unknown();}
            seen.extend(g.iter().copied());
            if !g.is_empty(){groups.push(g);}
            offset+=size;
        }
        Topology{groups,complete:seen==*allowed}
    }
    pub(super) fn discover(reserve:usize)->Result<Platform>{
        if unsafe{GetActiveProcessorGroupCount()}!=1 {
            if reserve>0 {bail!("Hard CPU reserve on multi-group Windows is not yet supported; use an externally constrained single-group host or fixed workers");}
            return Ok(Platform{allowed:None,topology:Topology{groups:vec![],complete:false},mode:"inherited_only"});
        }
        let allowed=inherited_ids()?;
        Ok(Platform{topology:topology(&allowed),allowed:Some(allowed),mode:"windows_process_affinity"})
    }
    pub(super) fn apply(ids:&CpuIds)->Result<()>{
        let process=unsafe{GetCurrentProcess()};
        if !ids.is_subset(&inherited_ids()?){bail!("Requested CPU affinity would expand inherited set");}
        let mask=ids.iter().fold(0usize,|m,&n|m|(1usize<<n));
        if unsafe{SetProcessAffinityMask(process,mask)}==0{
            return Err(io::Error::last_os_error()).context("SetProcessAffinityMask");
        }
        if get(process)?!=*ids{bail!("Windows CPU affinity differs from requested set");}
        Ok(())
    }
    pub(super) fn verify_self(ids:&CpuIds)->Result<()>{
        if !get(unsafe{GetCurrentProcess()})?.is_subset(ids) || !current_thread_ids()?.is_subset(ids){bail!("Scanner escaped CPU reserve");}
        Ok(())
    }
    pub(super) fn verify_child(child:&Child,ids:&CpuIds)->Result<()>{
        if !get(child.as_raw_handle().cast())?.is_subset(ids){bail!("Native child escaped CPU reserve");}
        Ok(())
    }
}

#[cfg(not(any(windows,target_os="linux")))]
mod native{
    use super::*;
    pub(super) fn discover(reserve:usize)->Result<Platform>{
        if !cfg!(target_os="macos") && reserve>0{bail!("CPU reserve not supported on this platform");}
        Ok(Platform{allowed:None,topology:Topology{groups:vec![],complete:false},mode:"parallelism_budget_only"})
    }
    pub(super) fn apply(_: &CpuIds)->Result<()>{bail!("Hard CPU affinity not supported")}
    pub(super) fn verify_self(_: &CpuIds)->Result<()>{bail!("Hard CPU affinity not supported")}
    pub(super) fn verify_child(_: &Child,_: &CpuIds)->Result<()>{bail!("Hard CPU affinity not supported")}
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn parser_and_budget(){
        for (s,n) in [("auto-0",0),("auto-1",1),("AUTO-2",2)]{assert_eq!(explicit_reserve(s).unwrap(),Some(n));}
        for s in ["auto-","auto--1","auto-+1","auto-1.0","auto-99999999999999999999999999999999"]{assert!(explicit_reserve(s).is_err());}
        assert_eq!(explicit_reserve("auto").unwrap(),None);
        assert_eq!(explicit_reserve("3").unwrap(),None);
        assert_eq!(budget(4,1,1).unwrap(),(3,3));
        assert_eq!(budget(128,2,1).unwrap(),(126,8));
        assert_eq!(budget(4,1,2).unwrap(),(3,1));
        assert!(budget(4,4,1).is_err());
        assert!(budget(4,3,2).is_err());
        assert!(budget(4,0,0).is_err());
    }
    #[test]
    fn select_noncontiguous_and_whole_siblings(){
        let ids=CpuIds::from([1,4,8,11,14,17]);
        let t=Topology{groups:vec![CpuIds::from([1,11]),CpuIds::from([4,14]),CpuIds::from([8,17])],complete:true};
        let (selected,partial)=select(&ids,&t,2).unwrap();
        assert_eq!(selected.len(),4);assert_eq!(partial,Some(false));
        assert!(selected.is_subset(&ids));
        for group in &t.groups{assert!(group.is_subset(&selected)||group.is_disjoint(&selected));}
        let (selected,partial)=select(&ids,&t,1).unwrap();
        assert_eq!(selected.len(),5);assert_eq!(partial,Some(true));
        assert_eq!(select(&ids,&t,0).unwrap().0,ids);
        let unknown=Topology{groups:vec![],complete:false};
        assert_eq!(select(&ids,&unknown,3).unwrap().1,None);
        assert!(select(&ids,&unknown,6).is_err());
    }
    #[test]
    fn dry_run_does_not_apply_affinity(){
        let before=native::discover(0).unwrap().allowed;
        let report=configure("auto-0",1,true).unwrap().unwrap();
        assert!(report.applied_cpu_ids.is_none());
        assert!(ACTIVE.get().is_none());
        assert_eq!(native::discover(0).unwrap().allowed,before);
    }
}
