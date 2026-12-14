#!/usr/bin/env python3
"""Stage and verify a trusted Linux GNU ELF executable and its DT_NEEDED closure.

Development packages only. Build with readelf/patchelf; verify on a native
glibc target with Python 3.10+ and its loader. Never use on untrusted ELF
inputs. Does not enumerate arbitrary runtime dlopen/NSS plugins.
"""
import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile

MANIFEST = "worker-dependencies.json"
MAX_FILES = 256
MAX_BYTES = 600 * 1024**2
MAX_MANIFEST = 512 * 1024
SAFE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.+-]{0,127}\Z")
SHA256 = re.compile(r"[0-9a-f]{64}\Z")
ARCH = {
    "aarch64": (183, "/lib/ld-linux-aarch64.so.1"),
    "x86_64": (62, "/lib64/ld-linux-x86-64.so.2"),
}
GLIBC = frozenset(("libc.so.6", "libm.so.6", "libpthread.so.0",
                   "libdl.so.2", "librt.so.1", "libresolv.so.2",
                   "libutil.so.1", "libanl.so.1"))
FORBIDDEN_TAGS = frozenset(("AUDIT", "DEPAUDIT", "FILTER", "AUXILIARY"))
NEEDED = re.compile(r"\(NEEDED\).*?\[([^\]]+)\]")
INTERP = re.compile(r"Requesting program interpreter:\s*([^\]]+)\]")
TAG = re.compile(r"^\s*0x[0-9a-fA-F]+\s+\(([A-Z0-9_]+)\)", re.M)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def name_ok(name):
    return isinstance(name, str) and SAFE_NAME.fullmatch(name) is not None and name != MANIFEST


def arch_config(arch):
    require(arch in ARCH, "Only little-endian GNU aarch64/x86_64 are supported")
    return ARCH[arch]


def systems(arch):
    return GLIBC | {Path(arch_config(arch)[1]).name}


def file_sha(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024**2), b""):
            h.update(chunk)
    return h.hexdigest()


def entry(path):
    return {"size_bytes": path.stat().st_size, "sha256": file_sha(path)}


def regular(path):
    s = path.lstat()
    require(stat.S_ISREG(s.st_mode), f"Not a regular non-symlink file: {path}")
    require(0 < s.st_size <= MAX_BYTES, f"File size outside limit: {path}")
    return s


def elf_header(path, arch):
    regular(path)
    with path.open("rb") as f:
        head = f.read(64)
    require(len(head) == 64 and head[:7] == b"\x7fELF\x02\x01\x01",
            f"Expected little-endian ELF64: {path}")
    kind, machine = struct.unpack_from("<HH", head, 16)
    require(kind in (2, 3) and machine == arch_config(arch)[0],
            f"Wrong ELF type or architecture: {path}")


def clean_env():
    env = {k: v for k, v in os.environ.items()
           if not k.startswith("LD_") and k != "GLIBC_TUNABLES"}
    env["LC_ALL"] = "C"
    return env


def run(argv):
    return subprocess.run([str(x) for x in argv], check=True,
                          capture_output=True, text=True, timeout=60,
                          env=clean_env()).stdout


def inspect(path, arch, readelf):
    elf_header(path, arch)
    text = run([readelf, "-W", "-l", "-d", path])
    tags = set(TAG.findall(text))
    require(not tags & FORBIDDEN_TAGS, f"Unsupported loader tag in {path}")
    needed = sorted(set(NEEDED.findall(text)))
    require(all(name_ok(n) for n in needed), f"Unsafe DT_NEEDED name in {path}")
    interp = INTERP.findall(text)
    require(len(interp) <= 1, f"Unexpected ELF interpreter list in {path}")
    return needed, interp[0].strip() if interp else None, bool(tags & {"RPATH", "RUNPATH"})


def resolve(name, roots, arch):
    candidates = []
    for root in roots:
        candidate = root / name
        if not candidate.exists():
            continue
        actual = candidate.resolve(strict=True)
        require(any(actual.is_relative_to(r) for r in roots),
                f"Dependency symlink escapes trusted roots: {name}")
        elf_header(actual, arch)
        candidates.append(actual)
    require(candidates, f"Unresolved dependency: {name}")
    require(len({file_sha(p) for p in candidates}) == 1,
            f"Ambiguous dependency with conflicting bytes: {name}")
    return candidates[0]


