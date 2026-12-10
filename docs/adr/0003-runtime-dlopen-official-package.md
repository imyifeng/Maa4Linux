# 运行时单元是官方 Linux 包，客户端用 dlopen 加载

客户端不打包、不编译 MaaCore，也不要求用户自己编译：首次启动下载上游官方 `MAA-v*-linux-x86_64.tar.gz`（core + `resource/` + `maa` CLI），解压到 XDG 数据目录，用 `libloading` 运行时加载 `$ORIGIN` RPATH 已配好的 `libMaaCore.so`。用户也可以把运行时根指向已有的 MAA 目录。这样 core 与资源可以独立于客户端升级，客户端不必随游戏更新重新发版。

## Consequences

- 升级 = 换运行时目录 + 重启进程（已加载的 `.so` 不能热替换）。
- 需要自己实现下载（断点续传/校验）、目录布局、资源增量更新。
- 客户端与 core 的版本差异要在启动时检查并提示，不能假设"永远配套"。
