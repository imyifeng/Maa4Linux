# MaaCore 在 Linux 上的边界（构建 / 分发 / 运行时 / C API）

调研对象：`MaaAssistantArknights` main @ `e574b9d1e1`（v6.23.3 之后），以及其 submodule 仓库
`maa-cli`、`MaaUnified`、`MaaUtils`。所有路径均相对 MaaAssistantArknights 仓库根目录。

## 0. 结论

- MaaCore 是纯 C++17 共享库 `libMaaCore.so`，C ABI 极薄（`include/AsstCaller.h` 约 40 个函数），
  **Rust 用 `libloading` 运行时 dlopen 是最合适的集成方式**（不是 build-time link）。
- Linux **官方有预编译产物**：`MAA-v<ver>-linux-{x86_64,aarch64}.tar.gz` 与 `.AppImage`
  （v6.23.3 实测存在，239 MB / 226 MB），基于 MaaLinuxToolchain 交叉编译，只要求 glibc ≥ 2.31。
- 三方依赖（OpenCV / onnxruntime / fastdeploy_ppocr(PaddleOCR) / zlib / boost）来自 **MaaDeps** 预编译包，
  仓库内 `3rdparty/` 只有 lz4 与几个 header，**没有** opencv/onnxruntime 的 submodule。
- Linux 上截图/触控完全可用：`adb exec-out screencap | gzip`、`screencap -p`、ARPS（`resource/arps/`）、
  minitouch / maatouch（二进制随 `resource/minitouch/` 提供，MaaCore 自己 adb push）。
  MuMu / 雷电 / Win32 / PlayCover 在 Linux 上被编译掉或不会被选中。
- **UI 需要的运行状态全部走回调**（`SubTaskExtraInfo` / `TaskChainExtraInfo` / `ConnectionInfo` 的 `what` 字段）；
  core 没有 pull 式状态 API，实时画面只能靠 `AsstGetImage`（PNG）或 `AsstAsyncScreencap`。
- 官方 Rust 参考实现是 **maa-cli**（`maa-sys` / `maa-core` / `maa-dirs` / `maa-installer` ...），
  **未发布到 crates.io**（`crates.io` 查询 `maa-sys` 返回 `does not exist`），只能 git 依赖或 vendor。
- MaaCore **不校验** resource 版本与 core 版本是否匹配；`resource/version.json` 只描述资源/活动版本。
  兼容性判断由客户端负责。

## 1. Linux 构建

| 项 | 事实 | 位置 |
| --- | --- | --- |
| 目标 | `add_library(MaaCore SHARED ${maa_src})`，`GLOB_RECURSE` 全量 `src/MaaCore/**/*.cpp`（仅 Android 排除 OcrPack*） | `src/MaaCore/CMakeLists.txt:21` |
| 链接 | `MaaUtils OpenCV_LIBS fastdeploy_ppocr ONNXRuntime::ONNXRuntime ZLIB::ZLIB Boost::system` + Linux 追加 `pthread dl` | `src/MaaCore/CMakeLists.txt:53,74` |
| RPATH | `elseif(UNIX)` → `INSTALL_RPATH "$ORIGIN/"`（macOS 为 `@loader_path/`） | `src/MaaCore/CMakeLists.txt:145-152` |
| 安装 | `INSTALL_FLATTEN=ON` 默认，所有产物平铺到一个 prefix 目录 | `CMakeLists.txt:9-10` |
| 模拟器 extras | `WITH_EMULATOR_EXTRAS=${WIN32}` ⇒ **Linux 不编译** MuMu/LDPlayer/ModAVD | `CMakeLists.txt:13` |
| extra callers | `WITH_EXTRA_CALLERS=${APPLE}` ⇒ Linux 没有 `AsstGetMapLevelKey/AsstGetItemName` | `CMakeLists.txt:14`、`include/AsstCallerExtra.h` |
| Presets | `linux-publish-x64` / `linux-publish-arm64`（RelWithDebInfo + `INSTALL_RESOURCE=ON` + `INSTALL_PYTHON=ON` + `BUILD_WPF_GUI=OFF`） | `CMakePresets.json` |
| 三方库 | `python3 tools/maadeps-download.py x64-linux`（MaaDeps v2.15.1）；vcpkg 清单 = `opencv4` / `maa-onnxruntime` / `maa-fastdeploy` / `zlib` / `boost-*`；`ncnn` 仅 Android | `tools/maadeps-download.py`、MaaDeps 仓库 |
| 编译文档 | `cmake` + `ninja` → `maadeps-download.py` → `cmake --preset linux-x64 -DINSTALL_RESOURCE=ON -DINSTALL_PYTHON=ON` → build → install（建议 `LD_LIBRARY_PATH` 而非装 `/usr`） | `docs/zh-cn/develop/linux-tutorial.md` |

