# WPF 客户端功能地图与 Linux 移植判定

调研对象：`src/MaaWpfGui`（88.3k 行 C# + 30.7k 行 XAML，Stylet MVVM + HandyControl/MdXaml + WPF-UI）。
原则：界面结构、信息层级、色彩语义尽量还原；实现机制（Windows API、托盘库、更新器）换成 Linux 等价物；
无法等价且不影响核心体验的直接放弃。

## 1. 顶层结构

单窗口 `Views/UI/RootView.xaml`（800×600，`ShowTitle=False`，自绘标题栏 + 置顶按钮 + "发现新版本"彩虹字），
顶部 4 个 Tab，由 `RootViewModel.cs:239-248` 用 Stylet `Conductor` 装配：

| Tab | View | 说明 |
| --- | --- | --- |
| 一键长草 | `TaskQueueView` | 任务队列（13 张卡）+ 运行日志面板 |
| 抄作业 | `CopilotView` | 4 个作业 Tab（作业列表 / 本地文件 / 剪贴板 / 任务） |
| 工具 | `ToolboxView` | 6 个 Tab（公招 / 干员 / 仓库 / 抽卡 / 视频识别 / 小游戏） |
| 设置 | `SettingsView` | 单页长滚动 + 左侧索引 + 搜索 + 15~16 个 Expander |

附加窗口：`OverlayWindow`（透明置顶实时画面）、9 个对话框（公告、更新、日志、工具提示、进程管理…）、
Growl 成就浮层、彩蛋 GIF、7 步新手向导。

## 2. 一键长草（核心）

- 13 张任务卡：启动游戏、关闭游戏、理智作战、自动公招、基建换班、信用购物、领取奖励、集成战略（肉鸽）、
  生息演算、仓库保全、干员养成、切换主题、自定义，另有"用户数据更新"。
- 交互：拖动排序、复制/重命名/删除、右键"从此开始 / 单次运行"、开关态折叠摘要、
  各卡专属参数（如理智作战：关卡/次数/理智药/吃石/代理指挥/自动编队；基建：换班方式/无人机用途/心情阈值）。
- 底部 `LinkStart` / `ManualStop` + 状态机（Idle/Running/Stopping）。
- 运行日志面板：**非虚拟化、无限条**的 RichTextBox，带时间戳/等级着色、自动滚底、搜索过滤；全部日志进内存 1~3MB。
- 结束后弹"任务日报"（掉落/理智消耗/统计）。
- 任务参数最终序列化为 `AsstAppendTask(type, params_json)`；状态全部来自 `SubTaskExtraInfo` 回调。

## 3. 抄作业

- 4 个作业 Tab：作业列表（解析作业站二维码 `maa://<id>?option=...`）、本地文件、剪贴板导入、任务。
- 支持拖拽文件、自动编队、自定义补充干员 DataGrid（名字/职业/技能/等级/等级上限/模组/潜能）、
  一图流（map.ark-nights.com）同步、点赞点踩。
- 数据端点：`https://prts.maa.plus/copilot/get/<id>`、`POST /copilot/rating`、`GET /set/get?id=<id>`。

## 4. 工具箱

| Tab | 对应 core 能力 | 备注 |
| --- | --- | --- |
| 公招识别 | `Recruit` 参数的识别结果（`RecruitResult` 回调） | 展示 ★4/★5 组合表 |
| 干员识别 | `OperBox` | `OperBoxInfo` 回调 |
| 仓库识别 | `Depot` | `DepotInfo` 回调 |
| 抽卡 | 纯计算（无 core） | 概率模型本地算 |
| 视频识别 | `VideoRecognition`（Peep） | 需要视频解码，Linux 侧可先只支持"给目录批量跑" |
| 小游戏 | `Reclamation` / `StrongholdProtocol` / `SwitchTheme` / `Custom` | 隐秘战线、堡垒协议、活动商店、自动专精、像素画 |

## 5. 设置页（15~16 个 Expander）

