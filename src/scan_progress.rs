//! Console presentation only. Never controls diagnostics capture, persistence,
//! selection, worker scheduling, feature identity, stdout JSON or exit status.
use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ProgressMode {
    #[default]
    Detailed,
    Status,
    Quiet,
}

impl ProgressMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Detailed => "detailed",
            Self::Status => "status",
            Self::Quiet => "quiet",
        }
    }
}

/// A single coordinator owns this renderer. No additional background threads
/// or pre-scan catalog traversal are needed. Redirected streams are line-based;
/// legacy native workers may write directly to stderr, so disable inline
/// rendering when their output cannot be coordinated.
pub struct ScanProgress {
    mode: ProgressMode,
    inline: bool,
    last_update: Option<Instant>,
    line_width: usize,
    events: Option<crate::scan_events::ScanEvents>,
    cancel: Option<crate::scan_cancel::Control>,
    cancelling: bool,
}

impl ScanProgress {
    pub fn new(mode: ProgressMode, allow_inline: bool) -> Self {
        Self::with_terminal(mode, allow_inline && io::stderr().is_terminal())
    }

    fn with_terminal(mode: ProgressMode, terminal: bool) -> Self {
        Self {
            mode,
            inline: mode == ProgressMode::Status && terminal,
            last_update: None,
            line_width: 0,
            events: None,
            cancel: None,
            cancelling: false,
        }
    }

    pub fn mode(&self) -> ProgressMode { self.mode }
    pub fn detailed(&self) -> bool { self.mode == ProgressMode::Detailed }
    pub fn status_mode(&self) -> bool { self.mode == ProgressMode::Status }
    pub fn has_events(&self) -> bool { self.events.is_some() }
    pub fn has_cancel(&self) -> bool { self.cancel.is_some() }
    pub fn set_cancel(&mut self,control:crate::scan_cancel::Control){self.cancel=Some(control);}
    pub fn poll_cancel(&mut self)->bool{
        if self.cancelling{return true;}
        if self.cancel.as_mut().is_some_and(|c|c.poll()){
            self.cancelling=true;
            self.event_phase("cancelling");
            self.message(format_args!("CANCELLING: no new tracks will be admitted; draining active analyses"));
        }
        self.cancelling
    }
    pub fn check_cancel(&mut self)->anyhow::Result<()>{
        if self.poll_cancel(){return Err(crate::scan_cancel::Cancelled.into());}
        Ok(())
    }
    pub fn set_events(&mut self, events: Option<crate::scan_events::ScanEvents>) { self.events = events; }
    pub fn event_phase(&mut self, phase: &'static str) {
        if let Some(events) = &mut self.events { events.phase(phase); }
    }
    pub fn event_manifest(&mut self, checked: usize,total: usize,force: bool) {
        if let Some(events) = &mut self.events { events.manifest(checked,total,force); }
    }
    pub fn event_counters(&mut self,counters: crate::scan_events::Counters,force: bool) {
        if let Some(events) = &mut self.events { events.update(counters,force); }
    }
    pub fn completed_track(&mut self,track: &str) {
        if let Some(events) = &mut self.events { events.completed_track(track); }
    }
    pub fn terminal_event(&mut self,state: &'static str) {
        self.finish();
        if let Some(mut events) = self.events.take() { events.finish(state); }
    }

    /// The caller can avoid constructing long diagnostic strings in quiet or
    /// status modes. Essential error and explicitly requested preview lines
    /// use message() regardless of mode.
    pub fn detail(&mut self, args: std::fmt::Arguments<'_>) {
        if self.detailed() { self.message(args); }
    }

    pub fn message(&mut self, args: std::fmt::Arguments<'_>) {
        let mut out = io::stderr().lock();
        let _ = self.message_to(&mut out, args);
    }

    fn message_to(&mut self, out: &mut impl Write, args: std::fmt::Arguments<'_>) -> io::Result<()> {
        self.clear_line(out)?;
        writeln!(out, "{args}")?;
        out.flush()
    }

