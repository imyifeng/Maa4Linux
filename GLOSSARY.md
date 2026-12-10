# Maa4Linux

MAA 的 Linux 原生客户端：只做界面、配置与设备连接，业务逻辑全部交给上游 **核心**。

## 语言

**核心**（Core / MaaCore）：
上游的 C++ 库，负责截图识别、任务链执行与关卡导航；本客户端通过 C ABI 在运行时加载调用。
_Avoid_: 引擎、后端、MaaCore.so（在指代组件时）

**上游**（Upstream）：
MaaAssistantArknights 主仓库及其发布物；本项目从中获取核心与资源，并沿用其资源格式。
_Avoid_: 官方、原版

**运行时**（Runtime）：
一个目录，内含核心共享库及其依赖、`resource/` 与随包 CLI；来自上游 Linux 发布包的解压结果，可整体替换升级。
_Avoid_: 安装目录、MAA 目录、根目录

**资源**（Resource）：
`resource/` 下的任务定义、模板图与 OCR 模型，可独立于核心更新。
_Avoid_: 素材、数据包、asset

**任务**（Task）：
由客户端追加、核心按序执行的工作单元（如 `StartUp`、`Fight`、`Recruit`），带一组 JSON 参数。
_Avoid_: 作业、脚本、job

**任务链**（Task Chain）：
单个任务在核心内部的执行阶段（如理智作战的"识别关卡 → 编队 → 战斗 → 结算"），通过 `TaskChain*` 回调上报。
_Avoid_: 子任务、步骤

**子任务事件**（SubTask event）：
核心回调里 `SubTaskExtraInfo` 一类消息，带 `what` 字段与 details JSON；这是界面获取运行时状态的唯一来源，核心没有拉取式状态接口。
_Avoid_: 日志回调、事件流

**连接配置**（Connection）：
"如何连上设备"的一组参数：地址、adb 路径、触控模式、截图模式；对应资源里 `config.json` 的 `connection` 段。
_Avoid_: 设备档案、连接方案

**任务队列**（Task Queue）：
"一键长草"页里的卡片序列，按顺序映射为追加给核心的任务数组。
_Avoid_: 计划、列表、队列（单独使用时）

**配置档**（Profile）：
一整套客户端配置（任务队列 + 各项设置），可在多套之间切换。
_Avoid_: 配置、方案、profile 文件

**设备**（Device）：
运行游戏的 Android 实例：AVD、Waydroid、redroid 或真机，统一通过 adb 访问。
_Avoid_: 模拟器（Waydroid 不是模拟器）、手机
