#!/usr/bin/env bash
# fsmon JSONL event stream examples
# Uses standard tools: tail, jq
set -euo pipefail

LOG="${XDG_STATE_HOME:-$HOME/.local/state}/fsmon/events.jsonl"

if [ ! -f "$LOG" ]; then
    echo "event stream not found: $LOG" >&2
    echo "Tip: start the daemon first: sudo fsmon daemon &" >&2
    exit 1
fi

echo "=== recent 5 events ==="
tail -n 5 "$LOG" | jq -r '"  \(.time)  \(.event_type)  \(.group)  \(.path)"'

echo
echo "=== one cmd group ==="
echo "  jq 'select(.group == \"nginx\")' \"$LOG\""
echo
echo "=== real-time tail ==="
echo "  tail -F \"$LOG\" | jq --unbuffered '.'  # Ctrl+C to stop"
