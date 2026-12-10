# 目标架构与实施计划（草案）

> 状态：调研草案。GPUI 具体版本/依赖见 `03-gpui-linux.md`（实证中）。

## 1. 总体形态

```
┌──────────────────────────────────────────────┐
│ Maa4Linux (Rust, GPUI)                       │
│  ┌────────────┐   channel   ┌─────────────┐  │
│  │ UI 线程     │◀───────────│ 回调转发线程 │  │
│  │ (GPUI)     │  (bounded)  │ (core 调用我来)│  │
│  └─────┬──────┘             └──────┬──────┘  │
│        │ 命令                       │ FFI     │
│  ┌─────▼──────────────────────────▼───────┐  │
│  │ MaaCore 封装层 (maa-core/maa-sys)       │  │
│  └─────┬──────────────────────────────────┘  │
│  ┌─────▼───────────┐  ┌──────────────────┐   │
│  │ runtime 层       │  │ 配置/日志/更新    │   │
│  │ 定位/安装/校验   │  │ XDG 目录          │   │
│  └─────────────────┘  └──────────────────┘   │
└──────────────────────────────────────────────┘
        │ libloading                                │ adb tcp
┌───────▼────────────┐                   ┌─────────▼─────────┐
│ libMaaCore.so      │                   │ AVD / Waydroid /  │
│ + libMaaUtils.so   │                   │ redroid / 远程设备 │
│ + resource/        │                   └───────────────────┘
└────────────────────┘
```

- **同进程 dlopen**（不是编译期链接，也不是独立子进程）：回调低延迟、部署简单。
  子进程隔离（core 崩溃不带走 UI）留到后期再做。
- **运行时目录**（XDG）：`~/.local/share/maa4linux/{lib,resource,logs?}`，
  `~/.config/maa4linux/config.json`，`~/.cache/maa4linux/`，`~/.local/state/maa4linux/{debug,cache}`。
  core 的 user dir 指向 state 目录（`debug/asst.log`、`cache/` 都落在那儿）。

## 2. 依赖策略：maa-sys 作 FFI 声明 + 自写上层

| 需求 | 方案 |
| --- | --- |
| FFI 声明 | `maa-sys`（git 依赖 pin commit）——覆盖 26 个现代 API，默认 `runtime` feature 用 `libloading`，`link!` 宏处理平台差异 |
| Assistant 生命周期 / 回调路由 | **自己写**（约 300 行）：`AsstDestroy` 前保住 callback、回调线程→事件通道、`what` 字段路由 |
| 用户目录 / 运行时目录 | 自己实现（独立 `maa4linux` 命名空间，不绑 `com.loong.maa`） |
| core/resource 安装与增量更新 | 参考 `maa-installer` 的 ETag 增量与 MirrorChyan 逻辑，按需 vendor |
| 任务参数 | 手写结构化类型 + `serde_json`（只覆盖我们用到的字段） |

为什么不用 `maa-core`：`USER_DIR` 是进程级 `static`（多实例/可切换目录都受限于此），`Callback` 只给
`MessageKind` + 原始 JSON，`AsstAppendTask` 的返回语义也被包装成 `Result`。它适合 CLI 的单实例场景，
不适合"连接页可能反复重连、UI 需要按 `what` 精细路由"的 GUI。

前置验证（已完成）：`maa-core = { git = "...", rev = "0a2b85d7" }` 能解析 workspace 内 path 依赖并编译通过
（5 s），说明 git 依赖路径可行；我们只用同一仓库的 `maa-sys`。

## 2.1 已定的工程约定

- 主题：token 分 Light/Dark，默认 Light；样式自绘，布局对齐 WPF（按钮位置、分区、信息层级）。
- i18n：`t!()` + `i18n/zh-CN.json`，先只做中文。
- 热键：v0.1 仅窗口内；X11 原生 / Wayland portal 放 M4。
- 更新：core 与资源必须能更新；客户端本体 v0.1 手动换包。

## 3. 线程与状态模型

