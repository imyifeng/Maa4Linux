# 调研总览（阶段结论）

日期：2026-12-08 · 基线：MaaAssistantArknights `main@e574b9d1e1`（v6.23.3 之后）

## 1. 一句话结论

**技术上可行，而且比预想的更省事**：MaaCore 的 Linux 构建、运行时依赖、截图/触控链路都是现成的
（官方 release 直接提供 239 MB 的 Linux 运行时包），Rust 侧 `dlopen` 已实测跑通；
真正的工作量不在"接核心"，而在 **UI 控件自建 + 系统集成 + 功能对齐**。

## 2. 已实测验证的事实

| 验证项 | 方法 | 结果 |
| --- | --- | --- |
| 官方 Linux 运行时可用 | 下载 `MAA-v6.23.3-linux-x86_64.tar.gz` 并解包 | 含 `libMaaCore.so`(154 MB) + 9 个依赖 `.so` + `resource/`(280 MB) + `maa` CLI + 头文件 |
| Rust 能加载并驱动 core | `libloading` 探针 | `AsstGetVersion`=`v6.23.3`、`AsstLoadResource`=1（142 ms）、异步回调 JSON 正常、`AsstDestroy` 干净退出 |
| 依赖不缺 | `ldd libMaaCore.so` | 0 个 not found（`$ORIGIN` RPATH） |
| GPUI 能跑 | `gpui-pre 0.3.16` 探针 | KDE Wayland + NVIDIA 正常开窗、中文渲染正常、5000 行 `uniform_list` 流畅 |
| 设备侧 | 读上游代码 + 文档 | AVD/Waydroid/redroid/远程 adb 均可用；MuMu/雷电/Win32 在 Linux 编译期就被排除 |

## 3. 五个关键判断

1. **核心与 UI 解耦是成立的**：客户端只需要 `libMaaCore.so` + `resource/` + 一个 adb。
   没有 GUI 专用私有接口，所有 UI 需要的状态都通过 `SubTaskExtraInfo`/`TaskChainExtraInfo` 回调上报。
2. **分发单元应当是"官方 Linux 运行时包"**：不要把 core 打进自己的二进制，也不要编译期链接。
   客户端职责 = 下载/解压/校验/指路 + 资源增量更新。
3. **GPUI 只给渲染层，不给控件**：输入框、下拉、表格、日志面板都要自己写（或引入第三方 `gpui-component`）。
   这是最大的不确定性，建议先做一套 `ui-kit` 小组件再铺页面。
4. **系统集成在 Linux 上全是"自己接"**：托盘（StatusNotifierItem）、通知（D-Bus）、
   全局热键（X11 原生 / Wayland portal）、单实例、自启、防休眠。都有成熟 crate，但都不是 gpui 的事。
5. **上游已有跨平台 GUI（MAAUnified / Avalonia），但选择不走那条路**（见 §4）。

## 4. 路线决策（已定）

| 方案 | 结论 |
| --- | --- |
| **Rust + GPUI 原生客户端（本项目）** | ✅ 采用 |
| 打磨上游 MAAUnified（Avalonia/.NET） | ❌ 不采用。理由：项目尚不成熟（Linux 包只随 alpha/beta 发布、Stable 不发），且不希望与它共用技术路线 |
| 继续用 maa-cli（无 GUI） | ❌ 不满足"要有客户端"的目标 |

MAAUnified 仍然是有价值的**参考实现**：功能对齐矩阵（`Docs/testing/avalonia-parity-matrix.md`）、
平台能力降级策略（`Docs/zh-cn/platform-capabilities.md`）、配置导入方案，都可以借鉴，但不复用其代码。

## 5. MVP 建议

| 优先级 | 范围 |
| --- | --- |
| P0（能用） | 连接页（adb 路径/地址/触控模式/连接测试）+ 一键长草 6 张卡（启动/理智/公招/基建/信用/领取）+ 日志面板 + 开始/停止 + 单实例 + 托盘/通知降级 |
| P1（好用） | 一键长草全部 13 卡、界面设置（主题/语言）、更新页（core/资源版本 + 资源更新 + 公告）、启动/定时/热键 |
| P2（对齐） | Copilot（作业列表/文件/剪贴板）、工具箱（公招/干员/仓库识别）、日报 |
| 不做 | PC 端直连、模拟器管理、Overlay、WebAPI 远程控制、多配置档、成就/向导/彩蛋 |

