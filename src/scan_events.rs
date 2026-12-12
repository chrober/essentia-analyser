//! Versioned, best-effort progress snapshots, independent of console verbosity.
//! Only the coordinator publishes events; analysis workers never perform I/O
//! to the Lyrion notification endpoint.
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Counters {
    pub catalog_tracks: usize,
    pub checked: usize,
    pub selected: usize,
    pub analyzed: usize,
    pub up_to_date: usize,
    pub retained_failed: usize,
    pub retained_unverified: usize,
    pub selection_skipped: usize,
    pub warned: usize,
    pub failed: usize,
    pub missing: usize,
    pub decoder_rejected: usize,
    pub workers: usize,
    pub limit_reached: bool,
    pub cancelled: bool,
}
impl Counters {
    pub fn retained(self) -> usize { self.up_to_date + self.retained_failed + self.retained_unverified }
    pub fn errors(self) -> usize { self.failed + self.missing }
}

#[derive(Clone, Debug, Serialize)]
struct Event {
    protocol_version: u32,
    run_id: String,
    sequence: u64,
    state: &'static str,
    phase: &'static str,
    dry_run: bool,
    elapsed_seconds: u64,
    counters: Option<Counters>,
    manifest_checked: Option<usize>,
    manifest_total: Option<usize>,
    last_completed_track: Option<String>,
    last_completed_track_truncated: bool,
}

#[derive(Default)]
struct Mailbox {
    latest: Option<Event>,
    closed: bool,
}

struct Notifier {
    mailbox: Arc<(Mutex<Mailbox>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl Notifier {
    fn new(port: u16) -> Result<Self> {
        if port == 0 { bail!("--lms-notify-port must be positive"); }
        let mailbox = Arc::new((Mutex::new(Mailbox::default()), Condvar::new()));
        let target = Arc::clone(&mailbox);
        let worker = thread::Builder::new().name("lms-progress".into()).spawn(move || {
            // Fixed numeric loopback only. No environment proxies, redirects,
            // external DNS or arbitrary endpoint/command supplied by tracks.
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(2)))
                .build().into();
            let url = format!("http://127.0.0.1:{port}/jsonrpc.js");
            let mut previously_failed = false;
            loop {
                let event = {
                    let (lock, wake) = &*target;
                    let Ok(state) = lock.lock() else { return; };
                    let Ok(mut state) = wake.wait_while(state, |s| s.latest.is_none() && !s.closed) else { return; };
                    match state.latest.take() {
                        Some(event) => event,
                        None => return,
                    }
                };
                let failed = send(&agent,&url,&event).is_err();
                if failed && !previously_failed {
                    eprintln!("WARNING: Lyrion progress delivery unavailable; analysis continues");
                }
                previously_failed = failed;
            }
        }).context("Cannot start optional Lyrion progress sender")?;
        Ok(Self { mailbox, worker: Some(worker) })
    }

    fn publish(&self, event: Event) {
        let (lock, wake) = &*self.mailbox;
        if let Ok(mut state) = lock.lock() {
            if !state.closed {
                // Latest-value channel: slow consumers cannot accumulate a
                // backlog, and terminal snapshots replace pending updates.
                state.latest = Some(event);
                wake.notify_one();
            }
        }
    }

    fn close(&mut self) {
        let (lock, wake) = &*self.mailbox;
        if let Ok(mut state) = lock.lock() {
            state.closed = true;
            wake.notify_one();
        }
        // At most an active request plus the latest pending snapshot. Each
        // request has a two-second global timeout, including response body.
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}
impl Drop for Notifier {
    fn drop(&mut self) { self.close(); }
}

fn rpc_payload(event: &Event) -> Result<String> {
    Ok(serde_json::json!({
        "id": event.sequence, "method": "slim.request",
        "params": ["", ["essentiaguidance", "analyser", "act:update",
            format!("event:{}", serde_json::to_string(event)?)]]
    }).to_string())
}

fn send(agent: &ureq::Agent, url: &str, event: &Event) -> Result<()> {
    let mut response = agent.post(url)
        .header("Content-Type","application/json")
        .send(rpc_payload(event)?.as_str())?;
    if !response.status().is_success() { bail!("Non-success HTTP response"); }
    // A JSON-RPC error can be returned with HTTP 200. Do not equate transport
    // success with receiver acknowledgement. Bound untrusted response data.
    let mut bytes = Vec::new();
    use std::io::Read;
    response.body_mut().as_reader().take(16385).read_to_end(&mut bytes)?;
    if bytes.len() > 16384 { bail!("Oversized Lyrion response"); }
    let body: serde_json::Value = serde_json::from_slice(&bytes)?;
    if body.get("error").is_some_and(|e| !e.is_null())
        || body.get("result").is_none_or(|r| r.is_null())
        || body.get("id").and_then(|id| id.as_u64()) != Some(event.sequence) {
        bail!("Lyrion did not acknowledge progress event");
    }
    Ok(())
}

pub struct ScanEvents {
    snapshot: Event,
    started: Instant,
    last_emit: Option<Instant>,
    file: Option<File>,
    notifier: Option<Notifier>,
}

impl ScanEvents {
    pub fn new(path: Option<&Path>, port: Option<u16>, run_id: Option<&str>, dry_run: bool) -> Result<Option<Self>> {
        if path.is_none() && port.is_none() { return Ok(None); }
        let id = run_id.map(str::to_owned).unwrap_or_else(|| format!("{}-{}",
            std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()));
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            bail!("Invalid progress run ID; use 1..128 ASCII letters, digits, hyphens or underscores");
        }
        if port.is_some() && run_id.is_none() { bail!("Lyrion notifications require --progress-run-id"); }
        if port == Some(0) { bail!("--lms-notify-port must be positive"); }
        let file = path.map(|p| OpenOptions::new().write(true).create_new(true).open(p)
            .with_context(|| format!("Cannot create new progress event file {}",p.display()))).transpose()?;
        let notifier = port.map(Notifier::new).transpose()?;
        Ok(Some(Self {
            snapshot: Event {
                protocol_version: 1, run_id: id, sequence: 0,
                state: "running", phase: "initializing", dry_run,
                elapsed_seconds: 0, counters: None, manifest_checked: None,
                manifest_total: None, last_completed_track: None,
                last_completed_track_truncated: false,
            },
            started: Instant::now(), last_emit: None, file, notifier,
        }))
    }

