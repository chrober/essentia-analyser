"""Real local ELF closure tests; no Essentia, model or redistributed binary."""
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import package_essentia_worker_linux as pack


class LoaderOutputTests(unittest.TestCase):
    def test_named_and_anonymous_kernel_objects(self):
        mapped = "libc.so.6 => /lib/libc.so.6 (0x1234)"
        named = "linux-vdso.so.1 (0x0000ff42)\n" + mapped
        anonymous = "(0x0000ff42)\n" + mapped
        self.assertEqual(list(pack.loader_object_lines(named, "aarch64")), [mapped])
        self.assertEqual(list(pack.loader_object_lines(named, "x86_64")), [mapped])
        self.assertEqual(list(pack.loader_object_lines(anonymous, "aarch64")), [mapped])
        self.assertEqual(list(pack.loader_object_lines(anonymous, "x86_64")), anonymous.splitlines())
        self.assertEqual(list(pack.loader_object_lines("(0x1)\n" + named, "aarch64")), [mapped])
        for bad in ("(0x1)\n(0x2)", "linux-vdso.so.1 (0x1)\n(0x2)", mapped + "\n(0x2)"):
            with self.assertRaisesRegex(ValueError, "Unexpected non-leading"):
                list(pack.loader_object_lines(bad, "aarch64"))
        with self.assertRaisesRegex(ValueError, "Duplicate loader pseudo-object"):
            list(pack.loader_object_lines("linux-vdso.so.1 (0x1)\nlinux-vdso.so.1 (0x2)", "aarch64"))
        for bad in ("(0x)", "(0xg)", "(0x123) extra", "libc.so.6 => not found",
                    "libunexpected.so (0x123)"):
            self.assertEqual(list(pack.loader_object_lines(bad, "aarch64")), [bad])


@unittest.skipUnless(sys.platform == "linux" and platform.machine() in pack.ARCH,
                     "Native GNU Linux fixture required")
