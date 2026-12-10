# Maa4Linux

将 [MAA（MaaAssistantArknights）](https://github.com/MaaAssistantArknights/MaaAssistantArknights) 客户端移植到 Linux 平台。

- 界面：Rust + [GPUI](https://gpui.rs)，尽量还原 Windows 客户端（MaaWpfGui）的布局与交互
- 核心：复用上游 MaaCore（C++ 共享库 + C API），不重写业务逻辑
- 资源：复用上游 `resource/`（任务、界面模板、OCR 模型等）

## 状态

**M0 完成**：无界面 CLI 已打通「安装运行时 → 连接设备 → 下发任务 → 收事件 → 落日志」。
M1 的 GPUI 界面进行中，进度见 [ROADMAP.md](ROADMAP.md)。

## 前置条件

- Linux x86_64（官方 MaaCore Linux 包）
- Rust 1.88+（构建）
- `adb`：Arch/CachyOS 用 `pacman -S android-tools`，Debian/Ubuntu 用 `apt install adb`
- 一台已开启 ADB 调试的设备或模拟器（`adb devices` 能看到 serial）
- 运行时下载需要访问 GitHub（官方包约 239 MB）；也可用 `--from` 接管已有 MAA 目录

不需要 root，也不需要 `sudo`。

## 构建

```bash
cargo build -p maa4linux
# 产物固定在 .dev/target/debug/maa4linux（见 .cargo/config.toml）
```

## 从零演示

`scripts/m0-demo.sh` 用独立数据目录（默认 `$PWD/.dev/e2e`）跑完整条链：

```bash
scripts/m0-demo.sh
# 覆盖数据目录 / 设备：
MAA4LINUX_DATA_DIR=$PWD/.dev/e2e MAA4LINUX_TEST_SERIAL=emulator-5554 scripts/m0-demo.sh
```

脚本依次执行 `runtime install` → `runtime info` → `connect --screencap` →
`run --task StartUp`；每步打印命令和退出码，失败即停并给出下一步提示。
`StartUp` 有墙钟上限（`MAA4LINUX_STARTUP_TIMEOUT`，默认 420 秒）。
`install` 与 `connect` 必须返回 0；未登录时 `StartUp` 返回 6（等待主界面超时）
是可接受的已知结果。

手动执行同样的链：

```bash
export MAA4LINUX_DATA_DIR=$PWD/.dev/e2e
.dev/target/debug/maa4linux runtime install
.dev/target/debug/maa4linux runtime info
.dev/target/debug/maa4linux connect --address emulator-5554 --screencap .dev/e2e/connect.png
.dev/target/debug/maa4linux run --task StartUp --address emulator-5554
```

## 数据目录布局

数据根默认是 `$XDG_DATA_HOME/maa4linux`（通常是 `~/.local/share/maa4linux`），
可用 `MAA4LINUX_DATA_DIR` 整体覆盖：

```text
<data>/
├── runtime/                # 解包后的官方运行时
│   ├── libMaaCore.so
│   ├── resource/           # 任务、模板、OCR 模型
│   └── .installed.json     # 版本（安装后从核心读取）、来源、安装时间
├── downloads/              # 官方 tar.gz 与 .part 续传文件（安装后可删）
├── logs.json               # `logs -f` 的续读偏移
├── run.pid                 # 正在运行的 `run`：pid、设备、启动时间
└── user/                   # AsstSetUserDir 的目标
    ├── cache/
    └── debug/asst.log      # 核心日志（64 MB 轮转）
```

配置在 `$XDG_CONFIG_HOME/maa4linux/config.json`（默认 `~/.config/maa4linux/config.json`），
schema v1；缺字段用默认值，未知字段保留。`core.cpu_ocr`（默认 `true`）控制初始化时的
`AsstSetStaticOption(CpuOCR)`：没有 GPU OCR 依赖时保持开启。

常用环境变量：

| 变量 | 作用 |
| --- | --- |
| `MAA4LINUX_DATA_DIR` | 数据根目录（`runtime/`、`user/`、`downloads/` 的父目录） |
| `MAA4LINUX_RUNTIME_ROOT` | 只覆盖运行时目录，优先于配置文件 |
| `MAA4LINUX_RELEASE_API` | 覆盖 GitHub Releases API（镜像或测试） |
| `MAA4LINUX_TEST_SERIAL` | 端到端测试的设备 serial（未设置时 E2E 全部跳过） |

## 命令

```text
maa4linux runtime info [--json]
maa4linux runtime install [--force] [--from <目录|tar.gz>]
maa4linux connect [--address <serial|host:port>] [--screencap <png>] [--follow] [--json]
maa4linux run --task <spec> [--task <spec>]... [--json]
maa4linux stop
maa4linux logs [-f|--follow] [--json]
```

任务参数目前支持 `StartUp` 与 `Fight`：

```bash
maa4linux run --task StartUp
maa4linux run --task 'Fight{stage="1-7",times=6,medicine=1}'
```

`stop` 从 `<data>/run.pid` 读出正在运行的 `run`（pid、设备、启动时间），发送 SIGTERM；
`run` 收到后走与 `Ctrl-C` 相同的路径（`AsstStop` → 等终态 → 以 `130` 退出）。
没有运行中的进程时 `stop` 退出码为 `2` 并说明原因。`connect` 连接期间按 `Ctrl-C`
会关闭核心会话后退出（退出码 `130`），不会留下 adb 子进程。

## 退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功（任务全部完成） |
| `2` | 命令行参数或配置文件错误 |
| `3` | 运行时缺失/损坏，或 `--from` 指向的本地目录不可用 |
| `4` | 下载/解包失败（网络、HTTP、磁盘空间、包损坏或内容不完整） |
| `5` | 连接失败（adb 缺失、设备未授权、地址拒绝、超时、掉线） |
| `6` | 任务失败（含 `StartUp` 等待主界面超时） |
| `130` | 用户中止（`Ctrl-C` 或 `maa4linux stop`） |

每条错误都会在 stderr 给出 `next:` 提示。`runtime install` 中断后重跑同一条命令会从
`downloads/*.part` 续传。

## 端到端测试

```bash
cargo test                                   # 无设备；E2E 用例读取不到 serial 时直接跳过
MAA4LINUX_TEST_SERIAL=emulator-5554 cargo test -p maa4linux --test e2e
```

E2E 需要一份已安装的运行时，按以下顺序查找：

1. `MAA4LINUX_TEST_RUNTIME`（指向解包后的 MAA 目录）
2. `MAA4LINUX_DATA_DIR`（其下的 `runtime/`，或该目录本身就是运行时）
3. `<repo>/.dev/e2e/runtime`（`scripts/m0-demo.sh` 的默认位置）

设置 `MAA4LINUX_TEST_SERIAL` 后，测试断言：连接成功、`--screencap` 产出有效 PNG、
`StartUp` 事件流含 `StartUp` 任务链与启动阶段（`StartGameTask` / `StartUpBegin`），
并以可读的终态结束。未设置时 `cargo test` 不依赖设备。

其他需要真实运行时的测试仍用 `MAA4LINUX_TEST_RUNTIME` 手动开启（`--ignored`）。

## 已知限制（M0）

- `StartUp` 在未登录 / 未下载游戏资源时会停在登录或更新界面，约两分钟后以
  「等待主界面超时」退出（退出码 6）。这是 M0 的预期结果，不是连接失败。
- 上游 `AsstAsyncScreencap` 存在崩溃问题，M0 不调用它；截图走 `AsstGetImage`
  （`connect --screencap`）。
- 不提供「截图模式」设置：核心在 `RawByNc` / `RawWithGzip` / `Encode` 之间自动择优，
  `connect` 只打印实际耗时。异步截图与画面预览留到 M2。
- Wayland 的托盘、全局热键、窗口装饰等能力留到 M4；M0 没有界面。
- 任务类型只暴露 `StartUp` 与 `Fight`，其余任务卡在 M1–M2。
- `downloads/` 里的安装包不会自动删除，确认安装成功后可手动清理。

## 文档

- [调研总览（结论 / 路线 / MVP / 风险）](docs/research/00-summary.md)
- [MaaCore 在 Linux 上的边界](docs/research/01-core-linux.md)
- [WPF 客户端功能地图与移植判定](docs/research/02-feature-parity.md)
- [GPUI 在 Linux 上的可行性（实测）](docs/research/03-gpui-linux.md)
- [目标架构与实施计划](docs/research/04-architecture-plan.md)

## 许可证

本项目以 **AGPL-3.0** 发布，许可证继承自上游 MaaAssistantArknights。
见 [LICENSE](LICENSE)。
