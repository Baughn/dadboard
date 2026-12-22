#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

echo "==> 1/3 Rust server unit + proptest + cross-lang vector"
cargo test --manifest-path "$ROOT/server/Cargo.toml"

echo "==> 2/3 Web UI unit + error-boundary + factory-invariant tests"
node --test "$ROOT/web/test/board.test.mjs"

echo "==> 3/3 Android :core JVM unit + Rust->Kotlin ECDSA vector + 3,000-sequence fuzz tests"
if command -v gradle >/dev/null 2>&1; then
  gradle -p "$ROOT/android" :core:test --no-daemon
else
  nix shell nixpkgs#jdk17 nixpkgs#gradle --command gradle -p "$ROOT/android" :core:test --no-daemon
fi

echo "==> All automated Dadboard test suites passed!"
