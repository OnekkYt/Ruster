#!/bin/bash
# Tests the VS Code extension and packs it into target/ruster-<version>.vsix. Needs node, and npm to fetch vsce.
set -euo pipefail
cd "$(dirname "$0")"
root=$(cd ../.. && pwd)
(cd "$root" && cargo build -q)
node test.js
mkdir -p "$root/target"
out=$root/target/ruster-$(node -p 'require("./package.json").version').vsix
npx --yes @vscode/vsce@3 package --no-dependencies --allow-missing-repository --skip-license -o "$out"
