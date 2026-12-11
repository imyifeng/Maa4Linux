# gpui-component 0.13 spike（#17）

时间：M1 窗口骨架开发期间。探针：`.dev/probes/gpui-component-spike`（一次性，`.dev/` 不入库）。

## 结论

通过，按 ADR-0004 采用 `gpui-component` 的 Input/Select/Checkbox/Dialog/Notification 薄包装；
不需要改写 ADR。

| 验证项 | 结果 |
| --- | --- |
| 与 `gpui-pre =0.3.16` 同时编译 | 通过：513 个依赖全部编译，`gpui-component 0.13.0` 硬绑的 `gpui =0.3.16` 与 workspace 精确 pin 一致 |
| 窗口与中文渲染 | 通过：KDE Wayland 下开窗，`Noto Sans CJK SC` 中文正常 |
| 主题覆盖 | 通过：`Theme::update` 修改 `primary` / `background` / `font_family` 后，Checkbox、输入框与页面背景立即使用新值 |
| Input | 通过（显示层）：预置中文文本正常显示；`InputState` 实现 `EntityInputHandler` |
| Select / 弹层 | 通过（渲染层）：`Select`、Notification、Dialog 均正常构建并显示 |
| 中文 IME 候选提交 | **未验证**：本机 KDE 对注入输入有“远程控制”授权弹窗，自动化注入被拦截；留作人工冒烟 |

## 证据

- 编译：`cargo build` 于探针目录通过。
- 截图：`/tmp/spike-wayland-full.png`（窗口、中文、Checkbox、Select、主题色），不提交。
- 日志：`SPIKE: first render, theme primary = Hsla { h: 0.0, s: 0.6448598, l: 0.5803922 }`
  （即 `#D94F4F`，说明 theme override 生效）。

## 影响

- `ui-kit` 只做薄包装与主题映射；页面不直接依赖 `gpui-component`。
- 中文 IME 的人工确认与主题色校准留给后续票/用户验收。