    pub fn phase(&mut self, args: std::fmt::Arguments<'_>) {
        if self.mode != ProgressMode::Quiet {
            self.message(args);
            self.last_update = None;
        }
    }

    /// Compact status messages are numeric/ASCII and never contain track paths.
    /// Manifest validation can also emit occasional detailed-mode updates.
    pub fn update(&mut self, args: std::fmt::Arguments<'_>, force: bool, manifest: bool) {
        let mut out = io::stderr().lock();
        let _ = self.update_to(&mut out, Instant::now(), args, force, manifest);
    }

    fn update_to(
        &mut self, out: &mut impl Write, now: Instant,
        args: std::fmt::Arguments<'_>, force: bool, manifest: bool,
    ) -> io::Result<()> {
        if self.mode == ProgressMode::Quiet || (self.detailed() && !manifest) { return Ok(()); }
        let interval = if self.inline { Duration::from_millis(250) } else { Duration::from_secs(5) };
        if !force && self.last_update.is_some_and(|last| now.saturating_duration_since(last) < interval) {
            return Ok(());
        }
        let text = args.to_string();
        if self.inline {
            write!(out, "\r{text}")?;
            let padding = self.line_width.saturating_sub(text.len());
            if padding > 0 { write!(out, "{:padding$}", "")?; }
            self.line_width = text.len().max(self.line_width);
        } else {
            writeln!(out, "{text}")?;
        }
        self.last_update = Some(now);
        out.flush()
    }

    fn clear_line(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.line_width > 0 {
            write!(out, "\r{:width$}\r", "", width = self.line_width)?;
            self.line_width = 0;
        }
        Ok(())
    }

    pub fn finish(&mut self) {
        if self.line_width > 0 {
            let mut out = io::stderr().lock();
            let _ = writeln!(out);
            let _ = out.flush();
            self.line_width = 0;
        }
    }
}

impl Drop for ScanProgress {
    fn drop(&mut self) { self.finish(); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirected_status_is_throttled_and_has_no_terminal_control_codes() {
        let mut p = ScanProgress::with_terminal(ProgressMode::Status, false);
        let mut out = Vec::new();
        let start = Instant::now();
        p.update_to(&mut out, start, format_args!("first"), false, false).unwrap();
        p.update_to(&mut out, start + Duration::from_secs(1), format_args!("hidden"), false, false).unwrap();
        p.update_to(&mut out, start + Duration::from_secs(5), format_args!("second"), false, false).unwrap();
        p.update_to(&mut out, start + Duration::from_secs(5), format_args!("final"), true, false).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "first\nsecond\nfinal\n");
    }

    #[test]
    fn inline_status_clears_before_errors_and_does_not_repeat_longer_text() {
        let mut p = ScanProgress::with_terminal(ProgressMode::Status, true);
        let mut out = Vec::new();
        let now = Instant::now();
        p.update_to(&mut out, now, format_args!("long status"), false, false).unwrap();
        p.update_to(&mut out, now + Duration::from_millis(250), format_args!("short"), false, false).unwrap();
        p.message_to(&mut out, format_args!("ERROR message")).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "\rlong status\rshort      \r           \rERROR message\n");
        assert_eq!(p.line_width, 0);
    }

    #[test]
    fn quiet_suppresses_progress_but_not_essential_messages() {
        let mut p = ScanProgress::with_terminal(ProgressMode::Quiet, true);
        let mut out = Vec::new();
        p.update_to(&mut out, Instant::now(), format_args!("not shown"), true, true).unwrap();
        p.message_to(&mut out, format_args!("failure")).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "failure\n");
    }

    #[test]
    fn detailed_keeps_manifest_progress_without_compact_scan_status() {
        let mut p = ScanProgress::with_terminal(ProgressMode::Detailed, true);
        let mut out = Vec::new();
        let now = Instant::now();
        p.update_to(&mut out, now, format_args!("not shown"), true, false).unwrap();
        p.update_to(&mut out, now, format_args!("manifest 1/2"), true, true).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "manifest 1/2\n");
    }
}
