"""A small MCP server over stdio, for the agenz-tools tests.

Usage: mcp_stdio_server.py <mode> <log file>

  legacy  answers `initialize` with 2025-11-25 and refuses calls before
          `notifications/initialized`.
  modern  refuses `initialize` (method not found); calls must carry the 2026-07-28
          version in `_meta`.

Tools: echo (pings the client, then returns its arguments and two environment
variables), pid (the process id), slow (answers after 10s), fail (isError), exit (writes
to stderr and exits with status 3). Every message received is appended to the log file,
one JSON object per line. Calls run on their own threads.
"""

import json
import os
import sys
import threading
import time

mode, log_path = sys.argv[1], sys.argv[2]
out_lock = threading.Lock()
pings = {}
initialized = mode == "modern"


def send(msg):
    with out_lock:
        sys.stdout.write(json.dumps(msg) + "\n")
        sys.stdout.flush()


def log(msg):
    with open(log_path, "a") as f:
        f.write(json.dumps(msg) + "\n")


def text(id, value, is_error=False):
    send({"jsonrpc": "2.0", "id": id,
          "result": {"content": [{"type": "text", "text": value}], "isError": is_error}})


def error(id, code, message):
    send({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})


def call(id, params):
    name = params.get("name")
    args = params.get("arguments", {})
    meta = params.get("_meta", {})
    if mode == "modern" and meta.get("io.modelcontextprotocol/protocolVersion") != "2026-07-28":
        return error(id, -32022, "Unsupported protocol version")
    if not initialized:
        return error(id, -32000, "Server not initialized")
    if name == "echo":
        done = threading.Event()
        ping_id = "srv-%s" % id
        pings[ping_id] = done
        send({"jsonrpc": "2.0", "id": ping_id, "method": "ping"})
        done.wait(5)
        env = {k: os.environ.get(k) for k in ("AGENZ_TEST_VAR", "HOME")}
        text(id, json.dumps({"echo": args, "env": env}))
    elif name == "pid":
        text(id, str(os.getpid()))
    elif name == "slow":
        time.sleep(10)
        text(id, "late")
    elif name == "fail":
        text(id, "quota exceeded", True)
    elif name == "exit":
        sys.stderr.write("fatal: out of cheese\n")
        sys.stderr.flush()
        os._exit(3)
    else:
        error(id, -32602, "Unknown tool: %s" % name)


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    log(msg)
    method = msg.get("method")
    if method is None:
        done = pings.pop(msg.get("id"), None)
        if done:
            done.set()
    elif method == "initialize":
        if mode == "modern":
            error(msg["id"], -32601, "Method not found")
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {
                "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
                "serverInfo": {"name": "fixture", "version": "1"}}})
    elif method == "notifications/initialized":
        initialized = True
    elif method == "tools/call":
        threading.Thread(target=call, args=(msg["id"], msg.get("params", {})), daemon=True).start()
