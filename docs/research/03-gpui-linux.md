# GPUI 在 Linux 上的可行性（实测）

测试机：CachyOS / 16 核 / RTX 4060 / **KDE Plasma 6 Wayland**（NVIDIA 专有驱动 620.85.02），同时有 X11 `:0`。
测试代码：`/tmp/gpui-pre-probe`（一次性探针，未入库）。

## 0. 结论

1. **可行**：gpui 能在本机 Wayland + NVIDIA 上正常开窗、渲染中文、跑后台线程 → UI 的更新、用 `uniform_list` 渲染 5000 行日志不卡。
2. **选版本**：用 **`gpui-pre` 0.3.16**（zed 官方发布的 `zed@344bcda` 快照，crates.io 包名 `gpui-pre`），
   依赖里重命名为 `gpui`；配套 `gpui-pre-platform 0.3.16`（features `wayland` + `x11`）。
   **不要用 `gpui` 0.2.2**（2025-06 的旧发布）：它在本机 rustc 1.100 上编译失败
   （`xattr 0.2.3` 里 `ENOATTR` 在 `libc` 中已不存在），需要 `[patch.crates-io]` 打补丁才能过；
   而且没有 `gpui-pre-*` 的窗口/平台拆分。
3. **GPUI 只提供渲染与事件，不提供控件库**：输入框、下拉框、表格、日期选择都要自己写，
   或引入第三方 `gpui-component`（0.13，硬绑 `gpui =0.3.16`）。这是本项目最大的 UI 工作量来源。
4. **系统集成全部要自己做**：托盘、通知、全局热键、单实例、自启在 gpui 里都没有 API，
   只能走 zbus / x11rb / XDG 桌面文件（见 §5）。
5. **中文输入法有底层支持**：Wayland 走 `zwp_text_input_v3`，X11 走 XIM（`gpui-pre-linux` 内实现），
   但上层输入框控件仍需自己实现 `InputHandler`。

## 1. 编译与运行实测

| 项 | 结果 |
| --- | --- |
| `gpui` 0.2.2（dev 构建） | 24.09 s，但需 patch `xattr`（否则 `ENOATTR` 编译错误） |
| `gpui-pre` 0.3.16 + wayland/x11 features（dev 构建） | 31.83 s |
| 运行时 | KDE Wayland + NVIDIA 正常；无 Wayland/X11 回退告警；窗口有服务端装饰 |
| 中文渲染 | 正常（Noto/HarmonyOS Sans 回退，无需打包字体） |
| 后台线程 → UI | 用 `futures::channel` + `cx.spawn(...).detach()` + `cx.notify()`，5 条消息依次刷新正常 |
| `uniform_list` 5000 行 | 流畅，无掉帧（滚动条、行高、颜色均正常） |

截图（`assets/gpui-hello.png`）：一个仿 MAA 的骨架 —— 自绘标题栏 + 4 Tab + 任务卡列表 + 日志面板 + 输入框占位。

## 2. 实测踩到的 API 坑

```rust
// ① open_window 返回 Task，不 detach 窗口永不出现（Task 被丢弃即取消）
cx.open_window(opts, |_, cx| cx.new(|_| Ui::new()))
    .detach_and_log_err(cx);          // 少了这行：进程活着，但 KWin 窗口列表里没有窗口

// ② uniform_list 的闭包拿到的是 &mut App，不是 &mut Context<Self>
let me = cx.entity();                 // 在 render 里先克隆 Entity
uniform_list("logs", n, move |range, _window, cx| {
    let this = me.read(cx);           // 再自己读状态
    range.map(|i: usize| row(&this.logs[i])).collect::<Vec<_>>()
});

// ③ 自绘标题栏：需要 Client 侧装饰 + 透明标题栏 + 手动拖动
WindowOptions {
    titlebar: Some(TitlebarOptions { appears_transparent: true, ..Default::default() }),
    window_decorations: Some(WindowDecorations::Client),
    ..
}
// 标题栏上 on_mouse_down(Left) → window.start_window_move()
```

