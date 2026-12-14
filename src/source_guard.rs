//! Conservative per-file source-stability guard for scanner persistence.
//! This compares the SHA-256 of original bytes BEFORE decoding to the
//! SHA-256 already recorded by the analyser AFTER decoding, and requires
//! stable file identity/stat on both sides. No additional post-hash pass.
//! It is NOT an atomic filesystem snapshot or a host scan-generation token.
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::Read,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn read(meta: &Metadata) -> Result<Self> {
        if !meta.is_file() { bail!("Source is not a regular audio file"); }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified().context("Source modification timestamp unavailable")?,
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }

    fn verify_scan_stat(&self, expected: Option<(i64, i64)>) -> Result<()> {
        if let Some((size, ns)) = expected {
            let modified_ns = self.modified.duration_since(UNIX_EPOCH)
                .context("Source timestamp precedes Unix epoch")?.as_nanos();
            if i64::try_from(self.len).ok() != Some(size)
                || i64::try_from(modified_ns).ok() != Some(ns)
            {
                bail!("Source changed after scan task was admitted");
            }
        }
        Ok(())
    }
}

/// Evidence is local to a single in-flight analysis, never persisted as
/// a cross-database generation or a permanent attestation token.
pub(crate) struct SourceEvidence {
    path: PathBuf,
    canonical: PathBuf,
    stamp: FileStamp,
    before_sha256: String,
}

/// Counts explicit API calls, not physical I/O requests or SMB round trips.
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct OperationMetrics {
    pub calls: usize,
    pub seconds: f64,
}

impl OperationMetrics {
    fn add(&mut self, other: Self) {
        self.calls += other.calls;
        self.seconds += other.seconds;
    }
}

#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct SourceFsMetrics {
    pub open: OperationMetrics,
    pub handle_metadata: OperationMetrics,
    pub path_metadata: OperationMetrics,
    pub canonicalize: OperationMetrics,
    #[cfg(windows)]
    pub identity_open: OperationMetrics,
    #[cfg(windows)]
    pub file_identity: OperationMetrics,
    #[cfg(windows)]
    pub handle_final_path: OperationMetrics,
}

impl SourceFsMetrics {
    pub(crate) fn add(&mut self, other: Self) {
        self.open.add(other.open);
        self.handle_metadata.add(other.handle_metadata);
        self.path_metadata.add(other.path_metadata);
        self.canonicalize.add(other.canonicalize);
        #[cfg(windows)]
        {
            self.identity_open.add(other.identity_open);
            self.file_identity.add(other.file_identity);
            self.handle_final_path.add(other.handle_final_path);
        }
    }
}

fn measured_operation<T>(metrics: Option<&mut OperationMetrics>, f: impl FnOnce() -> T) -> T {
    if let Some(metrics) = metrics {
        metrics.calls += 1;
        measured(Some(&mut metrics.seconds), f)
    } else {
        f()
    }
}

/// Actual logical bytes read, not physical storage or network traffic.
#[derive(Debug, Default)]
pub(crate) struct SourceReadMetrics {
    pub bytes_read: u64,
    pub read_seconds: f64,
    pub sha256_seconds: f64,
    pub fs: SourceFsMetrics,
}

fn measured<T>(seconds: Option<&mut f64>, f: impl FnOnce() -> T) -> T {
    if let Some(seconds) = seconds {
        let started = Instant::now();
        let result = f();
        *seconds += started.elapsed().as_secs_f64();
        result
    } else {
        f()
    }
}

/// The same open handle remains available until the post-read guard.
struct PendingSource {
    file: File,
    path: PathBuf,
    stamp: FileStamp,
    canonical: PathBuf,
    hasher: Sha256,
}

impl PendingSource {
    fn check_after_read(&self, mut metrics: Option<&mut SourceReadMetrics>) -> Result<()> {
        if FileStamp::read(&measured_operation(
                metrics.as_deref_mut().map(|m| &mut m.fs.handle_metadata), || self.file.metadata())?)? != self.stamp
            || FileStamp::read(&measured_operation(
                metrics.as_deref_mut().map(|m| &mut m.fs.path_metadata), || fs::metadata(&self.path))?)? != self.stamp
            || measured_operation(metrics.as_deref_mut().map(|m| &mut m.fs.canonicalize),
                || fs::canonicalize(&self.path))? != self.canonical
        {
            bail!("Audio source changed while hashing before decode");
        }
        Ok(())
    }

