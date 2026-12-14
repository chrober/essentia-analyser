//! Verified Linux GNU startup closure for a trusted, locally staged bundle.
//! Not a sandbox, dlopen attestation or concurrent filesystem snapshot.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Read,
          path::{Path, PathBuf}, process::Command};

const MANIFEST: &str = "worker-dependencies.json";
const MAX_BYTES: u64 = 600 * 1024 * 1024;
const MAX_MANIFEST: u64 = 512 * 1024;
const SCHEMA: &str = "essentia-linux-elf-loader-observation-v1";
const GLIBC: &[&str] = &["libc.so.6", "libm.so.6", "libpthread.so.0",
    "libdl.so.2", "librt.so.1", "libresolv.so.2", "libutil.so.1", "libanl.so.1"];

fn target() -> Result<(u16, &'static str)> {
    match std::env::consts::ARCH {
        "aarch64" => Ok((183, "/lib/ld-linux-aarch64.so.1")),
        "x86_64" => Ok((62, "/lib64/ld-linux-x86-64.so.2")),
        _ => bail!("Verified Linux bundles currently require GNU aarch64 or x86_64"),
    }
}

fn name_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s != MANIFEST &&
        s.as_bytes()[0].is_ascii_alphanumeric() &&
        s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}
fn hash_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn system(name: &str, loader: &str) -> bool {
    GLIBC.contains(&name) || Path::new(loader).file_name().and_then(|n| n.to_str()) == Some(name)
}

#[derive(Serialize, PartialEq, Eq, Debug)]
struct Entry {
    sha256: String,
    size_bytes: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    sha256: String,
    size_bytes: u64,
    source_sha256: String,
    needed: Vec<String>,
    rpath_removed: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    platform: String,
    worker_executable: String,
    interpreter: String,
    files: BTreeMap<String, Record>,
    system_needed: Vec<String>,
    release_approved: bool,
    license_inventory_complete: bool,
}

fn regular_size(path: &Path) -> Result<u64> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.len() == 0 || m.len() > MAX_BYTES {
        bail!("Invalid non-symlink native file: {}", path.display());
    }
    Ok(m.len())
}
fn entry(path: &Path, machine: u16) -> Result<Entry> {
    let size_bytes = regular_size(path)?;
    let mut head = [0; 64];
    fs::File::open(path)?.read_exact(&mut head)?;
    let ty = u16::from_le_bytes([head[16], head[17]]);
    if &head[..7] != b"\x7fELF\x02\x01\x01" || !matches!(ty, 2 | 3) ||
        u16::from_le_bytes([head[18], head[19]]) != machine {
        bail!("Wrong ELF architecture or type: {}", path.display());
    }
    let sha256 = crate::sha256_file(path)?;
    if regular_size(path)? != size_bytes { bail!("Native file size changed"); }
    Ok(Entry { sha256, size_bytes })
}
fn sorted_unique(items: &[String]) -> bool {
    items.windows(2).all(|w| w[0] < w[1])
}

fn checked_manifest(exe: &Path) -> Result<(Manifest, String)> {
    let (machine, loader) = target()?;
    let dir = exe.parent().context("Missing native bundle directory")?;
    let file = dir.join(MANIFEST);
    if regular_size(&file)? > MAX_MANIFEST { bail!("Native manifest exceeds size limit"); }
    let mut raw = Vec::new();
    fs::File::open(&file)?.take(MAX_MANIFEST + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_MANIFEST { bail!("Native manifest exceeds size limit"); }
    let m: Manifest = serde_json::from_slice(&raw).context("Invalid Linux ELF manifest")?;
    let loader_name = Path::new(loader).file_name().unwrap().to_str().unwrap();
    if m.schema_version != 1 || m.platform != format!("linux-{}-gnu", std::env::consts::ARCH)
        || m.interpreter != loader || m.release_approved || m.license_inventory_complete
        || !name_ok(&m.worker_executable) || exe.file_name().and_then(|n| n.to_str()) != Some(m.worker_executable.as_str())
        || m.files.is_empty() || m.files.len() > 256 || !m.files.contains_key(&m.worker_executable)
        || !sorted_unique(&m.system_needed) || !m.system_needed.iter().any(|n| n == loader_name)
        || m.system_needed.iter().any(|n| !name_ok(n) || !system(n, loader)) {
        bail!("Unsupported or incomplete Linux ELF manifest identity");
    }
    let actual: BTreeSet<String> = fs::read_dir(dir)?.map(|e| {
        let e = e?;
        e.file_name().into_string().map_err(|_| anyhow::anyhow!("Non-UTF8 bundle member"))
    }).collect::<Result<_>>()?;
    let expected: BTreeSet<String> = m.files.keys().cloned().chain([MANIFEST.to_owned()]).collect();
    if actual != expected { bail!("Unexpected or missing bundle member"); }
    let mut total = 0u64;
    for (name, info) in &m.files {
        if !name_ok(name) || system(name, loader) || !hash_ok(&info.sha256)
            || !hash_ok(&info.source_sha256) || !sorted_unique(&info.needed)
            || (!info.rpath_removed && info.source_sha256 != info.sha256)
            || info.needed.iter().any(|n| !name_ok(n) ||
               (!m.files.contains_key(n) && !m.system_needed.contains(n))) {
            bail!("Invalid native bundle record: {name}");
        }
        total = total.checked_add(info.size_bytes).context("Native bundle size overflow")?;
        if total > MAX_BYTES { bail!("Native bundle exceeds byte limit"); }
        let disk = entry(&dir.join(name), machine)?;
        if disk.size_bytes != info.size_bytes || disk.sha256 != info.sha256 {
            bail!("Native dependency changed since packaging: {name}");
        }
    }
    let mut seen = BTreeSet::new();
    let mut host = BTreeSet::from([loader_name.to_owned()]);
    let mut queue = vec![m.worker_executable.clone()];
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) { continue; }
        for dep in &m.files[&name].needed {
            if m.files.contains_key(dep) { queue.push(dep.clone()); }
            else { host.insert(dep.clone()); }
        }
    }
    if seen != m.files.keys().cloned().collect::<BTreeSet<_>>() ||
        host != m.system_needed.iter().cloned().collect::<BTreeSet<_>>() {
        bail!("Extraneous native inventory");
    }
    Ok((m, format!("{:x}", Sha256::digest(&raw))))
}

