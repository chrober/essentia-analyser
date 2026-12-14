# Linux GNU ELF development deployment

## Contract

This is the Linux counterpart of the Windows native dependency manifest,
initially for GNU aarch64 and x86_64. It works on **trusted build inputs**
only; it is not a security sandbox for arbitrary ELF programs. The
original Essentia worker stays a separate native process. The scanner
continues to own SQLite, scheduling and ONNX inference.

The packager is deliberately generic enough to stage the scanner itself
as a separate ELF executable if required. Keep its directory separate
from the worker's directory because each manifest describes one executable
and its exact closure. Do not mix the Noble scanner's C++ libraries and
the Bookworm worker's C++ libraries in a single uncontrolled search path.
No shared glibc objects or ELF interpreter are copied into either bundle.

## Build-host package

Requires native Linux, Python 3.10+, GNU readelf and patchelf. The input
must be the independently compiled, trusted original worker (or a trusted
scanner for a separate diagnostic package). Select the actual trusted
dependency roots from that build, not arbitrary system-wide searches.

Example on the ARM64 Bookworm audio builder:

```bash
python3 scripts/package_essentia_worker_linux.py package \
    --executable /build/worker/essentia-worker \
    --library-dir /opt/essentia-native-candidate/lib \
    --library-dir /usr/lib/aarch64-linux-gnu \
    --output /out/native
```

The packager recursively enumerates `DT_NEEDED` using readelf, refuses
unsafe dependency names, wrong architecture, conflicting candidates,
escaping symlinks, and unsupported AUDIT/DEPAUDIT/FILTER/AUXILIARY tags.
It stages a flat directory of ordinary files under their actual needed
names and removes RPATH/RUNPATH from copied files with patchelf. It checks
the dynamic dependency list and interpreter after transformation; source
files are never patched. All original and final SHA-256 values are
recorded. The staged closure is limited to 256 ELF files, 600 MiB total.
It excludes a narrow known glibc/loader set (not all system libraries).
Packaging fails if actual native loader resolution does not match the
manifest. It is not a cross-compiler or an ABI compatibility proof.

## Manifest v1

The Linux platform is `linux-aarch64-gnu` or `linux-x86_64-gnu`.
`worker-dependencies.json` records the exact executable name, interpreter,
each bundled file's size and SHA-256, source SHA-256, RPATH removal status,
direct dependencies and required host glibc names. The bundle contains
only those regular ELF files and its manifest. Extra files, symlinks,
missing members, wrong platform and changed bytes fail verification.
Manifest flags `release_approved` and `license_inventory_complete` are
false; this is a development package, not approval to redistribute the
dependencies.

## Target verification and invocation

The target needs its GNU dynamic loader and matching CPU/ABI; no readelf,
compiler or patchelf installation is required for verification.

```bash
python3 scripts/package_essentia_worker_linux.py verify /local/native
essentia-analyser verify-linux-deployment --executable /local/native/essentia-worker
```

Both report the same canonical SHA-256 identity over the manifest digest
and the actual resolved host glibc/loader file names, sizes and hashes.
Absolute host paths are not part of this hash. Different actual glibc
bytes therefore create different exact deployment identities, even for
the same packaged worker. The report is intentionally an **observation**
of the startup ELF closure, not an assertion that the underlying host
binaries are safe, bitwise equivalent across hosts, or frozen in place.
It is not a release or compatibility admission decision.

For the packaged worker, the scanner observes the target loader with
`--inhibit-cache --library-path <bundle> --list <exe>`, then uses the
same explicit loader/search configuration for normal worker startup.
It strips inherited LD_* and GLIBC_TUNABLES and rejects system-wide
loader preloads. It uses the new observed deployment SHA-256 in the
existing native deployment hash slot in exact model/profile identity.
The existing independent worker executable hash is retained. The Linux
value is intentionally not just the manifest hash; Windows retains its
unchanged existing manifest identity semantics. The semantic family
calculation remains unchanged. No database schema change or compatibility
policy relaxation is implied.

An unbundled experimental Linux worker continues to have no deployment
hash for backward compatibility. A present invalid manifest is an error,
never a fallback to raw mode. Such legacy unbundled observations are
**not** qualified cross-platform evidence. Use the explicit verify command
and a private manifest-bound package for all new parity work. Deleting a
manifest changes the profile identity and does not authorize reuse of
packaged results.

## Loader trace formatting on ARM64

The first private combined ARM64 deployment build (run 49294278441)
successfully rebuilt the Bookworm worker and found its original audio
dependencies, but explicit glibc loader verification rejected an
address-only line, `(0x0000ff4a283a0000)`. Direct ldd had reported a
named linux-vdso.so.1. The first proposed correction treated the
anonymous record as an alternative vDSO spelling; the dedicated
Bookworm ARM64 fixture run 49295209718 disproved that assumption.
Its actual explicit loader output for /bin/true showed both an
address-only first line and a separate named vDSO, followed by libc
and the dynamic loader. The revised trace parser accepts at most one
leading address-only hexadecimal record on aarch64 and separately at
most one named vDSO. This normalizes the observed trace presentation
without claiming that the unnamed record is the vDSO. No file-backed
dependency is exempted: unknown named objects, unresolved paths,
missing entries, repeated/non-leading anonymous records, duplicate
vDSO entries and malformed addresses still fail. These address
records do not enter the digest; manifest and resolved file hashes
remain bound.

The Bookworm ARM64 native ELF fixture is now a distinct CI gate; Noble
ARM64 also packages the C++ IPC fixture and compares Python and Rust
loader identities on actual ELF dependencies. Synthetic malformed and
missing dependency controls remain required on x86_64 as well. This
corrects a trace-format assumption, not the underlying ABI or analysis
recipe. piCorePlayer execution remains a separate validation gate.

## Limits and next gates

- DT_NEEDED/startup loader closure only; this does not prove arbitrary
  runtime dlopen, glibc NSS modules, loader audit outside the stated
  environment, target CPU instruction compatibility or actual model
  inference. Trusted local packages must not change during a scan.
- Scanner/ORT executable provenance and actual scanner runtime
  dependency identity still need separate qualification and integration.
  In particular, do not treat ORT linkage as a fully static executable.
- Verify the original ARM64 Bookworm worker and Noble scanner bundles in
  a private runner and on piCorePlayer. Validate both the loader and
  actual audio/ONNX execution. Do not install or replace system glibc
  or system libstdc++ on the target.
- For target measurements capture both original and packaged binary
  identities, host system dependency hashes, ORT build and model hashes,
  and inference settings. Compare actual PCM, Mel and inference outputs;
  packaging alone does not establish parity.
- Keep the existing same-OS/architecture admission restriction until
  separately reviewed evidence exists. All SQLite access is local.

CI uses small real native C shared-library fixtures with transitive
dependencies and an actual C++ IPC fixture (not upstream Essentia).
Tests cover relocation, wrong arch, missing/conflicting libraries,
tampering, extra files and symlink rejection, and Python/Rust
fingerprint agreement plus verified worker launches. Initial fixture
validation is on Linux x86_64; actual ARM64 package and Pi evidence is
a subsequent private gate.