切换配置、定时执行、性能（GPU 加速 = DirectML，Linux 只能 CPU）、游戏（客户端类型/语言）、
连接（16 种连接配置、ADB 路径自动探测与一键替换、地址历史、5 种触控模式、截图模式耗时对比、连接测试）、
启动（自启/最小化/直接运行）、远程控制（WebAPI）、界面（主题/背景图/语言/托盘/弹窗）、通知（11 种渠道）、
三方服务（MirrorChyan CDK / 企鹅物流）、热键、成就、更新（core/资源版本、更新通道、自动更新、公告）、
问题反馈、关于。

## 6. Windows 依赖判定

### A. 可直接移植（纯逻辑/纯渲染）
Core FFI 与回调、任务参数 JSON、剪贴板（`arboard`）、文件拖拽、命令行参数、
自绘标题栏、颜色语义表、图标 Path → SVG、i18n 文案（5 语言 2369 key）、资源/core 版本展示与资源更新。

### B. 需要替代实现（机制可换）

| Windows 实现 | Linux 替代 | 风险 |
| --- | --- | --- |
| 单实例互斥 + 消息唤醒窗口 | `$XDG_RUNTIME_DIR/maa4linux.sock` Unix socket + activate 现有窗口 | 低 |
| 托盘（Hardcodet NotifyIcon） | StatusNotifierItem（ksni/zbus） | **GNOME 无托盘**，需窗口内菜单降级 |
| 气泡通知（WPF NotifyIcon） | `org.freedesktop.Notifications`（zbus） | 点击聚焦需 `default` action |
| 全局热键（RegisterHotKey） | X11 `XGrabKey` / Wayland `xdg-desktop-portal` GlobalShortcuts | **Wayland 不稳定**，必须有窗口内热键 |
| 开机自启（注册表 Run + 计划任务） | `~/.config/autostart/*.desktop` | 低 |
| 防休眠（SetThreadExecutionState） | `systemd-inhibit` / logind `Inhibit`（zbus） | 低 |
| 软件自更新（MAA.Updater.exe） | 便携 zip 下载 → 重启替换（保留 config/data/cache/debug） | 中（不能热替换已加载的 .so） |
| Markdown 公告渲染 | `pulldown-cmark` | 低 |
| SMTP 邮件通知 | `lettre` | 低 |
| 进程扫描识别模拟器 | 扫 `/proc/*/cmdline` | 中（Linux 场景主要是远程 adb / Waydroid） |
| ADB 路径探测 | `which adb` + `platform-tools-latest-linux.zip` | 低 |
| 成就/彩蛋/向导 | 通用 UI 实现 | 低但价值低 |

### C. 放弃（无等价物或不影响核心体验）
- `AsstAttachWindow` PC 端直连（Export 的附件窗口模式）
- 模拟器全生命周期管理（启动/保活/FindWindow/注册表/WMI/HD-Adb 路径表）
- `MAA.Updater.exe` 的 Windows OTA 流程本身（保留"更新"语义，换实现）
- 任务栏进度（ITaskbarList3）、COM 定时唤醒、`IShellLink`
- 休眠/锁屏检测、WASAPI 静音、注入 DLL 检测（`MaaCore` 的 `CheckKillAdb` 之外）、管理员重启、CrashDumps
- WPF 框架层整体（Stylet / CalcBinding / Fody / HandyControl / MdXaml）—— GPUI 里重写

## 7. 视觉还原清单（GPUI 侧需要的东西）

- 颜色键（Light/Dark 两套，约 40 个）：`PrimaryBrush #326CF3`、`RegionBrush #1C1C1C`、
  `MouseOverRegionBrush #2B2B30`、`PrimaryTextBrush #E6E6E6`、`SecondaryTextBrush`、`NewBadgeBrush #F74C30` …
- 图标：`Res/Styles/Basic/Geometries.xaml` 里 19 个纯矢量 Path（Fluent/Carbon 图标集），转 SVG 或直接转 GPUI path。
- 字体：Windows 侧只有 Microsoft YaHei + Consolas + 系统字体；Linux 用 `Noto Sans CJK SC` / `JetBrains Mono` 等价映射。
- 动效：无 Mica/亚克力，只有背景图 + `BlurEffect`；GPUI 可用 backdrop blur 或直接半透遮罩。
- 布局：800×600 固定初始尺寸（可缩放），顶部自绘标题栏 32px + Tab 条 + 内容区 + 底部日志条。