CI（`.github/workflows/ci.yml`，`ubuntu` job）：maadeps → `cmake --preset linux-publish-x64 -DMAA_HASH_VERSION=<tag>`
→ build → install → 从 MaaFramework release 取 `libMaaAdbControlUnit.so` 放进 `install/`
→ 在 `src/maa-cli` 里 `cargo build --release --package maa-cli` 产出 `install/maa`
→ `appimagetool` 打 AppImage + `tar czvf MAA-<tag>-linux-<arch>.tar.gz .`

⇒ **Linux 的 tar.gz = 一个可直接运行的完整运行时目录**：`libMaaCore.so`、`libMaaUtils.so`、
`libMaaAdbControlUnit.so`、MaaDeps 运行时 `.so`、`resource/`、`maa`（CLI）、`Python/`。

## 2. 运行时目录约定

| 项 | 约定 | 位置 |
| --- | --- | --- |
| user dir | `AsstSetUserDir(path)` → `absolute(path)`，目录必须已存在否则返回 false | `src/MaaCore/AsstCaller.cpp:48-54`、`Utils/WorkingDir.hpp:20-35` |
| resource dir | `AsstLoadResource(path)` 内部取 `path/"resource"`；若 `UserDir` 为空则用 `path` 兜底 | `src/MaaCore/AsstCaller.cpp:56-72` |
| 顺序硬约束 | `SetUserDir` 必须在**任何日志输出前**（Logger 构造时抓 `UserDir`）；推荐 `SetUserDir` → `SetStaticOption` → `LoadResource` → `CreateEx` | `Utils/Logger.hpp:760` |
| 日志 | `<user>/debug/asst.log`（64 MB 轮转→`asst.bak.log`）、`crash.log` | `Utils/Logger.hpp:1147,1189` |
| 缓存 | `<user>/cache/avatars`、`<user>/cache/CombatRecord` | `Config/ResourceLoader.cpp:142` 等 |
| 调试图片 | `<user>/debug/...` 由各 task 写入 | `Utils/DebugImageHelper.hpp:23` |
| 增量资源 | 再次 `LoadResource(<另一目录>)` 会**叠加**加载（外服 `resource/global/*`、热更新 `cache/resource`） | `src/Python/sample.py:20-47` |

## 3. C API 形状

- 类型：`AsstHandle`/`AsstBool(uint8)`/`AsstSize(uint64)`/`AsstMsgId(int32)`；回调
  `void (*)(AsstMsgId, const char* details_json, void* custom_arg)`。
- 调用约定：`ASST_CALL` 在 Linux 为空（普通 cdecl），导出符号 `visibility("default")`（`include/AsstPort.h`）。
- 函数分组：

