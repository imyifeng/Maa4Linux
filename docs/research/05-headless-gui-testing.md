# 隔离的 GUI 冒烟与截图（Linux）

日期：2026-12-11
状态：方案一、方案四已验证；方案四是默认的交互式自动化链路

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

限制：KWin 不支持 `zwlr_virtual_pointer` / `zwp_virtual_keyboard`，`wtype` 对 KWin
无效，所以这条链路只能截图。需要点击/输入时用方案四的 labwc。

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

## 方案四：labwc headless（已落地为交互式自动化）

`scripts/gui-smoke-labwc.sh` 在私有 `XDG_RUNTIME_DIR` 里启动 headless labwc，完成
开窗、截图、点击、输入和拖拽。它不碰宿主 `DISPLAY` / `WAYLAND_DISPLAY`，也不会
在用户桌面出现窗口；后续 UI 票的自动化验证默认走这条链路。

依赖：`labwc`、`grim`、`wtype`、`wlr-randr`；指针注入还需要 `cc`、`wayland-scanner`
和 `wayland-client` 头文件（Arch：`pacman -S labwc grim wtype wlr-randr wayland`）。
没有 root 时，也可以把发行版包解到 `.dev/gui-tools/bin/`；脚本会优先使用该目录
（`.dev/` 已在 `.gitignore` 中）。

```bash
scripts/gui-smoke-labwc.sh --wait 2 \
    --click 486,130 --sleep 1 --shot settings.png \
    --click 600,326 --type adb-test --shot typed.png
```

坐标相对输出左上角，按当前 800×600 窗口在 1280×720 会话里的位置；窗口尺寸或
主题变化后先 `--shot` 看一眼再点。

动作按命令行顺序执行：

- `--click X,Y`：在输出坐标处左键单击；
- `--drag X1,Y1,X2,Y2`：从起点按下、拖到终点、松开；
- `--scroll X,Y,STEPS`：在坐标处滚动滚轮，正数向下、负数向上；
- `--type TEXT` / `--key KEY`：经 `wtype` 发键盘输入；
- `--sleep SECONDS`：等待渲染或异步动作；
- `--shot NAME`：截图到 `<out>/NAME.png`（默认 `.dev/gui-smoke/`）。

实现要点：

- labwc 0.20.3 没有 `--socket` 参数；脚本用私有 `XDG_RUNTIME_DIR` 并自动探测
  `wayland-*` socket（通常是 `wayland-0`）。
- `WLR_BACKENDS=headless` + `WLR_LIBINPUT_NO_DEVICES=1`，输出名由 `wlr-randr`
  自动探测，默认设为 1280×720。
- `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_CACHE_HOME` 全部隔离，labwc 不会读取
  用户的 `~/.config/labwc`，`MAA4LINUX_DATA_DIR` 也指向临时目录。
- `wtype` 通过 `zwlr_virtual_keyboard_v1` 发键；指针通过仓库自带的
  `scripts/wayland/wlr-pointer.c` 注入（`zwlr_virtual_pointer_v1`），不需要 AUR 的
  `wlrctl`。helper 在脚本运行时用 `wayland-scanner` 现场编译，用完即删。滚轮走
  `axis_discrete`：gpui 在 `axis_source=wheel` 时会忽略连续的 `axis` 事件。
- 截图用 `grim -o <output>`，与鼠标/键盘注入共用同一个私有 session。

限制：这套环境是 wlroots，不是 KWin。`app_id`、CSD、KWin 规则等 KDE 专属行为仍要
用方案一或用户真实会话复核；软件渲染下首帧布局偶尔滞后，交互后复查截图即可。
窗口未激活时，第一次点击只会激活窗口、不会传给控件；需要点某个控件时，先点一次
空白处，或把同一个 `--click` 重复一次。

## 建议

- **agent 默认**：方案四（`scripts/gui-smoke-labwc.sh`）。需要点击、输入、拖拽或
  截图时都用它，全程跑在后台，不干扰用户的 KDE 会话。
- **KDE 专属验证**：`app_id`、CSD、KWin 规则用方案一（嵌套 KWin，零安装、只能
  截图）；发布前人工验收仍由用户在自己的 KDE 会话里完成。
- 方案二（Xvfb）和方案三（sway）保留为备选，不再是默认路径；方案二适合验证 X11
  后端本身。
- 任何方案都不要在宿主 `DISPLAY=:0` / `wayland-1` 上注入输入；不要尝试点系统授权弹窗。
