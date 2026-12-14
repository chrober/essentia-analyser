//! Independent, read-only filesystem discovery. A missing catalogue entry
//! is never evidence that stored features should be deleted.
use anyhow::{bail, Context, Result};
use std::{fs, path::{Path, PathBuf}};

/// Candidate extensions, not a guarantee of decoder success. Preserve
/// exact spelling of the track key; only extension matching ignores case.
const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "wave", "m4a", "aac", "ogg", "oga", "opus",
    "wma", "aiff", "aif", "aifc", "alac", "ape", "wv", "mpc", "mp2",
    "dsf", "dff", "mka", "au", "tak", "tta", "ac3",
];

pub fn portable_key(key: &str) -> bool {
    !key.is_empty() && key.trim() == key
        && !key.chars().any(|c| matches!(c, '\\' | ':' | '\0' | '\r' | '\n'))
        && key.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

fn excluded(key: &str, excludes: &[String]) -> bool {
    excludes.iter().any(|e| key == e || key.strip_prefix(e.as_str())
        .is_some_and(|tail| tail.starts_with('/')))
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() { return true; }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and other reparse points, not just symlinks.
        if meta.file_attributes() & 0x400 != 0 { return true; }
    }
    false
}

fn candidate(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Recheck discovered path components before admitting work. Never follow
/// links below the root. This is not an atomic filesystem snapshot.
pub fn checked_path(root: &Path, key: &str) -> Result<PathBuf> {
    checked_path_with_metadata(root, key).map(|(path, _)| path)
}

/// Return the leaf metadata obtained by the same component-by-component
/// validation. The caller may use this immediate snapshot for the initial
/// scan stat; it is not a cache or evidence of later source stability.
pub(crate) fn checked_path_with_metadata(root: &Path, key: &str) -> Result<(PathBuf, fs::Metadata)> {
    if !portable_key(key) { bail!("Unsafe discovered track key"); }
    let mut path = root.to_path_buf();
    let mut parts = key.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let meta = fs::symlink_metadata(&path)
            .with_context(|| format!("Cannot inspect discovered source {}", path.display()))?;
        if is_link(&meta) || (parts.peek().is_some() && !meta.is_dir())
            || (parts.peek().is_none() && !meta.is_file()) {
            bail!("Discovered source is no longer a regular in-root file: {}", path.display());
        }
        if parts.peek().is_none() {
            return Ok((path, meta));
        }
    }
    unreachable!("portable keys contain at least one path component")
}

#[derive(Debug)]
pub struct Discovery {
    pub tracks: Vec<String>,
    pub directories: usize,
    pub skipped_links: usize,
    pub excluded_entries: usize,
}

