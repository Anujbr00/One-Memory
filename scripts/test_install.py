"""Installer failures must leave an existing binary untouched."""
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"
ARCHIVE = "memoryd-0.1.0-beta.1-linux-x86_64.tar.gz"


class InstallerTests(unittest.TestCase):
    def run_install(self, mode="ok"):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            commands = root / "commands"
            commands.mkdir()
            prefix = root / "chosen prefix"
            (prefix / "bin").mkdir(parents=True)
            existing = prefix / "bin/memoryd"
            existing.write_text("existing binary")
            binary = b"#!/bin/sh\necho 'memoryd 0.1.0-beta.1'\n"
            if mode == "cannot-run":
                binary = b"#!/bin/sh\nexit 1\n"
            with tarfile.open(root / ARCHIVE, "w:gz") as archive:
                member = tarfile.TarInfo(ARCHIVE.removesuffix(".tar.gz") + "/memoryd")
                member.size = len(binary)
                member.mode = 0o755
                archive.addfile(member, io.BytesIO(binary))
            digest = hashlib.sha256((root / ARCHIVE).read_bytes()).hexdigest()
            if mode == "bad-checksum":
                digest = "0" * 64
            (root / "SHA256SUMS").write_text(f"{digest}  {ARCHIVE}\n")
            scripts = {
                "uname": '#!/bin/sh\ncase "$1" in -s) echo Linux;; -m) echo x86_64;; esac\n',
                "gh": """#!/bin/sh
[ "$1" = auth ] && exit 0
[ "$INSTALL_TEST_MODE" = download-fails ] && exit 1
while [ "$#" -gt 0 ]; do
    if [ "$1" = --dir ]; then shift; destination=$1; fi
    shift
done
cp "$INSTALL_TEST_FIXTURE/"*.tar.gz "$INSTALL_TEST_FIXTURE/SHA256SUMS" "$destination/"
""",
            }
            if mode == "unsupported":
                scripts["uname"] = "#!/bin/sh\necho Darwin\n"
            for name, script in scripts.items():
                path = commands / name
                path.write_text(script)
                path.chmod(0o755)
            result = subprocess.run(
                ["sh", str(INSTALLER), "--prefix", str(prefix)],
                env={**os.environ, "PATH": f"{commands}:{os.environ['PATH']}",
                     "INSTALL_TEST_MODE": mode, "INSTALL_TEST_FIXTURE": str(root)},
                capture_output=True, text=True,
            )
            self.assertEqual(list((prefix / "bin").glob(".memoryd-install.*")), [])
            if mode == "ok":
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(existing.read_bytes(), binary)
                self.assertTrue(os.access(existing, os.X_OK))
            else:
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(existing.read_text(), "existing binary")

    def test_success_with_spaces(self):
        self.run_install()

    def test_checksum_failure_preserves_existing(self):
        self.run_install("bad-checksum")

    def test_download_failure_preserves_existing(self):
        self.run_install("download-fails")

    def test_incompatible_binary_preserves_existing(self):
        self.run_install("cannot-run")

    def test_unsupported_platform_preserves_existing(self):
        self.run_install("unsupported")


if __name__ == "__main__":
    unittest.main()