    fn digest(&mut self, metrics: Option<&mut SourceReadMetrics>) -> String {
        measured(metrics.map(|m| &mut m.sha256_seconds),
            || format!("{:x}", std::mem::take(&mut self.hasher).finalize()))
    }
}

/// Diagnostic candidate only. No deferred consumer or database write follows.
/// Compare the full digest, then check the open handle and current path once
/// at the final checkpoint, even for mismatching content. Unlike the
/// baseline's two adjacent path observations, this has one post-read
/// observation. Neither version provides an atomic filesystem snapshot.
pub(crate) fn probe_coalesced_hash(
    path: &Path, state: (i64, i64), expected_hash: &str, metrics: &mut SourceReadMetrics,
) -> Result<bool> {
    let mut pending = SourceEvidence::read_pending(path, Some(state), Some(metrics))?;
    let matches = pending.digest(Some(metrics)) == expected_hash;
    pending.check_after_read(Some(metrics))?;
    Ok(matches)
}

/// Experimental Windows-only checkpoint. Reopen the current path for
/// attributes, reject leaf reparse points, and compare the actual file IDs.
/// Derive the final canonical name from that same handle rather than opening
/// the path separately for metadata and canonicalization. The original
/// handle remains alive. No persistent IDs or cross-track cache.
/// Unsupported file-ID queries fail the diagnostic, never silently match.
#[cfg(windows)]
pub(crate) fn probe_handle_identity_hash(
    path: &Path, state: (i64, i64), expected_hash: &str, metrics: &mut SourceReadMetrics,
) -> Result<bool> {
    let mut pending = SourceEvidence::read_pending(path, Some(state), Some(metrics))?;
    let matches = pending.digest(Some(metrics)) == expected_hash;
    pending.check_windows_identity(&mut metrics.fs)?;
    Ok(matches)
}

/// Explicit legacy API diagnostic, not an automatic fallback.
#[cfg(windows)]
pub(crate) fn probe_legacy_identity_hash(
    path: &Path, state: (i64, i64), expected_hash: &str, metrics: &mut SourceReadMetrics,
) -> Result<bool> {
    let mut pending = SourceEvidence::read_pending(path, Some(state), Some(metrics))?;
    let matches = pending.digest(Some(metrics)) == expected_hash;
    pending.check_windows_identity_with(&mut metrics.fs, windows_identity::legacy_file_id)?;
    Ok(matches)
}

#[cfg(windows)]
impl PendingSource {
    fn check_windows_identity(&self, metrics: &mut SourceFsMetrics) -> Result<()> {
        self.check_windows_identity_with(metrics, windows_identity::file_id)
    }

    fn check_windows_identity_with<T: PartialEq>(
        &self, metrics: &mut SourceFsMetrics, query: impl Fn(&File) -> Result<T>,
    ) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_READ_ATTRIBUTES, FILE_SHARE_READ|WRITE|DELETE, and
        // FILE_FLAG_OPEN_REPARSE_POINT. No new write/rename exclusion.
        let current = measured_operation(Some(&mut metrics.identity_open), || {
            fs::OpenOptions::new().access_mode(0x80).share_mode(7)
                .custom_flags(0x0020_0000).open(&self.path)
        }).context("Cannot reopen current source for identity verification")?;
        let original_meta = measured_operation(Some(&mut metrics.handle_metadata), || self.file.metadata())?;
        let current_meta = measured_operation(Some(&mut metrics.handle_metadata), || current.metadata())?;
        if crate::library_discovery::is_link(&original_meta)
            || crate::library_discovery::is_link(&current_meta)
            || FileStamp::read(&original_meta)? != self.stamp
            || FileStamp::read(&current_meta)? != self.stamp
        {
            bail!("Audio source changed or became a reparse point");
        }
        let original_id = measured_operation(Some(&mut metrics.file_identity),
            || query(&self.file))?;
        let current_id = measured_operation(Some(&mut metrics.file_identity),
            || query(&current))?;
        if original_id != current_id {
            bail!("Audio source file identity changed after hashing");
        }
        let final_path = measured_operation(Some(&mut metrics.handle_final_path),
            || windows_identity::final_path(&current))?;
        if final_path != self.canonical {
            bail!("Audio source resolved path changed after hashing");
        }
        Ok(())
    }
}

#[cfg(windows)]
mod windows_identity {
    use super::*;
    use std::{ffi::{c_void, OsString}, mem::{size_of, MaybeUninit},
        os::windows::{ffi::OsStringExt, io::AsRawHandle}};

