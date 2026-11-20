#!/bin/sh
# Builds tako, runs the agent tests, and runs the real-omp end-to end check.
# Output goes to target/verify-*.log (read by whoever asked you to run this).
cd "$(dirname "$0")/.." || exit 1
mkdir -p target
{
  echo "== $(date)"; sw_vers 2>/dev/null; cargo --version; command -v omp; omp --version 2>&1 | head -1
} > target/verify-env.log 2>&1
echo "1/3 building tako (cargo build --release)…"
cargo build --release > target/verify-build.log 2>&1; echo "exit $?" >> target/verify-build.log
echo "2/3 agent unit tests…"
cargo test agent:: -- --test-threads=1 > target/verify-test.log 2>&1; echo "exit $?" >> target/verify-test.log
echo "3/3 real omp end-to-end (can take a minute)…"
cargo test omp_edits_a_file -- --ignored --nocapture --test-threads=1 > target/verify-omp.log 2>&1; echo "exit $?" >> target/verify-omp.log
tail -n 3 target/verify-build.log target/verify-test.log target/verify-omp.log