fn loader_command(exe: &Path) -> Result<Command> {
    let (_, loader) = target()?;
    let dir = exe.parent().context("Missing native bundle directory")?;
    if dir.to_str().context("Non-UTF8 bundle directory")?.contains(':') {
        bail!("Bundle directory contains loader path separator");
    }
    match fs::read("/etc/ld.so.preload") {
        Ok(b) if b.iter().any(|c| !c.is_ascii_whitespace()) =>
            bail!("System-wide loader preloads are not supported"),
        Ok(_) => {},
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(e.into()),
    }
    let mut cmd = Command::new(loader);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("LD_") || key == "GLIBC_TUNABLES" {
            cmd.env_remove(key);
        }
    }
    cmd.env("LC_ALL", "C");
    cmd.arg("--inhibit-cache").arg("--library-path").arg(dir);
    Ok(cmd)
}

/// Use the same loader/search configuration as the observed startup closure.
/// Bundle bytes are assumed not to be edited concurrently with a scan.
pub(crate) fn command(exe: &Path) -> Result<Command> {
    let mut cmd = loader_command(exe)?;
    cmd.arg(exe);
    Ok(cmd)
}

#[derive(Serialize)]
struct Evidence {
    // Alphabetical field order matches Python canonical ASCII JSON hashing.
    manifest_sha256: String,
    platform: String,
    schema: &'static str,
    system_files: BTreeMap<String, Entry>,
}

/// Normalize the leading address-only record observed in ARM64 glibc
/// traces separately from the named vDSO. All file-backed objects must
/// still pass the manifest and actual loader closure checks.
fn loader_objects<'a>(text: &'a str, arch: &str) -> Result<Vec<&'a str>> {
    let mut result = Vec::new();
    let mut vdso_seen = false;
    let mut first = true;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let anonymous = arch == "aarch64" && line.starts_with("(0x");
        let (value, address) = if anonymous {
            ("", &line[3..])
        } else {
            line.rsplit_once(" (0x").context("Unrecognized loader output")?
        };
        let address = address.strip_suffix(')').context("Invalid loader address")?;
        if address.is_empty() || !address.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("Invalid loader address");
        }
        let value = value.trim();
        if anonymous {
            if !first { bail!("Unexpected non-leading anonymous loader record"); }
        } else if value == "linux-vdso.so.1" {
            if vdso_seen { bail!("Duplicate loader pseudo-object"); }
            vdso_seen = true;
        } else {
            result.push(value);
        }
        first = false;
    }
    Ok(result)
}