    // FILE_ID_INFO: ULONGLONG VolumeSerialNumber + FILE_ID_128.
    // FileIdInfo = 18. Compare IDs only while both handles are open.
    #[repr(C)]
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct FileId {
        volume_serial: u64,
        identifier: [u8; 16],
    }

    // BY_HANDLE_FILE_INFORMATION contains thirteen DWORDs; FILETIME is
    // two DWORDs, with four-byte alignment. No pointer-sized members.
    #[repr(C)]
    struct LegacyInfo {
        attributes: u32,
        creation_time: [u32; 2],
        last_access_time: [u32; 2],
        last_write_time: [u32; 2],
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        number_of_links: u32,
        index_high: u32,
        index_low: u32,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct LegacyFileId {
        volume_serial: u32,
        index: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            file: *mut c_void, info: *mut LegacyInfo,
        ) -> i32;
        fn GetFileInformationByHandleEx(
            file: *mut c_void, class: i32, info: *mut c_void, size: u32,
        ) -> i32;
        fn GetFinalPathNameByHandleW(
            file: *mut c_void, path: *mut u16, size: u32, flags: u32,
        ) -> u32;
    }

    pub(super) fn file_id(file: &File) -> Result<FileId> {
        let mut id = MaybeUninit::<FileId>::uninit();
        // SAFETY: live borrowed file handle, writable correctly sized/aligned
        // FILE_ID_INFO storage; only read after the API reports success.
        let ok = unsafe { GetFileInformationByHandleEx(
            file.as_raw_handle(), 18, id.as_mut_ptr().cast(), size_of::<FileId>() as u32) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("Windows FileIdInfo unavailable");
        }
        let id = unsafe { id.assume_init() };
        if id.identifier == [0; 16] { bail!("Windows returned an unusable all-zero file ID"); }
        Ok(id)
    }

    pub(super) fn legacy_file_id(file: &File) -> Result<LegacyFileId> {
        let mut info = MaybeUninit::<LegacyInfo>::uninit();
        // SAFETY: live borrowed file handle and correctly laid-out writable
        // BY_HANDLE_FILE_INFORMATION storage. Read only on API success.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("Windows legacy file information unavailable");
        }
        let info = unsafe { info.assume_init() };
        let index = (u64::from(info.index_high) << 32) | u64::from(info.index_low);
        if index == 0 { bail!("Windows returned an unusable all-zero legacy file index"); }
        if info.attributes & (0x10 | 0x400) != 0 {
            bail!("Windows legacy file information reports directory or reparse point");
        }
        Ok(LegacyFileId { volume_serial: info.volume_serial, index })
    }

    pub(super) fn final_path(file: &File) -> Result<PathBuf> {
        // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS = 0, as for the normal
        // Windows canonicalize operation. Keep native UTF-16 spelling.
        let mut buffer = vec![0u16; 512];
        loop {
            // SAFETY: live borrowed handle and a writable UTF-16 buffer.
            let count = unsafe { GetFinalPathNameByHandleW(
                file.as_raw_handle(), buffer.as_mut_ptr(), buffer.len() as u32, 0) } as usize;
            if count == 0 {
                return Err(std::io::Error::last_os_error()).context("Windows final handle path unavailable");
            }
            if count < buffer.len() {
                return Ok(PathBuf::from(OsString::from_wide(&buffer[..count])));
            }
            // API reports required size including terminator when too small.
            if count >= 32768 { bail!("Windows final handle path exceeds diagnostic limit"); }
            buffer.resize(count + 1, 0);
        }
    }
}

impl SourceEvidence {
    pub(crate) fn begin(path: &Path, expected: Option<(i64, i64)>) -> Result<Self> {
        Self::begin_inner(path, expected, None)
    }

    pub(crate) fn begin_measured(
        path: &Path, expected: Option<(i64, i64)>, metrics: &mut SourceReadMetrics,
    ) -> Result<Self> {
        Self::begin_inner(path, expected, Some(metrics))
    }

    fn begin_inner(
        path: &Path, expected: Option<(i64, i64)>, mut metrics: Option<&mut SourceReadMetrics>,
    ) -> Result<Self> {
        let mut pending = Self::read_pending(path, expected, metrics.as_deref_mut())?;
        // Preserve the production check sequence: post-read guard, digest
        // finalization, and (where required) a separate consumer recheck.
        pending.check_after_read(metrics.as_deref_mut())?;
        let before_sha256 = pending.digest(metrics);
        Ok(Self {
            path: pending.path, canonical: pending.canonical, stamp: pending.stamp,
            before_sha256,
        })
    }

