#!/bin/bash
# Starts one harness on one job, the way `sahayak bench --with NAME='.../run.sh NAME'` wants it:
# $PROMPT, $MODEL and $URL come from there, the current folder is the job's, the answer goes to
# stdout. Every harness may do everything without asking, has a home of its own and sees nothing
# else of this computer's settings. Unless a comment says otherwise, it is set up as described on
# https://docs.ollama.com/integrations, which also asks for a window of 64k tokens. On top of that
# come settings for more patience: a slow computer can need more than their usual one to five
# minutes for the first word, and giving up means that it starts all over.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
name=$1
rival="$here/.rivals/$name"
home="$rival/home"
window=65536
mkdir -p "$home"
clean() {
  exec env -i PATH="$rival/node_modules/.bin:$rival/bin:$(dirname "$(readlink -f "$(command -v node)")"):/usr/local/bin:/usr/bin:/bin" \
    HOME="$home" LANG=C.UTF-8 TERM=dumb NO_COLOR=1 DO_NOT_TRACK=1 "$@"
}
opencode_settings() {
  mkdir -p "$home/.config/opencode"
  cat > "$home/.config/opencode/opencode.json" <<T
{"\$schema": "https://opencode.ai/config.json", "autoupdate": false, "share": "disabled",
 "provider": {"ollama": {"npm": "@ai-sdk/openai-compatible", "name": "Ollama", "options": {"baseURL": "$URL/v1", "timeout": 1800000, "headerTimeout": 1800000, "chunkTimeout": 1800000},
  "models": {"$MODEL": {"name": "$MODEL", "limit": {"context": $window, "output": 8192}}}}}}
T
}
case $name in
  opencode)
    opencode_settings
    clean opencode run --standalone --auto -m "ollama/$MODEL" "$PROMPT"
    ;;
  codex)
    mkdir -p "$home/.codex"
    cat > "$home/.codex/config.toml" <<T
model = "$MODEL"
model_provider = "local"
model_context_window = $window
web_search = "disabled"
[model_providers.local]
name = "Ollama"
base_url = "$URL/v1/"
wire_api = "responses"
stream_idle_timeout_ms = 1800000
T
    clean codex exec --skip-git-repo-check --dangerously-bypass-approvals-and-sandbox "$PROMPT"
    ;;
  claude)
    # It takes unknown models for ones with a million tokens unless it is told otherwise.
    clean ANTHROPIC_BASE_URL="$URL" ANTHROPIC_AUTH_TOKEN=ollama ANTHROPIC_API_KEY= IS_SANDBOX=1 \
      CLAUDE_CODE_MAX_CONTEXT_TOKENS=$window CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
      API_TIMEOUT_MS=1800000 API_FORCE_IDLE_TIMEOUT=0 CLAUDE_ENABLE_STREAM_WATCHDOG=0 CLAUDE_ENABLE_BYTE_WATCHDOG=0 \
      claude -p "$PROMPT" --model "$MODEL" --dangerously-skip-permissions
    ;;
  dsh)
    # The settings that `ollama launch dsh` writes, as a patch: this version reads no settings.yaml.
    cat > "$home/local.yml" <<T
- id: agent-default-model
  config: {provider: ollama, model: "$MODEL"}
- id: llm-pi-ai
  config:
    providers:
      ollama:
        apiKeyEnv: OLLAMA_LAUNCH_DSH_API_KEY
        api: openai-completions
        baseURL: $URL/v1
        displayName: Ollama
        timeoutMs: 1800000
        streamIdleTimeoutMs: 1800000
        models: [{id: "$MODEL", name: "$MODEL", contextWindow: $window, input: [text]}]
T
    # Whatever its settings say, Node.js gives up after five minutes without this.
    cat > "$home/patience.cjs" <<T
const { Agent, setGlobalDispatcher } = require("$rival/node_modules/undici");
setGlobalDispatcher(new Agent({ headersTimeout: 1800000, bodyTimeout: 1800000 }));
T
    clean OLLAMA_LAUNCH_DSH_API_KEY=ollama NODE_OPTIONS="--require $home/patience.cjs" \
      dsh --profile headless --patch "$home/local.yml" --permission-mode danger-full-access "$PROMPT"
    ;;
  hermes)
    mkdir -p "$home/.hermes"
    cat > "$home/.hermes/config.yaml" <<T
model:
  default: $MODEL
  provider: custom
  base_url: $URL/v1
  api_key: local
  context_length: $window
  ollama_num_ctx: $window
T
    clean HERMES_HOME="$home/.hermes" HERMES_YOLO_MODE=1 HERMES_LOCAL_STREAM_STALE_TIMEOUT=1800 hermes -z "$PROMPT"
    ;;
  openclaw)
    # 32k is what its own setup takes for a local model.
    cat > "$home/openclaw.json" <<T
{"agents": {"defaults": {"model": {"primary": "ollama/$MODEL"}}},
 "models": {"providers": {"ollama": {"baseUrl": "$URL", "apiKey": "ollama-local", "api": "ollama", "timeoutSeconds": 1800,
  "models": [{"id": "$MODEL", "name": "$MODEL", "input": ["text"], "contextTokens": 32768, "params": {"num_ctx": 32768}}]}}}}
T
    clean openclaw agent exec --config "$home/openclaw.json" "$PROMPT"
    ;;
  # These two only speak Google's API, so gemini.py translates between them and the model server.
  gemini | antigravity)
    [ -n "${TRANSLATED:-}" ] || TRANSLATED=1 exec python3 -I "$here/gemini.py" "$0" "$name"
    if [ "$name" = gemini ]; then
      mkdir -p "$home/.gemini"
      echo '{"security": {"auth": {"selectedType": "gemini-api-key"}}, "privacy": {"usageStatisticsEnabled": false},
             "general": {"disableAutoUpdate": true}, "model": {"requestTimeoutMs": 1800000}}' > "$home/.gemini/settings.json"
      clean GEMINI_API_KEY=local GOOGLE_GEMINI_BASE_URL="$URL" GEMINI_TELEMETRY_ENABLED=false \
        gemini -m "$MODEL" --yolo --skip-trust -p "$PROMPT"
    fi
    mkdir -p "$home/.gemini/antigravity-cli"
    echo '{"modelProvider": "gemini"}' > "$home/.gemini/antigravity-cli/settings.json"
    clean GEMINI_API_KEY=local GOOGLE_GEMINI_BASE_URL="$URL" AGY_CLI_DISABLE_AUTO_UPDATE=true \
      agy --no-server --dangerously-skip-permissions -p "$PROMPT"
    ;;
  harness2)
    opencode_settings
    # Not in its home, because git ignores that, and then its search leaves out all subfolders.
    clean PROMPT="$PROMPT" HARNESS2_SOLVER_MODEL="ollama/$MODEL" HARNESS2_RUNS_DIR=/tmp/harness2-runs python "$here/harness2_jobs.py"
    ;;
  *) echo "unknown harness: $name" >&2 && exit 1 ;;
esac