    pub fn phase(&mut self, phase: &'static str) {
        self.snapshot.phase = phase;
        self.emit(true);
    }

    pub fn manifest(&mut self, checked: usize, total: usize, force: bool) {
        self.snapshot.manifest_checked = Some(checked);
        self.snapshot.manifest_total = Some(total);
        self.emit(force);
    }

    pub fn completed_track(&mut self, track: &str) {
        let end = track.char_indices().map(|(i,_)|i).take_while(|i|*i<=4096).last().unwrap_or(0);
        let end = if track.len() <= 4096 { track.len() } else { end };
        self.snapshot.last_completed_track = Some(track[..end].to_owned());
        self.snapshot.last_completed_track_truncated = end != track.len();
    }

    pub fn update(&mut self, counters: Counters, force: bool) {
        self.snapshot.counters = Some(counters);
        self.emit(force);
    }

    fn emit(&mut self, force: bool) {
        let now = Instant::now();
        if !force && self.last_emit.is_some_and(|last| now.duration_since(last)<Duration::from_secs(2)) { return; }
        self.last_emit = Some(now);
        self.snapshot.sequence += 1;
        self.snapshot.elapsed_seconds = self.started.elapsed().as_secs();
        if let Some(file) = &mut self.file {
            let result = serde_json::to_vec(&self.snapshot).map_err(std::io::Error::other)
                .and_then(|mut data| { data.push(b'\n'); file.write_all(&data)?; file.flush() });
            if result.is_err() {
                eprintln!("WARNING: progress event file write failed; analysis continues");
                self.file = None;
            }
        }
        if let Some(notifier) = &self.notifier { notifier.publish(self.snapshot.clone()); }
    }

    pub fn finish(&mut self, state: &'static str) {
        self.snapshot.state = state;
        self.snapshot.phase = "finished";
        self.emit(true);
        if let Some(mut notifier) = self.notifier.take() { notifier.close(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jsonl_events_are_throttled_and_terminal_is_not_suppressed() {
        let path = std::env::temp_dir().join(format!("essentia-events-{}-{}.jsonl",std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        let mut events = ScanEvents::new(Some(&path),None,Some("fixture"),false).unwrap().unwrap();
        assert!(ScanEvents::new(Some(&path),None,None,false).is_err());
        events.phase("analysing");
        events.completed_track("Artist/\"<track>\".mp3");
        events.update(Counters { analyzed:1, warned:1, ..Counters::default() },false);
        events.finish("completed");
        let text = std::fs::read_to_string(&path).unwrap();
        let rows: Vec<serde_json::Value> = text.lines().map(|s|serde_json::from_str(s).unwrap()).collect();
        assert_eq!(rows.len(),2);
        assert_eq!(rows[1]["sequence"],2);
        assert_eq!(rows[1]["state"],"completed");
        assert_eq!(rows[1]["counters"]["analyzed"],1);
        assert_eq!(rows[1]["last_completed_track"],"Artist/\"<track>\".mp3");
        let rpc: serde_json::Value = serde_json::from_str(&rpc_payload(&events.snapshot).unwrap()).unwrap();
        let payload = rpc["params"][1][3].as_str().unwrap().strip_prefix("event:").unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(payload).unwrap(),rows[1]);
        drop(events);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn invalid_ids_and_unbound_notifications_fail_before_opening_outputs() {
        assert!(ScanEvents::new(None,Some(9000),None,false).is_err());
        assert!(ScanEvents::new(None,Some(0),Some("fixture"),false).is_err());
        assert!(ScanEvents::new(None,Some(9000),Some("bad:id"),false).is_err());
    }
    #[test]
    fn loopback_jsonrpc_delivers_terminal_snapshot() {
        use std::{io::{BufRead,BufReader,Read},net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let deadline = Instant::now()+Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((s,_))=>break s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock && Instant::now()<deadline =>
                        thread::sleep(Duration::from_millis(10)),
                    Err(e)=>panic!("{e}"),
                }
            };
            stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /jsonrpc.js HTTP/1.1"));
            let mut len=0;
            loop {
                line.clear(); reader.read_line(&mut line).unwrap();
                if line.trim().is_empty(){break;}
                if let Some((name,value))=line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length"){len=value.trim().parse().unwrap();}
                }
            }
            assert!(len>0 && len<16384);
            let mut body=vec![0;len]; reader.read_exact(&mut body).unwrap();
            let rpc:serde_json::Value=serde_json::from_slice(&body).unwrap();
            let event:serde_json::Value=serde_json::from_str(rpc["params"][1][3].as_str().unwrap().strip_prefix("event:").unwrap()).unwrap();
            assert_eq!(rpc["params"][1][0],"essentiaguidance");
            assert_eq!(event["run_id"],"test-run");
            assert_eq!(event["state"],"completed");
            let reply=serde_json::json!({"id":rpc["id"],"result":{"accepted":1}}).to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",reply.len(),reply).unwrap();
        });
        let mut events=ScanEvents::new(None,Some(port),Some("test-run"),false).unwrap().unwrap();
        events.finish("completed");
        server.join().unwrap();
    }
}
