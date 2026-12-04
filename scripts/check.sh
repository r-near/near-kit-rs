#!/usr/bin/env bash
# What CI's Lint, Test, Docs and Public API jobs check, in one local run.
# The sandbox integration suite (Docker), wasm targets and feature subsets stay
# CI-only; see .github/workflows/ci.yml.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
RUSTDOCFLAGS=-Dwarnings cargo doc --workspace --no-deps
cargo test --workspace --all-features --exclude near-kit-sandbox
python3 scripts/check-policy.py
scripts/public-api.sh