    fn read_pending(
        path: &Path, expected: Option<(i64, i64)>, mut metrics: Option<&mut SourceReadMetrics>,
    ) -> Result<PendingSource> {
        let mut file = measured_operation(metrics.as_deref_mut().map(|m| &mut m.fs.open),
            || File::open(path))
            .with_context(|| format!("Cannot open original audio source {}", path.display()))?;
        let before = FileStamp::read(&measured_operation(
            metrics.as_deref_mut().map(|m| &mut m.fs.handle_metadata), || file.metadata())?)?;
        before.verify_scan_stat(expected)?;
        let canonical = measured_operation(metrics.as_deref_mut().map(|m| &mut m.fs.canonicalize),
            || fs::canonicalize(path))
            .context("Cannot resolve audio path before decode")?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = measured(metrics.as_deref_mut().map(|m| &mut m.read_seconds),
                || file.read(&mut buf)).context("Cannot hash original audio before decode")?;
            if n == 0 { break; }
            if let Some(m) = metrics.as_deref_mut() { m.bytes_read += n as u64; }
            measured(metrics.as_deref_mut().map(|m| &mut m.sha256_seconds),
                || hasher.update(&buf[..n]));
        }
        Ok(PendingSource { file, path: path.to_owned(), stamp: before, canonical, hasher })
    }

    pub(crate) fn sha256(&self) -> &str { &self.before_sha256 }

    /// Validate the analyser's already-computed post-decode source hash.
    pub(crate) fn finish(&self, post_decode_sha256: &str) -> Result<()> {
        if post_decode_sha256 != self.before_sha256 {
            bail!("Original audio bytes differ before and after decode");
        }
        self.verify_still_current(None)
    }

    /// The SQLite writer rechecks stat after the worker result is received.
    /// This does not promise atomicity after this final check.
    pub(crate) fn verify_still_current(
        &self, expected: Option<(i64, i64)>,
    ) -> Result<()> {
        self.verify_inner(expected, None)
    }

    pub(crate) fn verify_measured(
        &self, expected: Option<(i64, i64)>, metrics: &mut SourceFsMetrics,
    ) -> Result<()> {
        self.verify_inner(expected, Some(metrics))
    }

    fn verify_inner(
        &self, expected: Option<(i64, i64)>, mut metrics: Option<&mut SourceFsMetrics>,
    ) -> Result<()> {
        let current = FileStamp::read(&measured_operation(
            metrics.as_deref_mut().map(|m| &mut m.path_metadata), || fs::metadata(&self.path))?)?;
        if current != self.stamp
            || measured_operation(metrics.as_deref_mut().map(|m| &mut m.canonicalize),
                || fs::canonicalize(&self.path))? != self.canonical
        {
            bail!("Audio source changed between analysis and storage");
        }
        current.verify_scan_stat(expected)
    }
}