| 组 | 函数 |
| --- | --- |
| 全局 | `AsstSetUserDir` `AsstLoadResource` `AsstSetStaticOption` `AsstGetVersion` `AsstLog` `AsstGetNullSize` |
| 实例 | `AsstCreate` `AsstCreateEx` `AsstDestroy` `AsstSetInstanceOption` `AsstSetConnectionExtras` |
| 连接 | `AsstConnect`(deprecated/同步) `AsstAsyncConnect` `AsstConnected` `AsstBackToHome` |
| 任务 | `AsstAppendTask` → `AsstTaskId`、`AsstSetTaskParams`、`AsstStart`、`AsstStop`、`AsstRunning`、`AsstGetTasksList` |
| 异步小操作 | `AsstAsyncClick`、`AsstAsyncScreencap` |
| 取数 | `AsstGetImage`(PNG)、`AsstGetImageBgr`(原始 BGR)、`AsstGetUUID` |
| Windows only | `AsstAttachWindow`、`AsstAsyncAttachWindow`、Win32 screencap/input 枚举 |

- **task type 共 21 个**（`src/MaaCore/Assistant.cpp:317-360` + `Task/Interface/*.h`）：
  `StartUp` `CloseDown` `Fight` `Recruit` `Infrast` `Mall` `Award` `Roguelike` `Copilot`
  `SSSCopilot` `ParadoxCopilot` `SingleStep` `VideoRecognition` `Depot` `OperBox`
  `Reclamation` `Custom` `StrongholdProtocol` `SwitchTheme` `OperProgress`（`Debug` 仅 debug 构建）。
- `AsstMsg`（`src/MaaCore/Common/AsstMsg.h:11-31`）：
  `0 InternalError/InitFailed/ConnectionInfo/AllTasksCompleted/AsyncCallInfo/Destroyed`、
  `10000 TaskChain*`、`20000 SubTask*`、`30000 ReportRequest`。
  回调由 core 的独立消息线程投递（`Assistant.cpp:997-1025`，线程在 `Assistant.cpp:133-135` 创建），
  因此 Rust 回调必须 `Send`，且 callback 对象的生命周期必须活过 `AsstDestroy`（`AsstDestroy` 会先 join 再发 `Destroyed`）。
- Static/Instance option（`src/MaaCore/Common/AsstTypes.h:31-64`）：
  `CpuOCR` / `GpuOCR`（Windows=DirectML，其他平台=CPU，`webgpu:<id>`）；
  `TouchMode`（`"minitouch"|"maatouch"|"adb"|"MaaFwAdb"|"MumuExtras"|"ModAvdExtras"`）、
  `DeploymentWithPause`、`AdbLiteEnabled`、`KillAdbOnExit`、`ClientType`。
- UI 需要的一切运行时状态都来自 `SubTaskExtraInfo.what`（约 130 处回调点）：`StageInfo`、`StageDrops`、
  `UseMedicine`、`FightTimes`、`BattleFormationSelected`、`DepotInfo`、`OperBoxInfo`、`OperProgress*`、
  `EnterFacility`、`RoguelikeSettlement`、`SSSSettlement`、`StrongholdSettlement`、`PixelPaintProgress` …

## 4. 控制器：Linux 上能做什么

- 控制器由**用户设置的 TouchMode** 决定，不做自动探测（`Controller.cpp:410-450`，默认回落 Minitouch）。
- 截图方式（`AdbController.h:222-235` + `AdbController.cpp:783-961` 择优计时）：`RawByNc`、`RawWithGzip`、`Encode`、`ARPS`；
  MuMu/LD extras 与 ModAVD 在 Linux 编不进来。
  命令模板在 `resource/config.json` 的 `connection[0]="General"`，例如
  `"[Adb] -s [AdbSerial] exec-out \"screencap | gzip -1\""`。
- 触控：

