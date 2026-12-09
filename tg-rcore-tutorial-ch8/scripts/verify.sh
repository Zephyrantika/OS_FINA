#!/usr/bin/env bash
# 一键运行 ch8 测试并归档日志。
#
# 用法：
#   ./scripts/verify.sh            # 基线测试（等价于 base）
#   ./scripts/verify.sh base       # 基线测试
#   ./scripts/verify.sh exercise   # 练习测试
#   ./scripts/verify.sh all        # base + exercise
#
# 说明：IDE 可能注入 LD_LIBRARY_PATH/LD_PRELOAD，导致 QEMU 加载不兼容的
# glib（undefined symbol: g_date_time_format_iso8601），此处统一清除。
set -uo pipefail
cd "$(dirname "$0")/.."

MODE="${1:-base}"
LOG_DIR="logs"
mkdir -p "$LOG_DIR"

COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo nogit)"
STAMP="$(date +%Y%m%d-%H%M%S)"
LOG="$LOG_DIR/${MODE}-${COMMIT}-${STAMP}.log"

echo "mode=$MODE commit=$COMMIT"
echo "log=$LOG"

env -u LD_LIBRARY_PATH -u LD_PRELOAD TIMEOUT_SEC="${TIMEOUT_SEC:-300}" \
    ./test.sh "$MODE" 2>&1 | tee "$LOG"
STATUS=${PIPESTATUS[0]}

# 新增回归用例的硬校验：ch8b_usertest 只在全部用例（含新增用例）成功后才打印该行。
case "$MODE" in
    base|all)
        if ! grep -aq "Basic usertests passed!" "$LOG"; then
            echo "FAIL: $MODE 新增回归用例未全部通过（日志缺少 Basic usertests passed!）"
            STATUS=1
        fi
        ;;
esac

echo "----------------------------------------"
if [ "$STATUS" -eq 0 ]; then
    echo "PASS: $MODE (log: $LOG)"
else
    echo "FAIL: $MODE (exit=$STATUS, log: $LOG)"
fi
exit "$STATUS"
