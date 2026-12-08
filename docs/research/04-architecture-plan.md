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

## 2. 依赖策略：复用 maa-cli 的 crate

| 需求 | 方案 |
| --- | --- |
| FFI 绑定 | `maa-sys`（git 依赖，pin commit）——libloading 运行时加载 + `link!` 宏 |
| 安全封装 + 回调生命周期 | `maa-core`（git 依赖）——`Assistant`/`TaskHandle`/回调 Box |
| XDG 目录 | 自己实现（只用 4 条路径，避免被 `com.loong.maa` 目录名绑死） |
| core/resource 安装与增量更新 | 参考 `maa-installer`，必要时 vendor 其 `maa_api`/`http` 逻辑 |
| 任务参数类型 | `maa-types` / `maa-value`（可选，先手写 JSON 更可控） |

理由：FFI + 回调生命周期是**最容易写错**的部分（`AsstDestroy` 前必须保住 callback 对象、回调线程 join 顺序），
官方实现已验证；自己重写没有收益。代价：AGPL 传染（本项目同 license，无冲突）+ 需 pin commit。

前置验证：`cargo add --git https://github.com/MaaAssistantArknights/maa-cli maa-core` 能解析 workspace
内 path 依赖（cargo 会拉整个仓库）。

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
| M1 MVP UI | 主窗口（自绘标题栏 + 4 Tab 框架）、连接页（adb 路径/地址/触控模式/连接测试）、一键长草 6 卡 + 日志面板 + 停止 | 能在一个 AVD 上完成"启动 → 理智作战 → 关闭" |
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
