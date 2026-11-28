#!/bin/sh
# fixture.sh's world, and a second fork whose merge request has a binary
# file both sides changed: the fork first, then its target, so the target's
# bytes would win were nobody asked. Prints fixture.sh's details with this
# fork and its merge request.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
silt="${SILT:-$root/target/debug/silt}"
world=$("$here/fixture.sh" | tail -n 1)
field() { printf '%s' "$world" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }
work=$(field work)
thread=$(field thread)
trap 'status=$?; [ "$status" -eq 0 ] || "$here/abandon.sh" "$work" "$silt"; exit "$status"' EXIT
export SILT_HOME="$work/silt" SILT_VOICE_BIN="${SILT_VOICE_BIN:-/nonexistent}" CLAUDE_CONFIG_DIR="$work/claude" HOME="$work/home"
unset CODEX_HOME GEMINI_CLI_HOME COPILOT_HOME XDG_DATA_HOME XDG_CONFIG_HOME
export SILT_CLAUDE_BIN="$here/fake-claude.sh" SILT_HOOK="$silt hook"
repo="$work/repo"
cd "$repo"
session=$(sed -n 's/\.jsonl$//p' <<EOF
$(ls "$CLAUDE_CONFIG_DIR/projects/$(pwd | sed 's/[^A-Za-z0-9]/-/g')")
EOF
)
# A turn of the thread's own session takes in what changed in its clone.
turn() {
    for event in UserPromptSubmit Stop; do
        printf '{"session_id":"%s","hook_event_name":"%s"}' "$session" "$event" | "$silt" hook "$event" > /dev/null
    done
}
# Waits for `silt <args>` to print `text`.
until_says() {
    text=$1
    shift
    for _ in $(seq 100); do
        "$silt" "$@" 2> /dev/null | grep -qF -- "$text" && return 0
        sleep 0.1
    done
    echo "silt $* never said $text" >&2
    return 1
}

mkdir -p assets
head -c 18000 /dev/zero | tr '\0' 'b' | sed '1s/^/\x89PNG/' > assets/logo.png
turn
until_says assets/logo.png diff "$thread"
FAKE_SAY="A new logo" FAKE_LINE="fn logo() {}" "$silt" fork "$thread" > "$work/binary-fork.out" 2>&1
fork=$("$silt" log | awk '/fork of/ { print $1 }' | grep -vx "$(field fork)" | head -n 1)
checkout=$(sed -n 's/.*, in //p' "$work/binary-fork.out" | tail -n 1)
head -c 24576 /dev/zero | tr '\0' 'f' | sed '1s/^/\x89PNG/' > "$checkout/assets/logo.png"
until_says "Binary files a/assets/logo.png" diff "$fork"
head -c 19251 /dev/zero | tr '\0' 't' | sed '1s/^/\x89PNG/' > assets/logo.png
turn
"$silt" mr create --thread "$fork" --title "A new logo" > /dev/null
mr=$("$silt" mr list | awk '/A new logo/ { print $1 }')
until_says "assets/logo.png: both changed this binary file" mr show "$mr"
printf '%s' "$world" | sed "s/\"fork\":\"[^\"]*\"/\"fork\":\"$fork\",\"mr\":\"$mr\"/"
printf '\n'
