# 路线图

从"什么都没有"到"Linux 上可日常使用的 MAA 客户端"。**每完成一项就把 `[ ]` 改成 `[x]`**，并在 PR 里勾掉。
范围以 [功能地图](docs/research/02-feature-parity.md) 为基准，架构见 [04-architecture-plan](docs/research/04-architecture-plan.md)。

进度：`M0 11/11 · M1 0/15 · M2 0/18 · M3 0/12 · M4 0/8`

---

## M0 骨架（能连上、能跑任务、有日志）

目标：终端里看到完整任务流，不要求界面好看。

- [x] workspace 与 crate 划分（`maa`：FFI 封装 + actor；`app`：CLI、runtime、config）
- [x] FFI 层：`libloading` 加载 `libMaaCore.so`，封装 26 个现代 API
- [x] 运行时目录：XDG 布局 + `MAA4LINUX_DATA_DIR` 覆盖
- [x] core 获取：下载官方 `MAA-v*-linux-x86_64.tar.gz`（断点续传 + 进度 + 校验）
- [x] 资源获取：解压后的 `resource/` 校验（`tasks/tasks.json` 存在性）
- [x] 初始化顺序：`AsstSetUserDir` → `SetStaticOption` → `AsstLoadResource`
- [x] 回调线程 → 有界 channel → 事件路由（`MessageKind` + `what` 字段）
- [x] 任务参数 JSON 构造（`StartUp` / `Fight`）
- [x] `AsstAsyncConnect` + 连接状态机（超时、失败原因）
- [x] 日志落盘：读 `<user>/debug/asst.log` 尾部（增量 tail）
- [x] 冒烟测试：AVD 上跑通“连接 → 截图 → `StartUp` 到登录界面超时”；`Fight` 参数被核心接受（真机执行见 M2）

## M1 MVP（能替代 WPF 的日常使用）

目标：一键长草 6 卡 + 连接设置 + 日志面板，自己日常用起来。

- [ ] 主窗口骨架：自绘标题栏 + 4 Tab + 内容区
- [ ] 主题 token：Light/Dark 两套（WPF 颜色语义：`Primary #326CF3`、`Region #1C1C1C`…）
- [ ] 任务卡组件：开关、展开摘要、拖动排序
- [ ] 任务卡：启动游戏
- [ ] 任务卡：理智作战（关卡 / 次数 / 理智药 / 吃石 / 代理指挥）
- [ ] 任务卡：自动公招（次数 / 4★ 以上）
- [ ] 任务卡：基建换班（布局 / 换班方式 / 无人机）
- [ ] 任务卡：信用购物（只买打折）
- [ ] 任务卡：领取奖励（日常 / 周常 / 邮件）
- [ ] 开始 / 停止 + 状态机（Idle / Running / Stopping）
- [ ] 日志面板：`uniform_list` 虚拟化 + 等级着色 + 自动滚底
- [ ] 连接页：ADB 路径探测、地址历史、触控模式、连接测试
- [ ] 设置：主题（Light/Dark）、开机自启（语言选择 M3）
- [ ] 单实例 + 二次启动激活已有窗口
- [ ] `.desktop` 文件 + 图标，能作为应用启动

## M2 完整一键长草（接近 1:1）

- [ ] 真机验证：`Fight` 在模拟器/真机上完整跑通（M0 只验证参数被核心接受）
- [ ] 任务卡：关闭游戏
- [ ] 任务卡：肉鸽（集成战略）
- [ ] 任务卡：生息演算
- [ ] 任务卡：仓库保全
- [ ] 任务卡：干员养成
- [ ] 任务卡：切换主题
- [ ] 任务卡：自定义
- [ ] 用户数据更新（`resource/global/*`、`cache/resource`）
- [ ] 任务日报（掉落 / 理智 / 统计）
- [ ] 托盘（StatusNotifierItem，GNOME 无托盘时降级到窗口内菜单）
- [ ] 桌面通知（`org.freedesktop.Notifications`，点击聚焦窗口）
- [ ] 全局热键（X11 原生 / Wayland portal，失败降级窗口内热键）
- [ ] 防休眠（logind `Inhibit`）
- [ ] 定时执行
- [ ] 多配置档（切换配置）
- [ ] 更新页：core / 资源版本、资源增量更新、公告
- [ ] 设备体检（分辨率 / ADB / minitouch 可用性提示）

## M3 工具箱与抄作业（功能对齐）

- [ ] 抄作业：作业列表（`prts.maa.plus`）+ 二维码 / 剪贴板 / 文件导入
- [ ] 抄作业：自动编队 + 自定义补充干员表
- [ ] 抄作业：一图流同步、点赞点踩
- [ ] 工具：公招识别
- [ ] 工具：干员识别
- [ ] 工具：仓库识别
- [ ] 工具：抽卡（纯本地计算）
- [ ] 工具：视频识别（Peep）
- [ ] 小游戏：隐秘战线
- [ ] 小游戏：堡垒协议
- [ ] 小游戏：活动商店
- [ ] 小游戏：自动专精 / 像素画

## M4 打磨与发布（自用稳定后再做）

- [ ] i18n：zh-CN 完整 + en-US（复用上游 2369 key）
- [ ] 主题：跟随系统 + 背景图
- [ ] 打包：`tar.zst` 便携目录
- [ ] 打包：AUR `maa4linux-bin`
- [ ] 客户端自更新（便携包 + 重启替换）
- [ ] 崩溃处理：core 崩溃不拖死 UI（子进程 + IPC，视情况）
- [ ] 无障碍基础（键盘可达、焦点环）
- [ ] 文档：安装、模拟器配置、常见问题

---

## 明确不做（除非需求变化）

- [ ] ~~PC 端直连（`AsstAttachWindow`）~~ —— Windows 专有
- [ ] ~~模拟器生命周期管理（启动/保活/注册表/WMI）~~ —— Linux 无对应物
- [ ] ~~Overlay 透明置顶实时画面~~ —— X11 尚可，Wayland 无法稳定附着
- [ ] ~~WebAPI 远程控制~~ —— 与"本机客户端"定位不符
- [ ] ~~成就 / 新手向导 / 彩蛋~~ —— 与核心体验无关
- [ ] ~~设置页搜索~~ —— 页面数量不足以需要搜索