pub(crate) fn verify(exe: &Path) -> Result<serde_json::Value> {
    let exe = exe.canonicalize()?;
    let dir = exe.parent().context("Missing native bundle directory")?;
    let (machine, loader) = target()?;
    let (manifest, manifest_sha256) = checked_manifest(&exe)?;
    let output = loader_command(&exe)?.arg("--list").arg(&exe).output()
        .context("Cannot inspect target glibc loader resolution")?;
    if !output.status.success() || !output.stderr.is_empty() || output.stdout.len() > 128*1024 {
        bail!("Target glibc loader could not resolve the verified native bundle");
    }
    let text = std::str::from_utf8(&output.stdout)?;
    let expected: BTreeSet<String> = manifest.files.keys()
        .filter(|n| *n != &manifest.worker_executable).cloned().collect();
    let mut bundled = BTreeSet::new();
    let mut host = BTreeMap::new();
    for value in loader_objects(text, std::env::consts::ARCH)? {
        let (name, path) = if let Some((n, p)) = value.split_once(" => ") {
            (n.trim(), PathBuf::from(p.trim()))
        } else {
            let p = PathBuf::from(value);
            let n = p.file_name().and_then(|n| n.to_str()).context("Invalid loader path")?.to_owned();
            // The owned path cannot borrow its basename beyond this arm.
            if !p.is_absolute() { bail!("Unresolved loader object"); }
            if !system(&n, loader) || host.contains_key(&n) {
                bail!("Unexpected loaded object: {n}");
            }
            let actual = p.canonicalize()?;
            if actual.starts_with(dir) || (Path::new(loader).file_name().and_then(|n| n.to_str()) == Some(n.as_str())
                && actual != Path::new(loader).canonicalize()?) {
                bail!("Unexpected host loader resolution");
            }
            host.insert(n, entry(&actual, machine)?);
            continue;
        };
        if !path.is_absolute() { bail!("Unresolved loader object: {name}"); }
        let actual = path.canonicalize()?;
        if expected.contains(name) {
            if actual != dir.join(name) || !bundled.insert(name.to_owned()) {
                bail!("Native dependency resolved outside checked bundle: {name}");
            }
        } else {
            if !system(name, loader) || host.contains_key(name) || actual.starts_with(dir) {
                bail!("Unexpected loaded dependency: {name}");
            }
            if Path::new(loader).file_name().and_then(|n| n.to_str()) == Some(name)
                && actual != Path::new(loader).canonicalize()? { bail!("Unexpected dynamic loader"); }
            host.insert(name.to_owned(), entry(&actual, machine)?);
        }
    }
    if bundled != expected || manifest.system_needed.iter().any(|n| !host.contains_key(n)) {
        bail!("Loaded dependency set is incomplete");
    }
    if checked_manifest(&exe)?.1 != manifest_sha256 { bail!("Native bundle changed during verification"); }
    let evidence = Evidence { manifest_sha256, platform: manifest.platform,
        schema: SCHEMA, system_files: host };
    let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&evidence)?));
    let mut report = serde_json::to_value(evidence)?;
    report["observed_deployment_sha256"] = serde_json::Value::String(hash);
    report["release_approved"] = serde_json::Value::Bool(false);
    report["limitations"] = serde_json::json!([
        "DT_NEEDED startup closure only; runtime dlopen and CPU ISA not certified.",
        "Loader observation is not an immutable snapshot or admission authorization."
    ]);
    Ok(report)
}

/// Preserve the pre-existing unbundled experimental mode, but never downgrade
/// an existing malformed/missing-member bundle to that mode.
pub(crate) fn optional_deployment_hash(exe: &Path) -> Result<Option<String>> {
    let manifest = exe.parent().context("Missing native worker directory")?.join(MANIFEST);
    match fs::symlink_metadata(manifest) {
        Ok(_) => Ok(Some(verify(exe)?["observed_deployment_sha256"]
            .as_str().context("Missing Linux deployment identity")?.to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loader_pseudo_object_is_arch_specific_and_bounded() {
        let mapped = "libc.so.6 => /lib/libc.so.6";
        let named = format!("linux-vdso.so.1 (0x0000ff42)\n{mapped} (0x1234)");
        let anonymous = format!("(0x0000ff42)\n{mapped} (0x1234)");
        assert_eq!(loader_objects(&named, "aarch64").unwrap(), vec![mapped]);
        assert_eq!(loader_objects(&named, "x86_64").unwrap(), vec![mapped]);
        assert_eq!(loader_objects(&anonymous, "aarch64").unwrap(), vec![mapped]);
        assert!(loader_objects(&anonymous, "x86_64").is_err());
        assert!(loader_objects("(0x1)\n(0x2)", "aarch64").is_err());
        assert!(loader_objects("(0x1)\nlinux-vdso.so.1 (0x2)", "aarch64").unwrap().is_empty());
        assert_eq!(loader_objects(&format!("(0x1)\n{named}"), "aarch64").unwrap(), vec![mapped]);
        assert!(loader_objects("linux-vdso.so.1 (0x1)\n(0x2)", "aarch64").is_err());
        assert!(loader_objects("linux-vdso.so.1 (0x1)\nlinux-vdso.so.1 (0x2)", "aarch64").is_err());
        for malformed in ["(0x)", "(0xg)", "(0x123) extra", "libc.so.6 => not found"] {
            assert!(loader_objects(malformed, "aarch64").is_err(), "{malformed}");
        }
        // Unknown *named* objects remain visible for mandatory closure checks.
        assert_eq!(loader_objects("libunexpected.so (0x123)", "aarch64").unwrap(), vec!["libunexpected.so"]);
    }
}
