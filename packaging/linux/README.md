# Linux 桌面集成资源

本目录提供 #28 范围内的用户级桌面集成：应用菜单项和 256px 图标。正式打包安装器
（M4）会接管二进制、运行时与资源，这里只覆盖“从菜单看到 Maa4Linux 并以
`maa4linux` 作为窗口身份启动”的最小闭环。

## 文件

| 文件 | 用途 |
| --- | --- |
| `maa4linux.desktop` | 应用菜单项；`Exec=maa4linux-gui`、`Icon=maa4linux`、`StartupWMClass=maa4linux`、`Categories=Utility;Game;`、`Terminal=false` |
| `maa4linux.png` | hicolor 256×256 图标 |
| `render-icon.py` | 从上游 `newlogo.ico` 重新生成 `maa4linux.png`（可选，需 Pillow） |

## 安装与卸载

```sh
# 安装/覆盖到 ~/.local/share（可重复执行）
scripts/install-desktop.sh

# 卸载；重复执行安全
scripts/install-desktop.sh --uninstall
```

安装位置遵循 XDG：

```text
$XDG_DATA_HOME/applications/maa4linux.desktop
$XDG_DATA_HOME/icons/hicolor/256x256/apps/maa4linux.png
```

`XDG_DATA_HOME` 默认是 `~/.local/share`。文件名固定，重复安装只会原位覆盖，不会
产生第二个菜单项；`--uninstall` 删除这两项并清理缓存的空图标目录。设置了
`DESTDIR` 时按打包根目录暂存，不刷新用户缓存。

菜单项的 `Exec` 是 `maa4linux-gui`，所以从菜单启动时该二进制必须在 `PATH` 上
（例如放到 `~/.local/bin/`）。脚本不会安装二进制；构建与安装二进制属于 M4 打包。

新建菜单项后，如果文件管理器/桌面环境没有立即刷新，可注销重登，或手动运行
`update-desktop-database ~/.local/share/applications` 与
`gtk-update-icon-cache -t ~/.local/share/icons/hicolor`。

## 图标来源与许可证

- 上游项目：[MaaAssistantArknights](https://github.com/MaaAssistantArknights/MaaAssistantArknights)（AGPL-3.0）
- 上游文件：`src/MaaWpfGui/newlogo.ico`
- 上游提交：`e574b9d1e1fef996ae7fd4d53590136516b20ea2`（2026-12-08）
- 源文件 SHA-256：`50d5b04c91b8c03fabcef9a8179dfcf4d2629ffddf37e9b7620d87fd0668c7e2`
- 转换：取 ICO 内嵌的 256×256 RGBA 帧导出为 PNG；输出 SHA-256：
  `e22c9039d18b06ec2ddacc8ec4b7f45d9c65064f58ea562d3baf5bee196c0552`

重新生成：

```sh
python3 packaging/linux/render-icon.py /path/to/MaaAssistantArknights/src/MaaWpfGui/newlogo.ico
```

Maa4Linux 与上游 MAA 同为 AGPL-3.0-only（见仓库根 `LICENSE`）；该图标是上游
项目资源的派生副本，沿用上游许可证与署名。

## 验证

无需开窗或注入输入，静态检查加临时目录安装即可重复验证：

```sh
desktop-file-validate packaging/linux/maa4linux.desktop
scripts/test-desktop-install.sh
```

`desktop-file-validate` 会对 `Categories=Utility;Game;` 给出一条 hint：包含两个主
分类的应用可能同时出现在两个菜单分组中。这是本票明确要求的分类，不是错误，退出码
为 0；自测用 `--no-hints` 避免该已知提示刷屏。

`scripts/test-desktop-install.sh` 覆盖：

- `desktop-file-validate` 通过，必需键值存在且无重复；
- `StartupWMClass`、`Icon` 与 `crates/ui/src/shell.rs` 的窗口 `app_id` 一致，
  `Exec` 与 `crates/ui/Cargo.toml` 的 `[[bin]]` 名一致（只读检查，不改 UI 代码）；
- 图标是 256×256 PNG；
- 在临时 `XDG_DATA_HOME` 里安装两次只有一份菜单项和一份图标，内容与源一致，
  `Icon=` 能解析到安装后的 PNG；
- 卸载执行两次后不残留 `maa4linux` 文件；再安装可恢复；
- `DESTDIR` 暂存只产生这两个文件；
- `--help` 可用。

## 手工验收（需要真实桌面，由用户执行）

自动化检查不启动 GUI，也不接触真实菜单。以下项需在 KDE Wayland 与 X11 下人工确认：

1. `scripts/install-desktop.sh` 后，应用菜单出现 Maa4Linux 与图标。
2. 从菜单启动能开窗（前提是 `maa4linux-gui` 在 `PATH` 上）。
3. 窗口身份为 `maa4linux`：X11 用 `xprop WM_CLASS`，Wayland 用桌面环境的窗口信息
   查看 app_id。
4. 重复执行安装命令后菜单中仍只有一个 Maa4Linux；卸载后条目消失。
5. 保存安装与启动截图作为 PR 证据。
