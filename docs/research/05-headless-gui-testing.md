# 隔离的 GUI 冒烟与截图（Linux）

日期：2026-12-11
状态：已验证；用于 M1 及后续 UI 票的 agent 自检

## 背景

在用户正在使用的 KDE Wayland 会话里直接开窗、用 XTest 注入键鼠，会触发 KDE 的
「远程控制」授权弹窗（`python3 正在请求控制输入设备`），抢占焦点并打断用户。
#17 的 spike 就这样干扰过一次真实桌面。

结论：**GUI 验证必须跑在独立的 display / compositor 里**，不能复用
`DISPLAY=:0` 或 `WAYLAND_DISPLAY=wayland-1`。

## 方案一：嵌套 KWin 虚拟后端（本机零安装，已验证）

KWin 6.8 自带 `--virtual`，渲染到虚拟 framebuffer，不会在用户桌面出现窗口。
配合私有 D-Bus 与私有 `XDG_RUNTIME_DIR`，再让 `spectacle` 从同一个嵌套会话截图。

```bash
scripts/gui-smoke-headless.sh --wait 2
# 输出：.dev/gui-smoke/shot.png（.dev/ 已 gitignore）
```

脚本内部等价于：

```bash
dbus-run-session -- bash -c '
  export XDG_RUNTIME_DIR=$(mktemp -d)
  chmod 700 "$XDG_RUNTIME_DIR"
  export XDG_CURRENT_DESKTOP=KDE
  unset DISPLAY WAYLAND_DISPLAY
  kwin_wayland --virtual --socket wayland-test --xwayland \
    --width 1280 --height 720 --no-global-shortcuts --no-lockscreen \
    --inputmethod /bin/true &
  sleep 2
  WAYLAND_DISPLAY=wayland-test ./.dev/target/debug/maa4linux-gui &
  sleep 2
  WAYLAND_DISPLAY=wayland-test spectacle -b -n -f -o shot.png
'
```

要点：

- `--virtual` 不占 DRM，也不出现在宿主 KWin；
- 私有 `dbus-run-session` 避免和宿主的 `org.kde.KWin` 重名；
- `setsid` + 杀进程组，确保 KWin 退出时带走 Xwayland / 输入法；
- `--inputmethod /bin/true` 防止嵌套会话再拉起 fcitx5 干扰宿主；
- `QT_IM_MODULE=none`、`XMODIFIERS=@im=none` 等隔离输入法；
- `MAA4LINUX_DATA_DIR` 指向临时目录，不碰用户配置。

已验证：1280×720 截图中 800×600 的 Maa4Linux 窗口、四个 Tab 与占位文案均可见。
第一次截图还暴露了 `ui-kit` 的 ARGB/RGBA 字节序 bug（未选中 Tab 文字透明），
修复后复查通过，说明这条链路足以做视觉回归。

限制：**Wayland 原生窗口的指针/键盘注入没有打通**。KWin 不支持
`zwlr_virtual_pointer` / `zwp_virtual_keyboard`，`wtype` 对 KWin 无效。
需要点击/输入时，走方案二（X11 后端 + XTest/xdotool），或把交互留给用户手工验收。

## 方案二：Xvfb + 轻量 WM（需要安装，交互最完整）

适合测试 X11 后端、标题栏按钮、Tab 点击、表单输入。

```bash
sudo pacman -S --needed xorg-server-xvfb openbox xdotool imagemagick

Xvfb :99 -screen 0 1280x720x24 &
DISPLAY=:99 openbox &
DISPLAY=:99 ./.dev/target/debug/maa4linux-gui &
DISPLAY=:99 xdotool search --name Maa4Linux
DISPLAY=:99 import -window root shot.png
```

- 完全独立的 X server，不碰宿主 `:0`；
- `xdotool` 可点击、输入、拖拽；
- `WindowDecorations::Client` 的自绘标题栏仍由 app 画，openbox 只提供窗口管理；
- 验证 `app_id` / `WM_CLASS` 用 `xprop`；Wayland 的 `app_id` 用方案一截图 + KWin 日志/窗口信息。
- 注意：Xvfb 没有真实 GPU，GPUI 可能需要 `LIBGL_ALWAYS_SOFTWARE=1` 或 lavapipe；
  如果 app 起不来，优先用方案一验证 Wayland 渲染，把 X11 交互测试留到有 Xvfb 环境时。

## 方案三：headless sway + grim（Wayland 视觉，需要安装）

```bash
sudo pacman -S --needed sway grim wtype
WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 sway &
WAYLAND_DISPLAY=wayland-1 grim shot.png
```

- `grim` 直接抓 wlroots 输出，适合纯视觉回归；
- `wtype` 只能发键盘；指针注入需要 `wlrctl`（AUR）或 `ydotool`（uinput/root）；
- 对 KWin 的 `app_id`、CSD、IME 行为不如方案一贴近真实 KDE。

## 方案四：labwc headless（Wayland 自动输入更完整，需要安装）

labwc 是 **openbox 风格的 Wayland stacking compositor**，不是 openbox 这个 X11 WM 的
直接继任者，不能替换方案二里的 openbox。但它基于 wlroots，源码里明确启用了：

- `WLR_BACKENDS=headless` 与虚拟输出（`VirtualOutputAdd` / `HEADLESS-X`）；
- `wlr_screencopy_v1`，所以 `grim` 可用；
- `zwlr_virtual_pointer_v1` 与 `zwlr_virtual_keyboard_v1`，所以 `wtype` 可发键盘，
  指针可由 `wlrctl`（AUR）或自写的小客户端注入。

```bash
sudo pacman -S --needed labwc grim wtype
WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 labwc --socket wayland-test &
WAYLAND_DISPLAY=wayland-test wlr-randr --output HEADLESS-1 --custom-mode 1280x720
WAYLAND_DISPLAY=wayland-test ./.dev/target/debug/maa4linux-gui &
WAYLAND_DISPLAY=wayland-test grim shot.png
WAYLAND_DISPLAY=wayland-test wtype 'hello'
```

注意输出名以 `wlr-randr` 实际列出的为准；`wlrctl` 不在 Arch 官方仓库，需要 AUR 或
源码构建。labwc 测的是 wlroots 行为，不是 KWin；KDE 的 `app_id`、CSD、KWin 规则仍应
用方案一复核。

## 建议

- **agent 默认**：方案一（零安装、无感、截图够用）。
- **需要点击/输入的自动化**：方案二 Xvfb；或只自动验证纯逻辑，交互交给用户。
- **发布前人工验收**：用户自己的 KDE 会话，按 #29 的清单跑一遍。
- 任何方案都不要在宿主 `DISPLAY=:0` / `wayland-1` 上注入输入；不要尝试点系统授权弹窗。
