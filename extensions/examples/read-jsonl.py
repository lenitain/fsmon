#!/usr/bin/env python3
"""Read the fsmon JSONL event stream."""

import json
import os
import sys
from collections import deque

LOG = os.path.expanduser(
    os.environ.get("XDG_STATE_HOME", "~/.local/state") + "/fsmon/events.jsonl"
)

if not os.path.isfile(LOG):
    sys.exit(f"event stream not found: {LOG}")

# Show the last 5 events without loading the whole stream.
print("=== last 5 events ===")
with open(LOG) as fh:
    for line in deque(fh, maxlen=5):
        ev = json.loads(line)
        print(f"  {ev['time']}  {ev['event_type']:12}  {ev['group']:10}  {ev['path']}")

print()
print("=== how to follow the stream ===")
print(f"  tail -F {LOG} | jq '.'")
print(f"  jq 'select(.group == \"nginx\")' {LOG}")