def package(executable, roots, output, arch, readelf="readelf", patchelf="patchelf"):
    """Build in a sibling temporary directory, publish only after verification."""
    require(sys.platform == "linux", "Package on Linux")
    arch_config(arch)
    require(not output.exists() and not output.is_symlink(), "Output must not exist")
    executable = executable.resolve(strict=True)
    require(name_ok(executable.name) and executable.name not in systems(arch),
            "Invalid executable name")
    roots = list(dict.fromkeys(r.resolve(strict=True) for r in roots))
    require(roots and all(r.is_dir() for r in roots), "Explicit trusted library roots required")
    require(output.parent.is_dir(), "Output parent must exist")
    output = output.absolute()
    queue = deque([(executable.name, executable)])
    processed, sys_needed, records = set(), set(), {}
    total = 0
    with tempfile.TemporaryDirectory(prefix=".elf-package-", dir=output.parent) as tmp:
        stage = Path(tmp) / "bundle"
        stage.mkdir()
        while queue:
            name, source = queue.popleft()
            if name in processed:
                continue
            require(len(processed) < MAX_FILES, "Too many native files")
            processed.add(name)
            needed, interp, rpath = inspect(source, arch, readelf)
            if name == executable.name:
                require(interp == arch_config(arch)[1], "Unexpected executable interpreter")
            else:
                require(interp is None, f"Unexpected interpreter on library {name}")
            before = entry(source)
            total += before["size_bytes"]
            require(total <= MAX_BYTES, "Native bundle exceeds byte limit")
            dest = stage / name
            shutil.copyfile(source, dest)
            require(entry(dest) == before and entry(source) == before,
                    f"Source changed while copying {name}")
            dest.chmod(0o755)
            if rpath:
                run([patchelf, "--remove-rpath", dest])
            after_needed, after_interp, after_rpath = inspect(dest, arch, readelf)
            require((after_needed, after_interp, after_rpath) == (needed, interp, False),
                    f"Unexpected ELF transformation: {name}")
            records[name] = dict(entry(dest), source_sha256=before["sha256"],
                                 needed=needed, rpath_removed=rpath)
            for dep in needed:
                if dep in systems(arch):
                    sys_needed.add(dep)
                else:
                    require(dep != executable.name, "Dependency collides with executable")
                    if dep not in processed:
                        queue.append((dep, resolve(dep, roots, arch)))
        require(sum(x["size_bytes"] for x in records.values()) <= MAX_BYTES,
                "Packaged bytes exceed limit")
        sys_needed.add(Path(arch_config(arch)[1]).name)
        manifest = {
            "schema_version": 1, "platform": f"linux-{arch}-gnu",
            "worker_executable": executable.name, "interpreter": arch_config(arch)[1],
            "files": records, "system_needed": sorted(sys_needed),
            "release_approved": False, "license_inventory_complete": False,
        }
        (stage / MANIFEST).write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n", encoding="utf-8")
        verify_files(stage)
        # Native packager also checks the actual loader resolution. Never
        # silently accept a package that only passes static inspection.
        verify_loader(stage)
        require(not output.exists() and not output.is_symlink(), "Output appeared during build")
        stage.rename(output)
    return manifest


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "Duplicate JSON key")
        result[key] = value
    return result


def verify_files(directory):
    directory = directory.resolve(strict=True)
    path = directory / MANIFEST
    require(regular(path).st_size <= MAX_MANIFEST, "Manifest exceeds limit")
    raw = path.read_bytes()
    m = json.loads(raw, object_pairs_hook=unique_object)
    require(type(m) is dict and m.get("schema_version") == 1, "Unsupported manifest schema")
    arch = m.get("platform", "").removeprefix("linux-").removesuffix("-gnu")
    require(m.get("platform") == f"linux-{arch}-gnu", "Invalid platform")
    _, loader = arch_config(arch)
    require(m.get("interpreter") == loader, "Invalid interpreter")
    files, sys_needed, exe = m.get("files"), m.get("system_needed"), m.get("worker_executable")
    require(type(files) is dict and 1 <= len(files) <= MAX_FILES, "Invalid file inventory")
    require(name_ok(exe) and exe in files, "Missing executable")
    require(type(sys_needed) is list and all(name_ok(n) and n in systems(arch) for n in sys_needed)
            and sys_needed == sorted(set(sys_needed)) and Path(loader).name in sys_needed,
            "Invalid system dependency list")
    require(m.get("release_approved") is False and m.get("license_inventory_complete") is False,
            "Expected development-only manifest")
    require(all(name_ok(n) and n not in systems(arch) for n in files), "Unsafe bundle name")
    require({p.name for p in directory.iterdir()} == set(files) | {MANIFEST},
            "Unexpected or missing bundle member")
    total = 0
    for name, info in files.items():
        require(type(info) is dict and set(info) == {"size_bytes", "sha256", "source_sha256", "needed", "rpath_removed"},
                "Invalid file record")
        require(type(info["size_bytes"]) is int and 0 < info["size_bytes"] <= MAX_BYTES,
                "Invalid size")
        require(all(isinstance(info[k], str) and SHA256.fullmatch(info[k])
                    for k in ("sha256", "source_sha256")), "Invalid hash")
        require(type(info["rpath_removed"]) is bool, "Invalid transformation flag")
        deps = info["needed"]
        require(type(deps) is list and all(name_ok(n) and (n in files or n in sys_needed) for n in deps)
                and deps == sorted(set(deps)), "Incomplete dependency closure")
        p = directory / name
        elf_header(p, arch)
        require(entry(p) == {k: info[k] for k in ("sha256", "size_bytes")},
                f"Bundle file changed: {name}")
        total += info["size_bytes"]
    require(total <= MAX_BYTES, "Bundle exceeds limit")
    # Reject unused injected files and unused system declarations.
    visited, found_system, queue = set(), {Path(loader).name}, deque([exe])
    while queue:
        name = queue.popleft()
        if name in visited:
            continue
        visited.add(name)
        for dep in files[name]["needed"]:
            if dep in files:
                queue.append(dep)
            else:
                found_system.add(dep)
    require(visited == set(files) and found_system == set(sys_needed), "Extraneous inventory")
    return m, hashlib.sha256(raw).hexdigest()