## 6. 主要风险

| 风险 | 应对 |
| --- | --- |
| GPUI 破坏性升级 | 精确 pin `=0.3.16`，UI 控件层自己封装，季度升级 |
| 自建控件工作量被低估 | 先做 `ui-kit`（Input/Select/Table/Checkbox/Toast）再做页面；日志面板/干员表统一 `uniform_list` |
| Wayland 能力缺口（托盘/热键） | X11 走原生、Wayland 走 portal；全部失败时降级为"窗口内菜单 + 窗口内热键" |
| 首启下载 239 MB core + 280 MB 资源 | 断点续传 + 进度/取消 + 镜像源 + 允许"指向本地已有 MAA 目录" |
| 设备侧限制（Waydroid 无 input 事件、AVD 分辨率） | 连接页内置设备体检（分辨率/ADB/minitouch 可用性）并给出提示 |

## 7. 文档索引

- [`01-core-linux.md`](01-core-linux.md) —— MaaCore 的构建、分发、运行时约定、C API、控制器、Rust 绑定、资源更新 + 实测验证
- [`02-feature-parity.md`](02-feature-parity.md) —— WPF 客户端功能地图、Windows 依赖 A/B/C 三分表、视觉还原清单
- [`03-gpui-linux.md`](03-gpui-linux.md) —— GPUI 版本选型、实测结果、API 坑、能力缺口
- [`04-architecture-plan.md`](04-architecture-plan.md) —— 目标架构、依赖策略、线程模型、分发与更新、里程碑

## 8. 决策记录（2026-12-10 已定）

| # | 决策 | 备注 |
| --- | --- | --- |
| 1 | 产品定位：**自用优先**，架构不留自用捷径，做完再谈广泛兼容 | 见 ADR-0002 |
| 2 | v0.1 范围：一键长草 **6 张卡** + 连接页 + 日志面板 + 开始/停止 | 进度见 [`ROADMAP.md`](../../ROADMAP.md) |
| 3 | FFI：git 依赖 **`maa-sys`**（26 个现代 API，`libloading`）+ **自写上层**（生命周期/事件路由/目录） | 不用 `maa-core`：其 `USER_DIR` 是进程级 static，回调只给原始 JSON |
| 4 | 运行时来源：**默认下载官方 Linux 包**，可切换为"指向已有 MAA 目录" | 见 ADR-0003 |
| 5 | 开发设备：**AVD 为主**（Android 13 / x86_64 / 1280×720），Waydroid 备选 | 本机 `/dev/kvm` 可用 |
| 6 | 界面：**布局与 WPF 一致**（位置、层级、交互），**样式自绘**并留主题空间 | 见 ADR-0002 |
| 7 | i18n：先只做 zh-CN，但文案从第一天走 `t!()` + `i18n/zh-CN.json` | en-US 后续复用上游 key |
| 8 | 默认主题 **Light**（与 WPF 一致），token 分 Light/Dark 两套；跟随系统放 M4 | |
| 9 | 全局热键：v0.1 **只做窗口内热键**；X11 原生/portal 放 M4 | gpui 无热键 API |
| 10 | 客户端自更新：v0.1 **不做**（手动换包）；core/资源更新必须做 | 已加载 `.so` 不能热替换 |
| 11 | 配置：**自定义 JSON schema**；M4 提供"从 MAA 配置导入"入口 | 不做全量 `gui.json` 兼容 |
| 12 | 运行时目录：独立 `~/.local/share/maa4linux/{core,resource}`，允许指向外部目录 | 见 ADR-0003 |

待定（M4 前需拍板）：打包形态（`tar.zst` / AUR / Flatpak）、"跟随系统主题"的实现方式、是否做客户端自更新。
