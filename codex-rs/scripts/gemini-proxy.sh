#!/usr/bin/env bash
set -e

# Change to the repository root
cd "$(dirname "$0")/.."

echo "Current directory: $(pwd)"

# Check if .env exists
if [ ! -f ".env" ]; then
    echo "❌ .env file not found. Please create one with GEMINI_API_KEYS=key1,key2."
    exit 1
fi

# Load variables from .env
set -a
source .env
set +a

if [ -z "$GEMINI_API_KEYS" ]; then
    if [ ! -z "$GEMINI_API_KEY" ]; then
        # Fallback to single key if available
        GEMINI_API_KEYS="$GEMINI_API_KEY"
    else
        echo "❌ GEMINI_API_KEYS is not set in .env"
        exit 1
    fi
fi

echo "🚀 Building codex-responses-api-proxy (if needed)..."
cargo build -p codex-responses-api-proxy

echo "🚀 Starting Gemini Proxy in a new iTerm tab..."

# We use osascript to open a new iTerm tab
osascript <<EOF
tell application "iTerm"
    if not (exists window 1) then
        create window with default profile
    end if
    tell current window
        create tab with default profile
        tell current session
            write text "cd \"$(pwd)\""
            write text "set -a; source .env; set +a; if [ -z \"\$GEMINI_API_KEYS\" ]; then GEMINI_API_KEYS=\"\$GEMINI_API_KEY\"; fi; printenv GEMINI_API_KEYS | cargo run --bin codex-responses-api-proxy -- --upstream-url https://generativelanguage.googleapis.com/v1beta/openai/chat/completions --port 3030 --gemini-bridge --dump-dir /tmp/codex-proxy-dump"
        end tell
    end tell
end tell
EOF

echo ""
echo "✅ Proxy launched in a new iTerm tab!"
echo ""
echo "=============================================="
echo "Reminder for ~/.codex/config.toml settings:"
echo ""
echo "[model_providers.gemini]"
echo "name = \"Gemini Proxy\""
echo "base_url = \"http://localhost:3030/v1\""
echo "wire_api = \"responses\""
echo "requires_openai_auth = false"
echo ""
echo "model_provider = \"gemini\""
echo "model = \"gemini-3-flash-preview\""
echo "=============================================="
