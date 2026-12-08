# Maa4Linux

将 [MAA（MaaAssistantArknights）](https://github.com/MaaAssistantArknights/MaaAssistantArknights) 客户端移植到 Linux 平台。

- 界面：Rust + [GPUI](https://gpui.rs)，尽量还原 Windows 客户端（MaaWpfGui）的布局与交互
- 核心：复用上游 MaaCore（C++ 共享库 + C API），不重写业务逻辑
- 资源：复用上游 `resource/`（任务、界面模板、OCR 模型等）

## 状态

调研阶段（research）。设计文档见 `docs/`。

## 许可证

本项目以 **AGPL-3.0** 发布，许可证继承自上游 MaaAssistantArknights。
见 [LICENSE](LICENSE)。

Note: MaaAssistantArknights 采用 AGPL-3.0，本项目作为其客户端的移植/衍生作品，同样遵循 AGPL-3.0。若分发二进制，须一并提供完整对应源码。
