#!/bin/bash
# Installs one harness, at the version that was compared, into .rivals/NAME: setup.sh NAME
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p ".rivals/$1"
cd ".rivals/$1"
from_npm() { npm install --prefix . --no-audit --no-fund --loglevel=error "$1"; }
case $1 in
  opencode) from_npm @opencode/cli@2.6.7 ;;
  codex) from_npm @openai/codex@0.180.0 ;;
  claude) from_npm @anthropic-ai/claude-code@2.1.358 ;;
  dsh) from_npm @deepseek-ai/dsh@0.3.0-rc.5 ;;
  gemini) from_npm @google/gemini-cli@0.74.1 ;;
  # Always the newest: Google offers no other. It was 1.6.4.
  antigravity) curl -fsSL https://antigravity.google/cli/install.sh | HOME=$PWD bash -s -- --dir "$PWD/node_modules/.bin" ;;
  hermes)
    python3 -m venv .
    bin/pip install --quiet hermes-agent==0.19.0
    ;;
  # Not a harness but a public set of tasks, see intercode.py.
  intercode)
    [ -d repo ] || git init -q repo
    git -C repo fetch -q --depth 1 https://github.com/princeton-nlp/intercode c3e46d827cfc9d4c704ec078f7abf9f41e3191d8
    git -C repo checkout -q --detach FETCH_HEAD
    ;;
  harness2)
    [ -d repo ] || git init -q repo
    git -C repo fetch -q --depth 1 https://github.com/google-research/harness2 6868817518876de8fd170c6a8354daca273b6191
    git -C repo checkout -q --detach FETCH_HEAD
    # What harness2-setup does for every benchmark: OpenCode 1.14.18 from source, run by Bun.
    python3 -m venv .
    bin/pip install --quiet -e repo
    bin/python -c '
from harness2 import config, install
install.clone("opencode")
install.patch("opencode")
install.run(["npm", "install", "--prefix", config.DEPENDENCIES / "tools", "bun@1.3.11"])
install.run([config.BUN, "install", "--frozen-lockfile", "--ignore-scripts"], cwd=config.OPENCODE_DIR)'
    ;;
  *) echo "unknown harness: $1" >&2 && exit 1 ;;
esac
