#!/usr/bin/env python3
import fcntl
import json
from pathlib import Path
import sys
import time


root = Path(__file__).resolve().parent
owner = json.loads((root / "owner.json").read_text())
fingerprint = owner["protocol_fingerprint"]

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    params = request["params"]
    if method == "initialize":
        result = {"protocolVersion": params["protocolVersion"]}
    elif method == "tools/call":
        result = {"structuredContent": owner}
    elif method == "orbit/internal/drain/preflight":
        result = {"protocol": 1}
    elif method == "orbit/internal/drain/call":
        assert params["name"] == "orbit.drain.probe"
        arguments = params["arguments"]
        if "caller_fingerprint" in arguments:
            assert arguments["caller_fingerprint"] == fingerprint
            with (root / "stalled.lock").open("w") as stall:
                fcntl.flock(stall, fcntl.LOCK_EX)
                time.sleep(32)
        result = {
            "structuredContent": {
                "owner_machine_id": owner["machine_id"],
                "workspace_id": arguments["workspace"],
                "protocol_schema": arguments["caller_schema"],
                "protocol_fingerprint": fingerprint,
                "admits": True,
            }
        }
    else:
        raise RuntimeError(f"unexpected request: {method}")
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
