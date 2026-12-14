//! Source-path mapping and file-state checks shared by the feature scanner.
use anyhow::{bail, Context, Result};
use std::{path::{Path, PathBuf}, time::UNIX_EPOCH};

/// Resolve an exact Bliss TracksV2.File identity against the analysis machine.
///
/// In many LMS configurations TracksV2.File is already relative to the music
/// directory. In that case only --source-root is needed, e.g.
/// "\\192.168.1.100\music" for Windows and "/mnt/music" on Linux.
/// Never let a relative key escape the declared source root.
pub(crate) fn source_path(
    track_key: &str,
    library_root: Option<&str>,
    source_root: Option<&Path>,
) -> Result<PathBuf> {
    match (library_root, source_root) {
        (None, None) => Ok(PathBuf::from(track_key)),
        (None, Some(root)) => safe_join(root, track_key),
        (Some(prefix), Some(root)) => {
            let prefix = prefix.trim_end_matches(&['/', '\\'][..]);
            if prefix.is_empty() {
                bail!("--library-root must not be empty");
            }
            let relative = track_key.strip_prefix(prefix)
                .context("Track path does not begin with the configured library root")?
                .strip_prefix(&['/', '\\'][..])
                .context("Library prefix must be followed by a path separator")?;
            safe_join(root, relative)
        }
        (Some(_), None) => bail!("--library-root requires --source-root"),
    }
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    if root.as_os_str().is_empty() || relative.is_empty() {
        bail!("Source root and relative Bliss path must be non-empty");
    }
    let mut result = root.to_path_buf();
    // Split both separators explicitly: Bliss stores portable forward slashes,
    // while Windows UNC roots use backslashes.
    for part in relative.split(&['/', '\\'][..]) {
        if part.is_empty() || part == "." || part == ".." || part.contains(':') {
            bail!("Unsafe/ambiguous component in Bliss track path: {relative}");
        }
        result.push(part);
    }
    Ok(result)
}

pub(crate) fn file_stat(file: &Path) -> Result<(i64, i64)> {
    let meta = std::fs::metadata(file)
        .with_context(|| format!("Unable to stat {}", file.display()))?;
    file_stat_from_metadata(file, &meta)
}

/// Convert a fresh metadata snapshot without another filesystem operation.
pub(crate) fn file_stat_from_metadata(file: &Path, meta: &std::fs::Metadata) -> Result<(i64, i64)> {
    if !meta.is_file() {
        bail!("Not a regular music file: {}", file.display());
    }
    let size = i64::try_from(meta.len()).context("File length overflows SQLite integer")?;
    let since_epoch = meta.modified()?.duration_since(UNIX_EPOCH)
        .context("File has modification time before Unix epoch")?;
    let modified_ns = i64::try_from(since_epoch.as_nanos())
        .context("Modification time outside SQLite integer range")?;
    Ok((size, modified_ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supports_native_identity_and_mapped_roots() {
        assert_eq!(source_path("/mnt/music/a.flac", None, None).unwrap(),
                   PathBuf::from("/mnt/music/a.flac"));
        assert_eq!(
            source_path("/mnt/music/Rock/a.flac", Some("/mnt/music"), Some(Path::new("D:/Music"))).unwrap(),
            PathBuf::from("D:/Music").join("Rock").join("a.flac")
        );
        assert!(source_path("/mnt/musical/a.flac", Some("/mnt/music"), Some(Path::new("D:/Music"))).is_err());
        assert!(source_path("/mnt/music/../secret", Some("/mnt/music"), Some(Path::new("D:/Music"))).is_err());
        assert!(source_path("/mnt/music/song", Some("/mnt/music"), None).is_err());
        assert_eq!(
            source_path("Acid Mammoth/2024 - Supersonic Megafuana Collision/04 Atomic Shaman.mp3",
                None, Some(Path::new(r"\\192.168.1.100\music"))).unwrap(),
            PathBuf::from(r"\\192.168.1.100\music")
                .join("Acid Mammoth")
                .join("2024 - Supersonic Megafuana Collision")
                .join("04 Atomic Shaman.mp3")
        );
        assert!(source_path("../outside.flac", None, Some(Path::new("/mnt/music"))).is_err());
        assert!(source_path("/root/escape.flac", None, Some(Path::new("/mnt/music"))).is_err());
        assert!(source_path(r"C:\escape.flac", None, Some(Path::new("/mnt/music"))).is_err());
    }
}
