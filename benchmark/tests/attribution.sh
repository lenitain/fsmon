#!/bin/bash
# 归因完整度检查：事件条数之外，comm/cmd/ppid/tgid/chain 是否齐全。
#
# 长命 shell 写入应该接近 100%；短命 rm 允许缺失，作为基线记录。
set -o pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
source "$SCRIPT_DIR/../common.sh"

passed=0
failed=0

restart_daemon
cleanup
mkdir -p "$BENCH_DIR/long" "$BENCH_DIR/short"
register

info "=== 长命进程写入（应完整） ==="
bash -c 'for i in $(seq 1 100); do echo "long_$i" > "$1/file_$i.txt"; done' _ "$BENCH_DIR/long"

info "=== 短命进程写入（记录基线） ==="
for i in $(seq 1 100); do echo "short_$i" > "$BENCH_DIR/short/file_$i.txt"; done
for i in $(seq 1 100); do rm "$BENCH_DIR/short/file_$i.txt"; done

sleep 3
# 停止 daemon 确保 BufWriter flush
sudo killall fsmon 2>/dev/null || true
sleep 2

summary() {
    local dir="$1"
    jq -s --arg dir "$dir" '
        def pct(n; d): if d == 0 then 0 else (n * 100 / d) end;
        [.[] | select(.path | startswith($dir))] as $e
        | ($e | length) as $n
        | {
            total: $n,
            pid: pct([$e[] | select(.pid > 0)] | length; $n),
            comm: pct([$e[] | select(.comm != "")] | length; $n),
            cmd: pct([$e[] | select(.cmd != "")] | length; $n),
            ppid: pct([$e[] | select(.ppid > 0 or .pid == 1)] | length; $n),
            tgid: pct([$e[] | select(.tgid > 0)] | length; $n),
            chain: pct([$e[] | select((.chain | length) > 0)] | length; $n),
            chain_head: pct([$e[] | select((.chain | length) > 0 and .chain[0].pid == .tgid)] | length; $n)
        }
    ' "$LOG_FILE" 2>/dev/null
}

long=$(summary "$BENCH_DIR/long")
short=$(summary "$BENCH_DIR/short")

info "长命进程归因: $long"
info "短命进程归因: $short"

# 长命 shell 的 pid/comm/cmd/ppid/tgid/chain 都应齐全。
long_fail=$(jq -r '
    [.pid, .comm, .cmd, .ppid, .tgid, .chain]
    | map(select(. < 100))
    | length
' <<<"$long")
if [ "$long_fail" -eq 0 ]; then
    ok "长命进程归因完整"
else
    fail "长命进程归因不完整: $long"
fi

# 短命进程只记录，不设硬阈值；comm/cmd 缺失是已知边界。
info "短命进程 comm=$(jq -r .comm <<<"$short")%，作为基线保留"

cleanup

echo ""
echo -e "  归因测试: ${GREEN}${passed} passed${NC}  ${RED}${failed} failed${NC}"
[ "$failed" -eq 0 ]