其它注意点：
- `Render` 里 `cx.entity()` 每次调用有开销，长列表的闭包要提前拿好 Entity 再 move 进去。
- `Task<T>` 到处都有（`open_window`、`cx.spawn`），忘记 detach 就是"静默不工作"，调试时先看这里。
- 文本输入没有现成控件；`InputHandler` trait（`src/input.rs`）+ `window.handle_input` 是底层入口，
  中文候选框位置由 `set_ime_cursor_rectangle` 决定。

## 3. 缺少的能力（需要外部 crate 或自己写）

| 能力 | gpui 状态 | 方案 |
| --- | --- | --- |
| 托盘 | ❌ 无 | `ksni`（StatusNotifierItem）或 `zbus` 手写；GNOME 无托盘 → 窗口内菜单降级 |
| 桌面通知 | ❌ 无 | `zbus` + `org.freedesktop.Notifications` |
| 全局热键 | ❌ 无 | X11 `x11rb` XGrabKey；Wayland `ashpd` 的 GlobalShortcuts portal |
| 单实例 | ❌ 无 | Unix socket + 二次启动激活已有窗口 |
| 开机自启 | ❌ 无 | 写 `~/.config/autostart/*.desktop` |
| 防休眠 | ❌ 无 | `zbus` logind `Inhibit` |
| 剪贴板 | ✅ `Platform::read/write_clipboard` | 直接用 |
| 文件拖放 | ✅ `.on_drop::<T>()` | 直接用 |
| 原生菜单栏 | ❌ 无 | 自绘下拉（MAA 的 WPF 菜单本来就是自绘） |
| 无障碍 | ⚠️ 基础（Accessibility 树） | 暂不投入 |
| 多窗口 | ✅ | 公告/更新/Overlay 可用独立窗口 |
| 输入框/表格/下拉 | ❌ 无 | 自写小组件，或评估 `gpui-component` 0.13 |

## 4. 依赖选型建议

```toml
[dependencies]
gpui = { package = "gpui-pre", version = "=0.3.16" }
gpui-pre-platform = { version = "=0.3.16", features = ["wayland", "x11"] }
# 视图/输入控件（可选，第三方；版本必须与 gpui 严格一致）
# gpui-component = "0.13"
```

- **精确 pin（`=0.3.16`）**：gpui 的 API 在 0.x 之间破坏性变化频繁，`gpui-component` 也要求 `=0.3.16`。
- 升级策略：每季度评估一次新版 `gpui-pre`，在独立分支上升级并回归（自绘控件多，升级成本可控）。
- 不建议 git 依赖 zed 主干：编译时间长、API 每天变、失败定位困难。
- `gpui-component`（第三方，0.13）提供 Input/Table/Select/Notification 等；实测与 `gpui =0.3.16` 绑定，
  但存在与 `gpui-kit` 之间的 API 不一致（`push_notification` 方法缺失），**按组件评估、不要整体绑定**。

## 5. 对架构的影响

- UI 层必须自带一套"小控件层"（`crates/ui-kit`：Input、Checkbox、Select、Tooltip、Table、Tab、Scroll）
  以及主题 token（颜色/字号/圆角），这样才能还原 WPF 的观感并控制升级面。
- 所有长列表（日志、作业列表、干员表）统一用 `uniform_list` + 定高行，避免虚拟化缺失导致卡顿。
- 事件循环里不要直接调 core：`AsstConnect`/`AsstAppendTask` 走 core actor 线程（见 `04-architecture-plan.md`）。
- 自绘标题栏 + 自定义窗口装饰在 Wayland 下可用，但**最大化/贴边/多显示器**需要自己处理
  （`start_window_move`、`titlebar_double_click` 等），第一版可先用服务端装饰保证可用性。
