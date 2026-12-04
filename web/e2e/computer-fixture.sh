#!/bin/sh
# A thread that added computer use in a workspace that allows it (ADR 0161), recorded with
# fake-claude-computer.sh, with its virtual desktop running and a window on it,
# started through the run's own `computer` server as the agent would. Prints
# the web UI's URL, the thread and the work dir as one JSON line.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
silt="${SILT:-$root/target/debug/silt}"
export SILT_ASK_AGENTS=0
work=$(mktemp -d /tmp/silt-computer-XXXXXX)
trap 'status=$?; [ "$status" -eq 0 ] || "$root/web/e2e/abandon.sh" "$work" "$silt"; exit "$status"' EXIT
export SILT_HOME="$work/silt"
export SILT_VOICE_BIN="${SILT_VOICE_BIN:-/nonexistent}"
export CLAUDE_CONFIG_DIR="$work/claude"
export HOME="$work/home"
unset CODEX_HOME GEMINI_CLI_HOME COPILOT_HOME XDG_DATA_HOME XDG_CONFIG_HOME
export SILT_CLAUDE_BIN="$root/web/e2e/fake-claude-computer.sh"
export SILT_HOOK="$silt hook"
mkdir -p "$HOME" "$SILT_HOME" "$CLAUDE_CONFIG_DIR" "$work/repo/src"
cd "$work/repo"
git init -q -b main
printf 'fn main() {}\n' > src/main.rs
git add .
git -c user.name=t -c user.email=t@example.com commit -q -m init

# No network on the desktop: pasta needs a user namespace a container may not give.
"$silt" workspace policy Default --computer virtual --network none > /dev/null
"$silt" daemon start > /dev/null
"$silt" claude --computer > /dev/null 2>&1
thread=$("$silt" log | awk 'NR == 1 { print $1 }')

# The run's `computer` server, as Silt gave it to the agent.
set -- $(python3 -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))["mcpServers"]["computer"]["args"]))' \
    "$CLAUDE_CONFIG_DIR/mcp-config.json")
id=$(printf '%s\n' "$@" | awk 'seen { print; exit } $0 == "--thread" { seen = 1 }')
desktop_home="$SILT_HOME/desktops/$id/home"
mkdir -p "$desktop_home"
cp "$root/target/debug/silt-fake-window" "$desktop_home/fake-window"
mcp() {
    tool=$1 arguments=$2
    shift 2
    printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"%s","arguments":%s}}\n' "$tool" "$arguments" | "$silt" "$@" > /dev/null
}
mcp launch '{"command":"$HOME/fake-window"}' "$@"
tries=0
until grep -q ready "$desktop_home/fake-window.log" 2> /dev/null; do
    tries=$((tries + 1))
    [ "$tries" -lt 200 ] || { echo "the window didn't open" >&2; exit 1; }
    sleep 0.1
done
mcp screenshot '{}' "$@"
url=$("$silt" open --no-browser | tail -n 1)
printf '{"url":"%s","thread":"%s","id":"%s","work":"%s","window":"%s"}\n' "$url" "$thread" "$id" "$work" "$desktop_home/fake-window.log"
