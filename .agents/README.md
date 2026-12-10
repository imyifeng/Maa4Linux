# 项目级 skills

本目录来自 [mattpocock/skills](https://github.com/mattpocock/skills)（MIT），只取 `engineering` 与 `productivity` 两个类别。

- 上游 commit：`1fffdf0c54d934d4cde43044cdf7477ec5284dfd`
- 安装位置：`.agents/skills/<name>/SKILL.md`（Pi / Claude Code 等都会自动发现项目级 `.agents/skills/`）
- 未做任何修改；`agents/openai.yaml` 等上游附带文件一并保留

## 已安装

**engineering（20）**：`ask-matt` `codebase-design` `code-review` `diagnosing-bugs` `domain-modeling`
`grill-with-docs` `implement` `implement-spec` `improve-codebase-architecture` `pr` `prototype`
`research` `retro` `setup-matt-pocock-skills` `tdd` `to-spec` `to-tickets` `triage` `wayfinder` `wizard`

**productivity（7）**：`grilling` `grill-me` `handoff` `teach` `to-questionnaire` `wait-what` `writing-for-agents`

## 重新同步

```bash
cd /home/imyifeng/Projects/_Ref/skills && git pull
cd /home/imyifeng/Projects/Maa4Linux
rm -rf .agents/skills
mkdir -p .agents/skills
for d in ../_Ref/skills/skills/{engineering,productivity}/*/; do cp -r "$d" .agents/skills/; done
```
