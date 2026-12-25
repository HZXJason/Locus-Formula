#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
if ! command -v wasm-bindgen >/dev/null || [ "$(wasm-bindgen --version)" != "wasm-bindgen 0.2.130" ]; then
    echo "Install wasm-bindgen-cli 0.2.130. See docs/wasm.md." >&2
    exit 1
fi
cargo build --release --locked -p locus-formula-web --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir web/pkg --out-name core \
    "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/locus_formula_web.wasm"
node web/bundle.mjs
