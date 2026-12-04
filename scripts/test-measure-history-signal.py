#!/usr/bin/env python3
"""Exercise the history measurement CLI with escaped payloads."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent.parent


class HistorySignalTest(unittest.TestCase):
    def test_escaping_is_not_envelope(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".orbit/tmp") as scratch:
            bundle = Path(scratch) / "task"
            bundle.mkdir()
            payload = '"line"\n café'
            row = {"body": payload, "id": "x"}
            (bundle / "comments.jsonl").write_text(json.dumps(row) + "\n")
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/measure-history-signal.py"), scratch, "--json"],
                capture_output=True, text=True, check=True)
            surface = json.loads(result.stdout)["surfaces"][1]
            payload_bytes = len(payload.encode("utf-8"))
            envelope = len(json.dumps({"body": "", "id": "x"}, ensure_ascii=False).encode())
            self.assertEqual(surface["payload_bytes"], payload_bytes)
            self.assertEqual(surface["ratio_total_bytes"], envelope + payload_bytes)
            self.assertEqual(surface["boilerplate_ratio"], round(envelope / (envelope + payload_bytes), 3))


if __name__ == "__main__":
    unittest.main()
