# fsmon extensions

Minimal examples for fsmon's two JSONL data exits.

## ① `events.jsonl` — the append-only event stream

One file, one record per line, one `group` field per record.

- `examples/read-jsonl.sh` — `tail` + `jq`
- `examples/read-jsonl.py` — the same in Python

## ② Unix socket — zero-disk real-time stream

Subscribe protocol: send JSON command → receive JSON OK → stream JSONL.

- `examples/subscribe.sh` — socat + jq (python fallback)
- `examples/subscribe.py` — socket programming in 25 lines

Adapt them to your downstream of choice.
