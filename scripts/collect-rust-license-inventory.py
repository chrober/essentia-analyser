#!/usr/bin/env python3
"""Collect review evidence, not an automatic distribution approval."""
import hashlib
import json
import pathlib
import shutil
import subprocess
import sys

TARGET = "aarch64-unknown-linux-gnu"
ARGS = ["--locked", "--features", "xnnpack"]

def run(*args):
    return subprocess.check_output(args, text=True)

def collect(out):
    out.mkdir(parents=True, exist_ok=False)
    metadata = json.loads(run("cargo", "metadata", "--format-version", "1",
                              "--filter-platform", TARGET, *ARGS))
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    packages = {p["id"]: p for p in metadata["packages"]}
    root = metadata["resolve"]["root"]
    # Normal edges are a conservative runtime candidate set, not a linker map.
    def reachable(kinds):
        seen, pending = set(), [root]
        while pending:
            ident = pending.pop()
            if ident in seen:
                continue
            seen.add(ident)
            pending.extend(d["pkg"] for d in nodes[ident]["deps"]
                           if any(k["kind"] in kinds for k in d["dep_kinds"]))
        return seen
    normal = reachable({None})
    build = reachable({None, "build"})
    all_deps = reachable({None, "build", "dev"})
    records = []
    for ident in sorted(all_deps):
        p = packages[ident]
        base = pathlib.Path(p["manifest_path"]).parent
        dest = out / "licenses" / (p["name"] + "-" + p["version"])
        files = []
        explicit = p.get("license_file")
        candidates = set()
        if explicit:
            candidates.add(base / explicit)
        for f in base.iterdir():
            if f.is_file() and f.name.lower().startswith(
                    ("license", "licence", "copying", "notice", "copyright", "unlicense")):
                candidates.add(f)
            elif f.is_dir() and f.name.lower() in ("licenses", "licences"):
                candidates.update(x for x in f.rglob("*") if x.is_file())
        for f in sorted(candidates):
            if not f.is_file() or not f.resolve().is_relative_to(base.resolve()):
                raise ValueError(f"Missing or external licence file: {f}")
            rel = f.relative_to(base)
            target = dest / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(f, target)
            files.append({"path": str(target.relative_to(out)),
                          "sha256": hashlib.sha256(target.read_bytes()).hexdigest()})
        records.append({"name": p["name"], "version": p["version"],
                        "source": p["source"], "repository": p.get("repository"),
                        "license": p.get("license"), "features": nodes[ident]["features"],
                        "scope": "normal" if ident in normal else
                                 "build" if ident in build else "dev",
                        "proc_macro": any("proc-macro" in t["kind"] for t in p["targets"]),
                        "notices": files, "review_required": not files or not p.get("license")})
    (out / "cargo-tree.txt").write_text(run("cargo", "tree", "--target", TARGET,
                                            "--edges", "normal,build,features", *ARGS))
    report = {"schema": "rust-license-inventory-v1", "target": TARGET,
              "cargo_args": ARGS, "revision": run("git", "rev-parse", "HEAD").strip(),
              "cargo_version": run("cargo", "--version").strip(),
              "lock_sha256": hashlib.sha256(pathlib.Path("Cargo.lock").read_bytes()).hexdigest(),
              "distribution_approved": False, "packages": records}
    (out / "inventory.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"Collected {len(records)} packages; manual review required.")

if __name__ == "__main__":
    collect(pathlib.Path(sys.argv[1]))
