"""Exercise the EC2 user-data service against token-only test metadata."""
import hashlib
import http.server
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "opt-in/verified-user-data"


class Metadata(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_PUT(self):
        if self.path != "/latest/api/token" or not self.headers.get("X-aws-ec2-metadata-token-ttl-seconds"):
            self.send_error(400)
            return
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"test-token")

    def do_GET(self):
        if self.path != "/latest/user-data" or self.headers.get("X-aws-ec2-metadata-token") != "test-token":
            self.send_error(401)
            return
        self.send_response(200)
        self.end_headers()
        self.wfile.write(self.server.payload)


class VerifiedUserDataTest(unittest.TestCase):
    def run_payload(self, pinned, served):
        with tempfile.TemporaryDirectory() as temp:
            digest = Path(temp) / "user-data.sha256"
            digest.write_text(hashlib.sha256(pinned).hexdigest() + "\n")
            with http.server.HTTPServer(("127.0.0.1", 0), Metadata) as server:
                server.payload = served
                thread = threading.Thread(target=server.serve_forever)
                thread.start()
                try:
                    env = dict(os.environ, METADATA_URL=f"http://127.0.0.1:{server.server_port}",
                               USER_DATA_DIGEST_FILE=str(digest), TMPDIR=temp)
                    return subprocess.run(["/bin/sh", str(SCRIPT)], env=env,
                                          capture_output=True, text=True, timeout=10)
                finally:
                    server.shutdown()
                    thread.join()

    def test_only_matching_payload_executes(self):
        trusted = b"echo trusted-payload\n"
        result = self.run_payload(trusted, trusted)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("trusted-payload", result.stdout)
        result = self.run_payload(trusted, b"echo mismatched-payload\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("digest mismatch", result.stdout)
        self.assertNotIn("mismatched-payload", result.stdout)

    def test_payload_failure_is_reported(self):
        payload = b"exit 7\n"
        result = self.run_payload(payload, payload)
        self.assertEqual(result.returncode, 7)
        self.assertIn("status 7", result.stdout)


if __name__ == "__main__":
    unittest.main()