pub(crate) fn analyse_checked<T, F, H>(
    path: &Path, expected: Option<(i64, i64)>, analyse: F, recorded_hash: H,
) -> Result<(T, SourceEvidence)>
where
    F: FnOnce() -> Result<T>,
    H: FnOnce(&T) -> String,
{
    let proof = SourceEvidence::begin(path, expected)?;
    let result = analyse()?;
    proof.finish(&recorded_hash(&result))?;
    Ok((result, proof))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        let tag = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!(
            "essentia-audio-stability-{name}-{}-{tag}", std::process::id()))
    }

    fn file_state(path: &Path) -> (i64, i64) {
        let meta = fs::metadata(path).unwrap();
        (meta.len() as i64, meta.modified().unwrap()
            .duration_since(UNIX_EPOCH).unwrap().as_nanos() as i64)
    }

    #[test]
    fn measured_source_guard_counts_actual_bytes_and_preserves_identity() {
        let path = fixture("measured");
        let bytes = vec![b'x'; 2 * 64 * 1024 + 19];
        fs::write(&path, &bytes).unwrap();
        let state = file_state(&path);
        let mut metrics = SourceReadMetrics::default();
        let proof = SourceEvidence::begin_measured(&path, Some(state), &mut metrics).unwrap();
        let ordinary = SourceEvidence::begin(&path, Some(state)).unwrap();
        assert_eq!(metrics.bytes_read, bytes.len() as u64);
        assert!(metrics.read_seconds.is_finite() && metrics.read_seconds >= 0.0);
        assert!(metrics.sha256_seconds.is_finite() && metrics.sha256_seconds >= 0.0);
        assert_eq!(proof.sha256(), ordinary.sha256());
        assert_eq!(proof.sha256(), format!("{:x}", Sha256::digest(&bytes)));
        proof.verify_measured(Some(state), &mut metrics.fs).unwrap();
        assert_eq!(metrics.fs.open.calls, 1);
        assert_eq!(metrics.fs.handle_metadata.calls, 2);
        assert_eq!(metrics.fs.path_metadata.calls, 2);
        assert_eq!(metrics.fs.canonicalize.calls, 3);
        for op in [&metrics.fs.open, &metrics.fs.handle_metadata, &metrics.fs.path_metadata, &metrics.fs.canonicalize] {
            assert!(op.seconds.is_finite() && op.seconds >= 0.0);
        }
        proof.verify_still_current(Some(state)).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn coalesced_probe_preserves_digest_comparison_and_final_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"ABCD").unwrap();
        let state = file_state(&path);
        let hash = format!("{:x}", Sha256::digest(b"ABCD"));
        let mut metrics = SourceReadMetrics::default();
        assert!(probe_coalesced_hash(&path, state, &hash, &mut metrics).unwrap());
        assert_eq!(metrics.bytes_read, 4);
        assert_eq!(metrics.fs.open.calls, 1);
        assert_eq!(metrics.fs.handle_metadata.calls, 2);
        assert_eq!(metrics.fs.path_metadata.calls, 1);
        assert_eq!(metrics.fs.canonicalize.calls, 2);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, b"WXYZ").unwrap();
        File::options().write(true).open(&path).unwrap().set_times(
            fs::FileTimes::new().set_modified(modified)).unwrap();
        let changed_state = file_state(&path);
        let mut metrics = SourceReadMetrics::default();
        assert!(!probe_coalesced_hash(&path, changed_state, &hash, &mut metrics).unwrap());
        assert_eq!(metrics.fs.path_metadata.calls, 1);
        assert_eq!(metrics.fs.canonicalize.calls, 2);
        assert!(probe_coalesced_hash(&path, (changed_state.0+1,changed_state.1),
            &hash, &mut SourceReadMetrics::default()).is_err());
        let mut pending = SourceEvidence::read_pending(&path, Some(changed_state), None).unwrap();
        let _ = pending.digest(None);
        fs::write(&path, b"changed after read").unwrap();
        assert!(pending.check_after_read(None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_handle_identity_rejects_same_stat_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"ABCD").unwrap();
        let state = file_state(&path);
        let hash = format!("{:x}", Sha256::digest(b"ABCD"));
        let mut metrics = SourceReadMetrics::default();
        assert!(probe_handle_identity_hash(&path, state, &hash, &mut metrics).unwrap());
        assert_eq!(metrics.bytes_read, 4);
        assert_eq!(metrics.fs.open.calls, 1);
        assert_eq!(metrics.fs.identity_open.calls, 1);
        assert_eq!(metrics.fs.handle_metadata.calls, 3);
        assert_eq!(metrics.fs.path_metadata.calls, 0);
        assert_eq!(metrics.fs.canonicalize.calls, 1);
        assert_eq!(metrics.fs.file_identity.calls, 2);
        assert_eq!(metrics.fs.handle_final_path.calls, 1);
        assert!(!probe_handle_identity_hash(&path, state, &"0".repeat(64),
            &mut SourceReadMetrics::default()).unwrap());

        let mut pending = SourceEvidence::read_pending(&path, Some(state), None).unwrap();
        let _ = pending.digest(None);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::rename(&path, dir.path().join("original.mp3")).unwrap();
        fs::write(&path, b"WXYZ").unwrap();
        File::options().write(true).open(&path).unwrap().set_times(
            fs::FileTimes::new().set_modified(modified)).unwrap();
        assert_eq!(file_state(&path), state, "negative control requires identical stats");
        let replacement = File::open(&path).unwrap();
        assert_ne!(windows_identity::file_id(&pending.file).unwrap(),
            windows_identity::file_id(&replacement).unwrap());
        let err = pending.check_windows_identity(&mut SourceFsMetrics::default()).unwrap_err();
        assert!(err.to_string().contains("file identity changed"), "{err:#}");
    }

    #[cfg(windows)]
    #[test]
    fn windows_legacy_identity_rejects_same_stat_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"ABCD").unwrap();
        let state = file_state(&path);
        let hash = format!("{:x}", Sha256::digest(b"ABCD"));
        let mut metrics = SourceReadMetrics::default();
        assert!(probe_legacy_identity_hash(&path, state, &hash, &mut metrics).unwrap());
        assert_eq!(metrics.bytes_read, 4);
        assert_eq!(metrics.fs.open.calls, 1);
        assert_eq!(metrics.fs.identity_open.calls, 1);
        assert_eq!(metrics.fs.handle_metadata.calls, 3);
        assert_eq!(metrics.fs.file_identity.calls, 2);
        assert_eq!(metrics.fs.handle_final_path.calls, 1);
        assert_eq!(metrics.fs.path_metadata.calls, 0);
        assert_eq!(metrics.fs.canonicalize.calls, 1);
        assert!(!probe_legacy_identity_hash(&path, state, &"0".repeat(64),
            &mut SourceReadMetrics::default()).unwrap());

        let mut pending = SourceEvidence::read_pending(&path, Some(state), None).unwrap();
        let _ = pending.digest(None);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::rename(&path, dir.path().join("original.mp3")).unwrap();
        fs::write(&path, b"WXYZ").unwrap();
        File::options().write(true).open(&path).unwrap().set_times(
            fs::FileTimes::new().set_modified(modified)).unwrap();
        assert_eq!(file_state(&path), state, "negative control requires identical stats");
        let replacement = File::open(&path).unwrap();
        assert_ne!(windows_identity::legacy_file_id(&pending.file).unwrap(),
            windows_identity::legacy_file_id(&replacement).unwrap());
        let err = pending.check_windows_identity_with(&mut SourceFsMetrics::default(),
            windows_identity::legacy_file_id).unwrap_err();
        assert!(err.to_string().contains("file identity changed"), "{err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn coalesced_final_checkpoint_rejects_replaced_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.mp3");
        fs::write(&path, b"ABCD").unwrap();
        let mut pending = SourceEvidence::read_pending(&path, Some(file_state(&path)), None).unwrap();
        let _ = pending.digest(None);
        fs::rename(&path, dir.path().join("old.mp3")).unwrap();
        fs::write(&path, b"ABCD").unwrap();
        assert!(pending.check_after_read(None).is_err());
    }

    #[test]
    fn stable_audio_bytes_accept_normal_analysis_and_writer_check() {
        let path = fixture("stable");
        fs::write(&path, b"a synthetic audio source").unwrap();
        let stat = file_state(&path);
        let rejected = analyse_checked(&path, Some(stat),
            || Ok(17usize), |_| "3a".to_owned());
        assert!(rejected.is_err(), "mismatched post-decode hash rejected");
        let expected_sha = format!("{:x}", Sha256::digest(fs::read(&path).unwrap()));
        let (value, proof) = analyse_checked(&path, Some(stat),
            || Ok(17usize), |_| expected_sha.clone()).unwrap();
        assert_eq!(value, 17);
        proof.verify_still_current(Some(stat)).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_changed_bytes_even_with_same_length_and_restored_mtime() {
        let path = fixture("mutated");
        fs::write(&path, b"ABCD").unwrap();
        let stat = file_state(&path);
        let after = format!("{:x}", Sha256::digest(b"WXYZ"));
        let outcome = analyse_checked(&path, Some(stat), || {
            fs::write(&path, b"WXYZ")?;
            Ok(())
        }, |_| after.clone());
        assert!(outcome.is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn refuses_admission_when_scan_queue_stat_is_stale() {
        let path = fixture("queue");
        fs::write(&path, b"ABCD").unwrap();
        let (size, ns) = file_state(&path);
        let entered = std::cell::Cell::new(false);
        let result = analyse_checked(&path, Some((size, ns + 1)),
            || { entered.set(true); Ok(()) }, |_| "irrelevant".to_owned());
        assert!(result.is_err());
        assert!(!entered.get(), "no decoder invoked on stale task");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn writer_detects_changes_after_worker_completed() {
        let path = fixture("writer");
        fs::write(&path, b"ABCD").unwrap();
        let expected = format!("{:x}", Sha256::digest(b"ABCD"));
        let state = file_state(&path);
        let (_, proof) = analyse_checked(&path, Some(state),
            || Ok(()), |_| expected.clone()).unwrap();
        fs::write(&path, b"MORE CHANGED SOURCE BYTES").unwrap();
        assert!(proof.verify_still_current(Some(state)).is_err());
        fs::remove_file(path).unwrap();
    }
}
