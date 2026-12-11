# Maa4Linux

MAA（MaaAssistantArknights）的 Linux 原生客户端：Rust + GPUI，复用上游 MaaCore（C ABI，运行时 `dlopen`）
与上游 `resource/`。不重写业务逻辑，也不在编译期链接核心。

## 文档

- 调研报告：`docs/research/00-summary.md`（结论、路线、MVP、风险）
- 领域文档：`GLOSSARY.md`、`docs/adr/`（由 `/grill-with-docs` 按需惰性创建）
- Agent 约定：`docs/agents/`

## 工作流

- `main` 已锁定：禁止直接 push，**所有改动走 PR**（含文档、配置）
- 构建产物固定在 `.dev/target`（见 `.cargo/config.toml`），一次性探针放 `.dev/probes/`
- 验证核心相关改动时用 `.dev/runtime/`（官方 Linux 运行时包，已解包）
- GUI 自动化（开窗/点击/输入/截图）一律用 `scripts/gui-smoke-labwc.sh`：私有 headless
  labwc，不碰用户桌面；KDE 专属行为（`app_id`、CSD）用 `scripts/gui-smoke-headless.sh`
  的嵌套 KWin。两者都禁止在宿主 `DISPLAY=:0` / `wayland-1` 上注入输入
- 合并方式：squash（保持 main 线性）

## Commit 格式

Conventional Commits，**中文主题**，一行 50 字以内：

```
<type>(<scope>): <中文简述>

<可选正文：为什么改、影响面>
```

- `type`：`feat` / `fix` / `refactor` / `perf` / `test` / `docs` / `chore` / `build` / `ci`
- `scope`（可省）：`core`（FFI/运行时）、`ui`（GPUI 界面）、`runtime`（core/资源下载与布局）、
  `config`、`i18n`、`docs`、`deps`、`ci`
- 破坏性变更：`type(scope)!:`，并在正文写 `BREAKING CHANGE: ...`
- 主题写"做了什么"，正文写"为什么"；不写 `update file`、`fix bug` 这类无信息量主题

## Issue 格式

标题：`[<area>] <一句话描述>`，`area` 取 `core` / `ui` / `runtime` / `device` / `packaging` / `docs`。

正文固定三段（缺哪段就写"无"）：

```markdown
## 背景
为什么要做/为什么是问题，带证据（日志、截图、上游链接）。

## 期望
可验收的结果；涉及界面时给出对标 WPF 的哪个界面/行为。

## 备注
依赖、风险、相关 issue/PR（`Blocked by: #12`）。
```

标签：按 `docs/agents/triage-labels.md` 的五个角色打，不新造同义标签。

## PR 格式

标题与 commit 主题同格式（squash 后就是 main 上的那条 commit）。

正文用 `pr` skill 的模板：

```markdown
## Summary
改了什么、为什么；结构变化用一小段树/图说明。

## Evidence
- **Before:** 失败输出 / 旧截图
- **After:** 通过输出 / 新截图

## Merge Danger
**Door:** one-way / two-way
**Blast Radius:** <一个词>
```

- 关联 issue 用 `Closes #<n>`（放在 Summary 末尾）
- 纯文档 PR 的 Evidence 可以是"文档路径 + 关键结论摘录"
- 未跑过的验证不要写；写明"未验证"比编造证据好

## Agent skills

### Issue tracker

Issues 与 spec 落在 GitHub Issues，用 `gh issue` 操作。见 `docs/agents/issue-tracker.md`。

### Triage labels

五个规范标签：`needs-triage` / `needs-info` / `ready-for-agent` / `ready-for-human` / `wontfix`。见 `docs/agents/triage-labels.md`。

### Domain docs

单上下文：根 `GLOSSARY.md` + `docs/adr/`，按需创建。见 `docs/agents/domain.md`。
