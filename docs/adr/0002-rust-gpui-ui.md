# 客户端用 Rust + GPUI，而不是复用上游 MAAUnified

上游已经在做跨平台 GUI（`MAAUnified`，Avalonia + .NET 10），但项目尚不成熟：Linux 包只随 alpha/beta 发布，Stable 不带，功能矩阵里连接设置与任务队列仍标为 InProgress。我们选择 Rust + GPUI 自建 Linux 原生客户端，界面按上游 WPF 客户端的布局与交互还原（自绘样式，保留主题化空间）。

## Considered Options

- **MAAUnified（Avalonia/.NET）**：复用现成功能，但技术栈与维护方向不受我们控制，且不成熟；也不希望与它共用技术路线。
- **maa-cli**：官方 CLI，无 GUI，不满足"客户端"目标。
- **Tauri / egui / Iced**：同样能出界面，但要么依赖 WebView（与原生桌面集成割裂），要么控件与布局能力强弱不等；GPUI 已在本机 Wayland + NVIDIA 上实测可用。