class LinuxBundleTests(unittest.TestCase):
    def setUp(self):
        for tool in ("cc", "readelf", "patchelf"):
            self.assertIsNotNone(shutil.which(tool), f"Missing required test tool {tool}")
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.libs = self.root / "lib"
        self.libs.mkdir()
        self.bundle = self.root / "bundle"
        self.exe = self.root / "worker"
        (self.root / "inner.c").write_text("int inner(void) { return 42; }\n")
        (self.root / "outer.c").write_text("extern int inner(void); int outer(void) { return inner(); }\n")
        (self.root / "main.c").write_text("extern int outer(void); int main(void) { return outer() != 42; }\n")
        self.cc("-shared", "-fPIC", self.root / "inner.c", "-Wl,-soname,libinner.so.1",
                "-o", self.libs / "libinner.so.1")
        self.cc("-shared", "-fPIC", self.root / "outer.c", "-L" + str(self.libs),
                "-l:libinner.so.1", "-Wl,-soname,libouter.so.1",
                "-Wl,-rpath," + str(self.libs), "-o", self.libs / "libouter.so.1")
        self.cc(self.root / "main.c", "-L" + str(self.libs), "-l:libouter.so.1",
                "-Wl,-rpath," + str(self.libs), "-Wl,-rpath-link," + str(self.libs), "-o", self.exe)

    def cc(self, *args):
        subprocess.run(["cc", *map(str, args)], check=True)

    def package(self, roots=None):
        return pack.package(self.exe, roots or [self.libs], self.bundle, platform.machine())

    def test_recursive_closure_relocated_and_observed(self):
        before = pack.file_sha(self.exe)
        m = self.package()
        self.assertEqual(set(m["files"]), {"worker", "libinner.so.1", "libouter.so.1"})
        self.assertTrue(m["files"]["worker"]["rpath_removed"])
        self.assertEqual(m["files"]["worker"]["source_sha256"], before)
        self.assertEqual(pack.file_sha(self.exe), before)
        report = pack.verify_loader(self.bundle)
        self.assertIn("libc.so.6", report["system_files"])
        self.assertFalse(report["release_approved"])
        moved = self.root / "moved bundle"
        self.bundle.rename(moved)
        self.assertEqual(pack.verify_loader(moved), report)
        # Prove the fixture no longer depends on the original builder paths.
        shutil.rmtree(self.libs)
        subprocess.run([m["interpreter"], "--inhibit-cache", "--library-path", str(moved),
                        str(moved / "worker")], check=True, env=pack.clean_env())

    def test_missing_and_conflicting_dependencies_leave_no_output(self):
        (self.libs / "libinner.so.1").rename(self.libs / "hidden")
        with self.assertRaisesRegex(ValueError, "Unresolved dependency"):
            self.package()
        self.assertFalse(self.bundle.exists())
        (self.libs / "hidden").rename(self.libs / "libinner.so.1")
        other = self.root / "other"
        other.mkdir()
        (self.root / "different.c").write_text("int inner(void) { return 17; }\n")
        self.cc("-shared", "-fPIC", self.root / "different.c", "-Wl,-soname,libinner.so.1",
                "-o", other / "libinner.so.1")
        with self.assertRaisesRegex(ValueError, "Ambiguous dependency"):
            self.package([self.libs, other])
        self.assertFalse(self.bundle.exists())

    def test_tamper_missing_extra_and_link_rejected(self):
        self.package()
        library = self.bundle / "libinner.so.1"
        original = library.read_bytes()
        library.write_bytes(original + b"tamper")
        with self.assertRaisesRegex(ValueError, "Bundle file changed"):
            pack.verify_loader(self.bundle)
        library.write_bytes(original)
        library.unlink()
        with self.assertRaisesRegex(ValueError, "Unexpected or missing"):
            pack.verify_loader(self.bundle)
        library.symlink_to(self.libs / "libinner.so.1")
        with self.assertRaisesRegex(ValueError, "non-symlink"):
            pack.verify_loader(self.bundle)
        library.unlink()
        library.write_bytes(original)
        (self.bundle / "extra").write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "Unexpected or missing"):
            pack.verify_loader(self.bundle)

    def test_wrong_architecture_and_unsafe_manifest(self):
        wrong = "aarch64" if platform.machine() == "x86_64" else "x86_64"
        with self.assertRaisesRegex(ValueError, "Wrong ELF type or architecture"):
            pack.package(self.exe, [self.libs], self.bundle, wrong)
        self.package()
        manifest = self.bundle / pack.MANIFEST
        m = json.loads(manifest.read_text())
        m["files"]["../escape"] = m["files"]["worker"]
        manifest.write_text(json.dumps(m))
        with self.assertRaisesRegex(ValueError, "Unsafe bundle name"):
            pack.verify_files(self.bundle)

    def test_rust_cli_agrees_with_python_and_rejects_tamper(self):
        scanner = os.environ.get("ESSENTIA_SCANNER_EXE")
        if not scanner:
            self.skipTest("Rust scanner not supplied")
        self.package()
        command = [scanner, "verify-linux-deployment", "--executable", str(self.bundle / "worker")]
        actual = json.loads(subprocess.check_output(command, text=True))
        self.assertEqual(actual, pack.verify_loader(self.bundle))
        library = self.bundle / "libinner.so.1"
        library.write_bytes(library.read_bytes() + b"tamper")
        self.assertNotEqual(subprocess.run(command, capture_output=True).returncode, 0)

    def test_missing_dependency_is_not_hidden_by_pseudo_object(self):
        self.package()
        m, _ = pack.verify_files(self.bundle)
        original = pack.loader_list(self.bundle, m)
        lines = list(pack.loader_object_lines(original, platform.machine()))
        pseudo = "(0x0000ff42)" if platform.machine() == "aarch64" else "linux-vdso.so.1 (0x1234)"
        missing = [line for line in lines if not line.startswith("libinner.so.1 ")]
        with patch.object(pack, "loader_list", return_value="\n".join([pseudo] + missing)):
            with self.assertRaisesRegex(ValueError, "Loaded dependency set is incomplete"):
                pack.verify_loader(self.bundle)
        with patch.object(pack, "loader_list", return_value="\n".join([pseudo, "(0xg)"] + lines)):
            with self.assertRaisesRegex(ValueError, "Unrecognized loader resolution"):
                pack.verify_loader(self.bundle)

    def test_loader_environment_is_sanitized(self):
        self.package()
        old = os.environ.get("LD_LIBRARY_PATH")
        try:
            os.environ["LD_LIBRARY_PATH"] = str(self.root / "outside")
            self.assertNotIn("LD_LIBRARY_PATH", pack.clean_env())
            self.assertEqual(pack.verify_loader(self.bundle)["manifest_sha256"],
                             pack.file_sha(self.bundle / pack.MANIFEST))
        finally:
            if old is None:
                os.environ.pop("LD_LIBRARY_PATH", None)
            else:
                os.environ["LD_LIBRARY_PATH"] = old


if __name__ == "__main__":
    unittest.main()