/// Entire discovery completes before the scanner opens a writable sidecar.
/// Any enumeration/metadata error fails the discovery rather than returning
/// an apparently complete partial catalogue. No arbitrary track-count cap.
pub fn discover(root: &Path, excludes: &[String],
    mut progress: impl FnMut(usize, usize) -> Result<()>) -> Result<Discovery> {
    for key in excludes {
        if !portable_key(key) { bail!("Invalid --exclude relative path: {key:?}"); }
    }
    let root_real = fs::canonicalize(root)
        .with_context(|| format!("Cannot resolve music root {}", root.display()))?;
    if !root_real.is_dir() { bail!("Music root must be a directory"); }
    let mut result = Discovery { tracks: Vec::new(), directories: 0,
        skipped_links: 0, excluded_entries: 0 };
    let mut pending = vec![(root_real, String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        progress(result.directories, result.tracks.len())?;
        let meta = fs::symlink_metadata(&dir)
            .with_context(|| format!("Cannot inspect directory {}", dir.display()))?;
        if is_link(&meta) || !meta.is_dir() {
            bail!("Directory changed during discovery: {}", dir.display());
        }
        let entries = fs::read_dir(&dir)
            .with_context(|| format!("Cannot enumerate music directory {}", dir.display()))?;
        result.directories += 1;
        for entry in entries {
            progress(result.directories, result.tracks.len())?;
            let entry = entry.with_context(|| format!("Cannot read entry in {}", dir.display()))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)
                .with_context(|| format!("Cannot inspect music entry {}", path.display()))?;
            if is_link(&meta) {
                result.skipped_links += 1;
                continue;
            }
            if !meta.is_dir() && (!meta.is_file() || !candidate(&path)) { continue; }
            let name = entry.file_name();
            let name = name.to_str().context("Non-UTF-8 music path cannot be stored as an exact track identity")?;
            let key = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
            if !portable_key(&key) { bail!("Non-portable music path: {key:?}"); }
            if excluded(&key, excludes) {
                result.excluded_entries += 1;
                continue;
            }
            if meta.is_dir() {
                pending.push((path, key));
            } else {
                result.tracks.push(key);
            }
        }
    }
    result.tracks.sort_unstable();
    if result.tracks.windows(2).any(|w| w[0] == w[1]) {
        bail!("Duplicate discovered track identities");
    }
    progress(result.directories, result.tracks.len())?;
    if result.tracks.is_empty() {
        bail!("No eligible audio files discovered; check music root and exclusions");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_sorted_keys_and_component_exclusions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for path in ["Artist/Älbum/Z.MP3", "Artist/Älbum/a.flac", "Skip/a.wav",
            "Skip-more/one.m4a", "Artist/cover.jpg", "Artist/notes.txt", "Artist/one.ogg"] {
            let p = root.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"fixture").unwrap();
        }
        let r = discover(root, &["Skip".into(), "Artist/one.ogg".into()], |_,_| Ok(())).unwrap();
        assert_eq!(r.tracks, ["Artist/Älbum/Z.MP3", "Artist/Älbum/a.flac", "Skip-more/one.m4a"]);
        assert_eq!(r.excluded_entries, 2);
        assert!(checked_path(root, &r.tracks[0]).is_ok());
        assert!(discover(root, &["../escape".into()], |_,_| Ok(())).is_err());
    }
    #[test]
    fn checked_leaf_metadata_matches_initial_stat_and_is_not_cached() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let path = root.join("Artist/Album/one.mp3");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"initial").unwrap();
        let (resolved, meta) = checked_path_with_metadata(root, "Artist/Album/one.mp3").unwrap();
        assert_eq!(resolved, path);
        let state = crate::batch::file_stat_from_metadata(&resolved, &meta).unwrap();
        assert_eq!(state, crate::batch::file_stat(&resolved).unwrap());
        fs::write(&path, b"changed size").unwrap();
        let (_, new_meta) = checked_path_with_metadata(root, "Artist/Album/one.mp3").unwrap();
        assert_ne!(state.0, new_meta.len() as i64);
        assert!(crate::source_guard::SourceEvidence::begin(&path, Some(state)).is_err());
        assert!(checked_path_with_metadata(root, "Artist/Album").is_err());
        assert!(checked_path_with_metadata(root, "../escape").is_err());
    }

    #[test]
    fn missing_empty_and_cancelled_discovery_fail() {
        let temp = tempfile::tempdir().unwrap();
        assert!(discover(temp.path(), &[], |_,_| Ok(())).is_err());
        assert!(discover(&temp.path().join("missing"), &[], |_,_| Ok(())).is_err());
        fs::write(temp.path().join("a.mp3"), b"fixture").unwrap();
        assert!(discover(temp.path(), &[], |_,_| bail!("cancelled")).is_err());
        assert!(discover(temp.path(), &[], |_,_| Ok(())).is_ok());
        fs::remove_file(temp.path().join("a.mp3")).unwrap();
        assert!(checked_path(temp.path(), "a.mp3").is_err());
    }
    #[cfg(unix)]
    #[test]
    fn links_and_cycles_never_enter_catalogue() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("music");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.wav"), b"fixture").unwrap();
        std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
        std::os::unix::fs::symlink(root.join("a.wav"), root.join("alias.wav")).unwrap();
        let r = discover(&root, &[], |_,_| Ok(())).unwrap();
        assert_eq!(r.tracks, ["a.wav"]);
        assert_eq!(r.skipped_links, 2);
        assert!(checked_path(&root, "alias.wav").is_err());
        assert!(checked_path_with_metadata(&root, "alias.wav").is_err());
        assert!(checked_path_with_metadata(&root, "loop/a.wav").is_err());
    }
}