- GPUI 主线程只做渲染与交互；**所有 core 调用放到一个专用 "core actor" 线程**（命令队列），
  避免 `AsstAppendTask`/`AsstConnect` 阻塞 UI。
- core 回调线程 → `crossbeam-channel` → 主线程 `cx.spawn` 里 `drain` + `cx.notify()`。
- 高频回调（`SubTaskExtraInfo` 每秒多条）**必须节流**：每帧最多一次刷新，日志面板用环形缓冲（上限 5000 行）
  + 虚拟化列表（GPUI 有 `uniform_list`）。
- 画面预览：`AsstAsyncScreencap` + `AsstGetImage` → PNG 解码 → `RenderImage`，只在"连接"页可见时轮询（≤1 fps）。

## 4. 分发与更新

| 形态 | 定位 |
| --- | --- |
| `maa4linux-<ver>-x86_64.tar.zst`（便携目录） | 主发布形态（首启自动下载 core+resource） |
| AUR `maa4linux-bin` / nixpkgs | 社区打包（参照 maa-cli 的 AUR 做法） |
| Flatpak | 暂不考虑（dlopen + 可写 resource 目录 + adb 访问都需要额外 portal 权限） |

- 首启流程：选目录 → 下载官方 `MAA-v<ver>-linux-x86_64.tar.gz`（239MB）→ 解压 → 下载/更新 resource →
  `AsstLoadResource` → 进主界面。下载要显示进度、可取消、断点续传（HTTP Range）。
- 版本检查：`https://api.maa.plus/MaaAssistantArknights/api/version/stable.json`（core）+
  MaaRelease 增量（resource）。
- **自身更新**：core/resource 之外，客户端自身用便携 zip + 重启替换（保留配置）；不做热替换已加载的 `.so`。

## 5. 里程碑

| 阶段 | 内容 | 验收 |
| --- | --- | --- |
| M0 骨架 | workspace、runtime 层（定位/解压/加载官方 tar.gz）、dlopen core、回调事件打到终端、`AsstConnect` + `StartUp` 跑通 | 终端能看到完整任务日志 |
| M1 MVP UI | 主窗口（自绘标题栏 + 4 Tab 框架）、连接页（adb 路径/地址/触控模式/连接测试）、一键长草 6 卡 + 日志面板 + 停止 | 连接 AVD → 启动游戏 → 理智作战 1 次 → 停止（6 卡；关闭游戏留 M2） |
| M2 接近可用 | 一键长草 13 卡、设置页（界面/更新/启动）、托盘/通知/单实例/自启/防休眠、日报 | 日常替代 WPF 客户端 |
| M3 工具箱 | Copilot（作业列表/文件/剪贴板）、公招识别、干员识别、仓库识别 | 与 WPF 功能对齐 |
| M4 打磨 | i18n（先 zh-CN/en-US）、主题（Light/Dark）、图标 SVG、打包与更新 | 可发布 |

明确不做（首版）：PC 端直连（`AsstAttachWindow`）、模拟器管理、成就/向导/彩蛋、Overlay、WebAPI 远程控制、
多配置档、设置页搜索。

## 6. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| GPUI API 快速变动 | 升级痛 | pin 精确版本，抽象薄 UI 层 |
| Wayland 无全局热键/托盘 | 功能缺失 | X11 走原生、Wayland 降级（窗口内热键 + 无托盘菜单） |
| GPU OCR 不可用（仅 CPU） | 识别慢 2~5× | 文档说明；后续可试 `webgpu` 后端 |
| resource 280MB + core 239MB | 首启下载体验差 | 断点续传 + 镜像（同 MaaRelease / MirrorChyan 思路） |
| 上游 MAAUnified（Avalonia）也在做同一件事 | 重复劳动/社区分裂 | 见 `00-summary.md` 的路线问题 |
| 设备侧限制（Waydroid 无 input 事件、AVD 分辨率） | 用户困惑 | 客户端内置"设备检查"提示（分辨率/ADB/minitouch 可用性） |
