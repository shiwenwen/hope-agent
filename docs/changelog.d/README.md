# 变更片段 / Changelog fragments

每个 PR 用自己的编号命名文件，例如 `123.json`。每条记录使用独立的短 ID，正文采用面向用户的一句话。脚本增加 PR 编号引用。
Use the PR number as the filename, such as `123.json`. Give each entry its own short ID and write one user-facing sentence. The script adds the PR reference.

```json
{
  "entries": [
    {
      "id": "telegram-attachments",
      "type": "Fixed",
      "text": "Telegram 消息使用新格式时仍会保留正文和附件说明。"
    }
  ]
}
```

分类 / Categories: `Added`, `Changed`, `Deprecated`, `Removed`, `Fixed`, `Security`, `Documentation`.
破坏性变更加 `"breaking": true` 并说明影响及迁移方式。For a breaking change, add `"breaking": true` and describe the impact and migration.

内部改动的免记示例 / Example for an internal change:

```json
{"skip":"internal","reason":"测试重构，产品行为未变"}
```

查看已合入、未发布的变化 / Preview merged, unreleased changes:

```bash
node scripts/changelog.mjs preview
```

参见[贡献指南](../../CONTRIBUTING.md#changelog)和[发版流程](../release-process.md)。See the [contribution guide](../../CONTRIBUTING.en.md#changelog) and [release process](../release-process.md).