def loader_list(directory, m):
    require(":" not in str(directory), "Bundle directory cannot contain a loader path separator")
    require(sys.platform == "linux" and m["platform"] == f"linux-{platform.machine()}-gnu",
            "Verification must run on matching native Linux architecture")
    preload = Path("/etc/ld.so.preload")
    require(not preload.exists() or not preload.read_bytes().strip(),
            "System-wide loader preloads are not supported")
    loader = Path(m["interpreter"])
    require(loader.is_file(), "Target glibc loader unavailable")
    return run([loader, "--inhibit-cache", "--library-path", directory,
                "--list", directory / m["worker_executable"]])


def loader_object_lines(text, arch):
    """Normalize a narrowly defined trusted glibc trace presentation.

    Actual Bookworm ARM64 --list output contains a leading address-only
    record AND a named vDSO. Do not equate the two or hide named objects.
    All manifest and actual file-backed closure checks still apply.
    """
    vdso_seen = False
    first = True
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        if arch == "aarch64" and re.fullmatch(r"\(0x[0-9a-fA-F]+\)", line):
            require(first, "Unexpected non-leading anonymous loader record")
            first = False
            continue
        first = False
        if re.fullmatch(r"linux-vdso\.so\.1\s+\(0x[0-9a-fA-F]+\)", line):
            require(not vdso_seen, "Duplicate loader pseudo-object")
            vdso_seen = True
            continue
        yield line


def verify_loader(directory):
    """Report actual target loader closure; not a runtime dlopen attestation."""
    directory = directory.resolve(strict=True)
    m, manifest_hash = verify_files(directory)
    arch = platform.machine()
    loader = Path(m["interpreter"])
    expected = set(m["files"]) - {m["worker_executable"]}
    bundled, host = set(), {}
    for line in loader_object_lines(loader_list(directory, m), arch):
        match = re.fullmatch(r"(\S+)\s+=>\s+(.+)\s+\(0x[0-9a-fA-F]+\)", line)
        if match:
            name, path = match.groups()
        else:
            match = re.fullmatch(r"(/.+)\s+\(0x[0-9a-fA-F]+\)", line)
            require(match is not None, f"Unrecognized loader resolution: {line}")
            path = match.group(1)
            name = Path(path).name
        p = Path(path)
        require(p.is_absolute() and p.is_file(), f"Unresolved dependency: {name}")
        if name in expected:
            require(name not in bundled and p.resolve() == directory / name,
                    f"Dependency resolved outside checked bundle: {name}")
            bundled.add(name)
        else:
            require(name in systems(arch) and name not in host, f"Unexpected loaded dependency: {name}")
            actual = p.resolve(strict=True)
            require(not actual.is_relative_to(directory), "Do not bundle glibc")
            # The actual loader is the host trust boundary. Hash all
            # resolved system ELF objects; never equate different hosts.
            elf_header(actual, arch)
            host[name] = entry(actual)
            if name == loader.name:
                require(actual == loader.resolve(strict=True), "Unexpected dynamic loader")
    require(bundled == expected and set(m["system_needed"]) <= set(host),
            "Loaded dependency set is incomplete")
    require(verify_files(directory)[1] == manifest_hash, "Bundle changed during verification")
    evidence = {"schema": "essentia-linux-elf-loader-observation-v1",
                "manifest_sha256": manifest_hash, "platform": m["platform"],
                "system_files": host}
    digest = hashlib.sha256(json.dumps(evidence, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
    return dict(evidence, observed_deployment_sha256=digest, release_approved=False,
                limitations=["DT_NEEDED startup closure only; runtime dlopen and CPU ISA not certified.",
                             "Loader observation is not an immutable snapshot or admission authorization."])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    pack = sub.add_parser("package")
    pack.add_argument("--executable", type=Path, required=True)
    pack.add_argument("--library-dir", type=Path, action="append", required=True)
    pack.add_argument("--output", type=Path, required=True)
    pack.add_argument("--arch", choices=ARCH, default=platform.machine())
    pack.add_argument("--readelf", default="readelf")
    pack.add_argument("--patchelf", default="patchelf")
    verify = sub.add_parser("verify")
    verify.add_argument("directory", type=Path)
    args = parser.parse_args()
    if args.action == "package":
        package(args.executable, args.library_dir, args.output, args.arch, args.readelf, args.patchelf)
        report = verify_loader(args.output)
    else:
        report = verify_loader(args.directory)
    print(json.dumps(report, sort_keys=True, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, TypeError, subprocess.SubprocessError) as exc:
        print(f"ELF deployment verification failed: {exc}", file=sys.stderr)
        sys.exit(1)
