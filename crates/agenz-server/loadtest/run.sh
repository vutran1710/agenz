#!/usr/bin/env sh
# Load test for agenz-server: 256 concurrent runs (prompt step against a mock
# OpenAI-compatible gateway, then an HTTP tool step) over real TCP, in one process.
# Extra flags pass through: --concurrency N --runs N --latency-ms N
set -eu
cd "$(dirname "$0")/../../.."
exec cargo run --release -q -p agenz-server --example loadtest -- "$@"