| 方式 | Linux | 说明 |
| --- | --- | --- |
| `adb shell input tap/swipe` | ✅ | 零依赖最慢 |
| minitouch | ✅ | `resource/minitouch/{arm64-v8a,armeabi,armeabi-v7a,x86,x86_64}/minitouch`，core 自动 push + chmod |
| maatouch | ✅ 推荐 | `resource/minitouch/maatouch`，`app_process` 启动 |
| ARPS 截图增强 | ✅ | `resource/arps/arps-device.apk` + `adb reverse` |
| MaaFwAdb | ⚠️ | 需要 `libMaaAdbControlUnit.so`（官方 Linux 包内已含） |
| Mumu / LD / ModAVD / Win32 / PlayCover | ❌ | 前三个被 `WITH_EMULATOR_EXTRAS` 编译掉；Win32 整文件 `#ifdef _WIN32`；PlayCover 仅越狱 iOS |

## 5. 现有 Rust 绑定

| 来源 | 结论 |
| --- | --- |
| `src/Rust/`（maa_server，v0.0.1） | 实验性：`build.rs` 里 `cargo:rustc-link-lib=MaaCore`（编译期链接），只有 ~130 行手写 bindgen 输出。**只作参考，不复用** |
| crates.io | `maa-sys` / `maa-core` / `maa-dirs` **不存在**；`maa` 0.3.0(2022)、`maa_types` 0.3.2(2023) 已废弃；`maa-framework*` 是另一套框架（MaaFramework），不是 MaaCore |
| `maa-cli` workspace | 13 个 crate，license **AGPL-3.0-only**，edition 2024 / rust 1.88：`maa-sys`(libloading 运行时加载 + `link!` 宏)、`maa-core`(安全 `Assistant` 封装、callback Box + Drop 顺序保证)、`maa-dirs`(XDG 目录 + `find_library/find_resource`)、`maa-installer`(core/resource 下载、ETag 增量、MirrorChyan)、`maa-types`/`maa-value`(任务参数类型)、`maa-version`(release manifest) |

关键实现点：
- 加载：`maa-cli/src/run/mod.rs:303-320` — 先 `dirs::find_library()` 拿显式路径，否则回退 `libMaaCore.so`。
- 初始化顺序：`setup_core()` — `set_user_dir(dirs::state().ensure())` → `static_options.apply()` → `resource.load()`。
- 目录：`maa-dirs` 用 `ProjectDirs::from("com","loong","maa")` ⇒ `~/.local/share/maa`、`~/.config/maa`、
  `~/.cache/maa`、`~/.local/state/maa`，支持 `MAA_DATA_DIR` 等环境变量覆盖。

## 6. 资源与更新

- `resource/` 实测约 280–320 MB：`Arknights-Tile-Pos`(100M)、`global`(45M)、`template`(43M)、`onnx`(43M)、
  `PaddleOCR`(30M)、`PaddleCharOCR`(12M)、`roguelike`、`copilot`、`tasks`、`stages.json`、`battle_data.json`、
  `infrast.json`、`item_index.json`、`recruitment.json`、`arps/`、`minitouch/`、`platform_diff/`。
- `resource/tasks/tasks.json`（约 1114 条任务定义）+ `tasks/<subdir>/*.json` 两种布局都支持
  （`Config/ResourceLoader.cpp:173-187`），并会叠加 `<name>_custom.json`（`ResourceLoader.cpp:109-122`）。
- 版本：`resource/version.json` = `{activity, gacha, last_updated}`；**core 不校验它**
  （`ResourceLoader.cpp:97-100` 只检查路径存在）。core 版本用 `AsstGetVersion()` 取。
- 更新渠道：

| 渠道 | 端点 / 实现 |
| --- | --- |
| core 版本清单 | `https://api.maa.plus/MaaAssistantArknights/api/version/{stable,beta,alpha}.json` → `details.assets[]` |
| core 下载 | release asset `MAA-v<ver>-linux-x86_64.tar.gz`（maa-cli `installer/maa_core.rs` 的命名规则） |
| 资源增量 | MaaRelease 静态 API（默认 `https://github.com/MaaAssistantArknights/MaaRelease/raw/main/MaaAssistantArknights/api`），ETag 增量，默认 3600s 检查间隔（maa-cli `config/cli/hot_update.rs`） |
| 资源全量 | `https://github.com/MaaAssistantArknights/MaaResource/archive/refs/heads/main.zip`、`MaaResource` git |
| MirrorChyan | `https://mirrorc.top/api/resources/MaaResource/latest?current_version=..&cdk=..&sp_id=..`（仅资源） |
| 关卡/活动表 | `https://api.maa.plus/MaaAssistantArknights/api/gui/StageActivityV2.json` |

