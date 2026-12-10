# 复用上游 MaaCore，不重写业务逻辑

MAA 的业务逻辑（截图识别、任务链、关卡导航）全部在 MaaCore 里，上游直接发布 Linux 版 `libMaaCore.so` 并通过稳定的 C ABI（`AsstCaller.h`）暴露。我们通过运行时 `dlopen` 复用它，客户端只负责界面、配置、运行时目录与设备连接；重写识别/任务链既不可维护也无法跟上游戏更新。

## Considered Options

- **重写 Rust 版核心**：上游逻辑约十万行量级，且随游戏版本高频更新，放弃。
- **编译期链接 `libMaaCore.so`**：ABI 与 glibc 版本耦合，发行版打包困难，且无法让用户自由切换 core 版本，放弃。
- **Wine 跑 WPF 客户端**：上游已支持，但不是原生客户端，体验与集成度都不达标。
