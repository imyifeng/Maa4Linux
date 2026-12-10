#!/usr/bin/env bash
# M0 从零演示：构建 → 安装运行时 → 检查运行时 → 连接并截图 → 运行 StartUp。
#
# 默认数据目录是 $PWD/.dev/e2e，可用 MAA4LINUX_DATA_DIR 覆盖。
# 脚本不会调用 sudo，也不会安装任何系统包；缺 adb 时只打印提示。
#
# 环境变量：
#   MAA4LINUX_DATA_DIR        数据根目录（默认 $PWD/.dev/e2e）
#   MAA4LINUX_TEST_SERIAL     设备地址（默认 emulator-5554）
#   MAA4LINUX_ADB_PATH        adb 路径（默认 adb）
#   MAA4LINUX_BIN             maa4linux 二进制（默认 <repo>/.dev/target/debug/maa4linux）
#   MAA4LINUX_STARTUP_TIMEOUT StartUp 的墙钟上限，秒（默认 420）
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${MAA4LINUX_BIN:-$REPO_ROOT/.dev/target/debug/maa4linux}"
SERIAL="${MAA4LINUX_TEST_SERIAL:-emulator-5554}"
ADB_PATH="${MAA4LINUX_ADB_PATH:-adb}"
STARTUP_TIMEOUT="${MAA4LINUX_STARTUP_TIMEOUT:-420}"

DATA_DIR="${MAA4LINUX_DATA_DIR:-$PWD/.dev/e2e}"
DATA_DIR="$(realpath -m -- "$DATA_DIR")"
export MAA4LINUX_DATA_DIR="$DATA_DIR"

SCREENSHOT="$DATA_DIR/connect.png"
CORE_LOG="$DATA_DIR/user/debug/asst.log"

say() { printf '%s\n' "$*"; }

# 打印命令和退出码；返回命令本身的退出码。
step() {
    local title=$1
    shift
    printf '\n==> %s\n$ %s\n' "$title" "$*"
    "$@"
    local code=$?
    printf '<== exit %d\n' "$code"
    return "$code"
}

next_for() {
    case "$1" in
        2) say "next: 检查 $HOME/.config/maa4linux/config.json，或删掉它用默认值" ;;
        3) say "next: 删除 $DATA_DIR/runtime 后重跑；或用 --from <已有 MAA 目录>" ;;
        4) say "next: 重跑本脚本会从 .part 续传；检查网络/代理，或用 --from <已有 MAA 目录>" ;;
        5) say "next: 确认模拟器已启动并出现在 \`$ADB_PATH devices\` 中" ;;
        6) say "next: 这是登录界面未进入主界面的已知结果，见 README「已知限制」" ;;
        130|124) say "next: 演示超时后已请求停止；可调大 MAA4LINUX_STARTUP_TIMEOUT" ;;
        *) say "next: 运行 \`$BIN --help\` 查看用法" ;;
    esac
}

say "Maa4Linux M0 演示"
say "仓库:      $REPO_ROOT"
say "数据目录:  $DATA_DIR"
say "设备:      $SERIAL"
say "核心日志:  $CORE_LOG"

# 前置条件：adb 必须是现成的，脚本不负责装包。
if ! command -v "$ADB_PATH" >/dev/null 2>&1; then
    say ""
    say "error: 找不到 adb（$ADB_PATH）"
    say "next: Arch/CachyOS 用 \`sudo pacman -S android-tools\` 安装（本脚本不执行 sudo）"
    exit 3
fi

if [[ ! -x "$BIN" ]]; then
    (cd "$REPO_ROOT" && step "构建 maa4linux" cargo build -p maa4linux)
    if [[ ! -x "$BIN" ]]; then
        say "error: 构建后仍找不到 $BIN"
        exit 3
    fi
fi

# 1. 安装运行时。已存在时直接跳过；中断后重跑会续传。
step "安装运行时（约 239 MB，可断点续传）" "$BIN" runtime install
CODE=$?
if (( CODE != 0 )); then
    next_for "$CODE"
    exit "$CODE"
fi

# 2. 检查运行时：核心版本和安装路径。
step "检查运行时" "$BIN" runtime info
CODE=$?
if (( CODE != 0 )); then
    next_for "$CODE"
    exit "$CODE"
fi

# 3. 连接设备并保存一张截图；这一条必须是 0。
step "连接设备并截图" \
    "$BIN" connect --address "$SERIAL" --adb-path "$ADB_PATH" \
    --screencap "$SCREENSHOT" --timeout 60
CODE=$?
if (( CODE != 0 )); then
    next_for "$CODE"
    exit "$CODE"
fi

# 4. 运行 StartUp。未登录时核心会停在登录/更新界面，
#    "等待主界面超时"（exit 6）是可接受的已知结果。
say ""
say "==> 运行 StartUp（墙钟上限 ${STARTUP_TIMEOUT}s）"
printf '$ timeout --foreground --signal=INT --kill-after=30s %ss %s run --task StartUp --address %s\n' \
    "$STARTUP_TIMEOUT" "$BIN" "$SERIAL"
timeout --foreground --signal=INT --kill-after=30s "${STARTUP_TIMEOUT}s" \
    "$BIN" run --task StartUp --address "$SERIAL" --adb-path "$ADB_PATH" --timeout 60
STARTUP_CODE=$?
printf '<== exit %d\n' "$STARTUP_CODE"

case "$STARTUP_CODE" in
    0)
        say "StartUp 完成：已进入主界面。"
        ;;
    6)
        say "StartUp 停在登录/更新界面（等待主界面超时）。这是 M0 的已知结果，不算失败。"
        ;;
    124|130)
        say "StartUp 在 ${STARTUP_TIMEOUT}s 内没有到终态，已请求核心停止。这是已知限制。"
        ;;
    *)
        say "error: StartUp 失败（exit $STARTUP_CODE）"
        next_for "$STARTUP_CODE"
        exit "$STARTUP_CODE"
        ;;
esac

# 5. 收尾：指出产物和下一步。
say ""
say "==> 演示结束"
if [[ -f "$SCREENSHOT" ]]; then
    say "截图: $SCREENSHOT ($(stat -c %s "$SCREENSHOT") bytes)"
fi
if [[ -f "$CORE_LOG" ]]; then
    say "核心日志（最后 5 行）:"
    tail -n 5 -- "$CORE_LOG" | sed 's/^/  /'
    say "跟随日志: $BIN logs -f"
else
    say "核心日志尚未生成: $CORE_LOG"
fi
say "Next: 重跑本脚本会跳过已安装的运行时；删除数据目录可从头再来：rm -rf $DATA_DIR"
exit 0
