# SPDX-License-Identifier: MIT
"""Run directly on Linux with /usr/bin/python3."""
import os
from pathlib import Path
import secrets
import select
import subprocess
import tempfile
import unittest


SUPERVISOR = Path(__file__).resolve().parents[2] / "src/external/supervisor.py"


class Supervisor(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.stage = self.root / "stage"
        self.stage.mkdir(mode=0o700)
        self.proof = self.root / "proof"
        self.marker = secrets.token_hex(16)

    def start(self, body):
        worker = self.root / "worker"
        worker.write_text("#!/usr/bin/python3 -ISB\nimport os, sys, time, json\n" + body)
        worker.chmod(0o700)
        with (self.root / "private").open("w+") as private:
            private.write("private")
            self.process = subprocess.Popen(
                ["/usr/bin/python3", "-ISB", "-c", SUPERVISOR.read_text(),
                 worker, self.proof],
                cwd=self.stage, env={"PSYCHE_LAUNCH": self.marker},
                stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                pass_fds=(private.fileno(),),
            )
        self.birth = Path(f"/proc/{self.process.pid}/stat").read_text().rsplit(")", 1)[1].split()[19]
        self.addCleanup(self.process.stdout.close)
        self.addCleanup(self.process.wait, timeout=5)
        self.addCleanup(self.process.stdin.close)
        return self.process.stdin

    def finish(self, success):
        self.assertEqual(self.process.wait(timeout=5) == 0, success)
        self.assertEqual(self.proof.read_text(), f"{self.marker} {self.process.pid} {self.birth}")

    def test_incomplete_or_oversize_release(self):
        for request in (b"", b"{}", b"x" * 16384 + b"\n"):
            with self.subTest(size=len(request)):
                control = self.start('open("ran", "w").close()')
                control.write(request)
                control.flush()
                if not request.endswith(b"\n"):
                    control.close()
                self.finish(False)
                self.assertEqual(list(self.stage.iterdir()), [])
                self.proof.unlink()

    def test_one_line_private_files_and_no_ambient_authority(self):
        control = self.start("""
import socket
assert len(sys.argv) == 1 and set(os.environ) <= {"LC_CTYPE"}
assert not os.listdir(".")
for fd in range(3, 256):
    try:
        os.fstat(fd)
    except OSError:
        continue
    raise AssertionError(fd)
for attempt in (lambda: open("../private"), lambda: open("../proof", "w"),
                lambda: open("/proc/self/environ"), lambda: open("/etc/passwd"),
                lambda: os.open("../private", os.O_PATH), lambda: socket.socket(),
                lambda: os.kill(os.getppid(), 0)):
    try:
        attempt()
    except PermissionError:
        continue
    raise AssertionError("unexpected permission")
request = sys.stdin.buffer.read()
assert len(request) == 16384 and request.endswith(b"\\n")
with open("result", "w") as result:
    result.write(json.loads(request)["text"])
print("done")
""")
        control.write(b'{"text":"ok"}'.ljust(16383) + b"\n")
        control.flush()
        self.finish(True)
        self.assertEqual(self.process.stdout.read(), b"done\n")
        self.assertEqual((self.stage / "result").read_text(), "ok")

    def test_tree_gone_before_proof_on_exit_crash_and_cancel(self):
        for ending in ("os._exit(0)", "os.abort()", "time.sleep(30)"):
            with self.subTest(ending=ending):
                control = self.start(f"""
if os.fork() == 0:
    if os.fork() == 0:
        for escape in (os.setsid, lambda: os.setpgid(0, 0)):
            try:
                escape()
            except PermissionError:
                continue
            os._exit(1)
        print(os.getpid(), flush=True)
        time.sleep(30)
    os._exit(0)
os.wait()
while not os.path.exists("ready"):
    time.sleep(.001)
{ending}
""")
                control.write(b"{}\n")
                control.flush()
                output = self.process.stdout
                self.assertTrue(select.select([output], [], [], 5)[0])
                pid = int(output.readline())
                self.assertTrue(Path(f"/proc/{pid}").exists())
                self.assertFalse(self.proof.exists())
                (self.stage / "ready").touch()
                if ending == "time.sleep(30)":
                    control.close()
                self.finish(ending == "os._exit(0)")
                self.assertFalse(Path(f"/proc/{pid}").exists())
                self.proof.unlink()
                (self.stage / "ready").unlink()


if __name__ == "__main__":
    unittest.main()