## 7. 对 Rust 客户端的设计含义

1. **分发模型**：以官方 `MAA-v<ver>-linux-x86_64.tar.gz` 为"运行时"单元，解到
   `~/.local/share/maa4linux/`（`lib/` + `resource/`），客户端只负责"下载/校验/解压/指路"，
   与 maa-cli 的 `data/lib` + `data/resource` 布局对齐。升级 = 换目录 + 重启（进程内不能热替换 core）。
2. **加载方式**：`libloading` + 显式路径；core 自带 `$ORIGIN` RPATH，同目录依赖无需 `LD_LIBRARY_PATH`。
3. **不要 build-time link**：否则构建机必须有 core，无法支持"用户自带/自动下载 core"。
4. **依赖 maa-cli 的 crate 而不是自己造轮子**：FFI 绑定、回调生命周期、XDG 目录、core/resource 安装与增量更新
   都已实现且是官方维护。代价是 **AGPL-3.0-only 传染**（本项目本身也是 AGPL，无冲突），以及需要 pin 住 git commit。
5. **必须自己实现的部分**：callback → UI 事件路由（channel + 主线程 update）、日志格式化与彩色分级、
   任务参数 JSON 构造（可借 `maa-types`/`maa-value`）、连接配置的 UI 与 adb 路径探测、托盘/通知/热键。
6. **需要考虑 adb**：MaaCore 不内置 adb，Linux 上要么用系统 `adb`（`android-tools`），要么下载
   `platform-tools-latest-linux.zip`。当前开发机没有 `adb`，也没有 waydroid，需要先装。

## 8. 实测验证（2026-12-08，本机）

用官方 `MAA-v6.23.3-linux-x86_64.tar.gz` 解包到 `~/maa-test/rt`（508 MB，`resource/` 280 MB），
Rust + `libloading` 直接 `dlopen`（探针代码 `/tmp/maa-probe`，未入库）：

```
version = v6.23.3
set_user = 1
load     = 1
handle   = 0x55cbe4bb4e30 created in 127.129µs
[msg 2] {"details":{"adb":"127.0.0.1:5555","address":"adb","config":"General"},"what":"ConnectFailed",...}
[msg 4] {"async_call_id":1,"details":{"cost":1,"ret":false},"what":"Connect"}
connected = 0 after 20.1s, msgs=2
append StartUp -> 0        # 未连接时任务 ID 返回 0
start = 1
[msg 5] {}                 # AllTasksCompleted
destroyed, total msgs=3
```

同时验证：

| 检查 | 结果 |
| --- | --- |
| `ldd libMaaCore.so` | 0 个 "not found"（`$ORIGIN` RPATH 生效，`libMaaUtils/libopencv_world4/libonnxruntime/libc++/libunwind` 全部找到） |
| `AsstLoadResource(rt)` | 返回 1；`asst.log` 显示 `ResourceLoader::load | leave, 142 ms` |
| 日志落盘 | `<user>/debug/asst.log` 34 KB，逐条 trace |
| `maa --version`（包内 CLI） | `maa 0.7.8` 正常 |
| 回调线程 | 异步投递正常，进程退出前 `AsstDestroy` 能 join（未崩溃） |

注意：`AsstInited` 不是导出符号（`inited()` 是 core 内部函数），判断加载结果用 `AsstLoadResource` 返回值。
`AsstAppendTask` 在未连接时返回 0，UI 侧不要把它当成"任务 ID 必须 > 0"。
