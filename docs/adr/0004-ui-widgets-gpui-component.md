# UI 控件采用 gpui-component 原语，页面层自建

GPUI 只提供渲染原语，输入框、下拉、复选与弹层若全部自建，中文 IME 与选择交互的隐性成本最高。决定用 `gpui-component`（Apache-2.0，精确绑定 `gpui =0.3.16`）提供 Input/Select/Checkbox/Dialog/Notification，任务卡、Tab、日志面板、自绘标题栏与主题映射仍由 `ui-kit` 自建；以 spike（中文 IME、下拉、主题覆盖、编译）通过为前置。

## Considered Options

- **全部自建**：控制力最强，但 IME、选择器、弹层都要重写，M1 工期不可控。
- **整体采用 gpui-component 的页面与主题**：控件齐全，但视觉与 WPF 对齐受制，且把周更的 0.x API 面整体纳入升级成本。

## Consequences

- `ui-kit` 只保留薄包装，替换控件实现的爆炸半径受控；升级 `gpui` 时必须同步 `gpui-component`。
- spike 不通过则退回自建，并重写本 ADR。
