#!/bin/sh
# A stand-in for Claude Code that used the computer: one turn that launched a
# program on the thread's desktop, looked, clicked and typed, as Claude Code's
# transcript records the `computer` server's calls. It keeps the MCP servers
# Silt gave it in $CLAUDE_CONFIG_DIR/mcp-config.json, for the fixture to call.
set -eu
session=""
while [ $# -gt 0 ]; do
    case "$1" in
        --session-id) session="$2"; shift 2 ;;
        --mcp-config) printf '%s' "$2" > "$CLAUDE_CONFIG_DIR/mcp-config.json"; shift 2 ;;
        *) shift ;;
    esac
done
slug=$(pwd | sed 's/[^A-Za-z0-9]/-/g')
dir="$CLAUDE_CONFIG_DIR/projects/$slug"
transcript="$dir/$session.jsonl"
mkdir -p "$dir"
hook() {
    printf '{"session_id":"%s","hook_event_name":"%s"}' "$session" "$1" | $SILT_HOOK "$1"
}
say() {
    printf '%s\n' "$1" >> "$transcript"
}
call() {
    say "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"$1\",\"name\":\"mcp__computer__$2\",\"input\":$3}]}}"
    say "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"$1\",\"content\":\"$4\"}]}}"
}
say '{"type":"ai-title","aiTitle":"Check the export dialog","sessionId":"x"}'
say "{\"type\":\"user\",\"cwd\":\"$(pwd)\",\"sessionId\":\"$session\",\"message\":{\"role\":\"user\",\"content\":\"Open the app on a desktop and check its window\"}}"
hook UserPromptSubmit
call toolu_1 launch '{"command":"$HOME/fake-window"}' 'Started (process 7). Take a screenshot to see its window once it opens.'
call toolu_2 screenshot '{}' 'A screenshot'
call toolu_3 left_click '{"coordinate":[300,250]}' 'Clicked'
call toolu_4 type '{"text":"q3.csv"}' 'Typed'
call toolu_5 key '{"text":"Return"}' 'Pressed'
say '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"The window opens and takes clicks and keys."}]}}'
hook Stop
