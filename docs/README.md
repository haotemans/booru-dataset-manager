# BDM 仓库导航

BDM 有两个入口：Windows 桌面端用于整理和人工审核，Agent CLI 提供 JSON 命令和 stdio MCP。两者使用同一份本地图库和目录，不应各维护一套数据。

## 目录一览

```text
apps/
  desktop/        egui 桌面应用：画师、角色、图库、质量中心、Agent 工作台
  agent/          bdm CLI / MCP 服务入口
crates/
  application/    用例与应用流程
  config/         非密钥设置与加载
  domain/         媒体、标签、任务等领域规则
  infrastructure/ SQLite、文件、来源站点、模型和 Agent 工作流实现
  ports/          存储、来源等外部能力接口
scripts/          随包脚本、模型工具、ModelScope 和采集脚本
tests/            Python 脚本测试；Rust 测试随各 crate 源码
tools/            独立维护工具，不是桌面程序的入口
models/           本地模型说明和占位目录，权重不入库
datasets/         专用采集项目的索引，不是 BDM 的运行图库
docs/             架构、功能、接入、数据和开发文档
.github/workflows/ 构建、验证与单独的采集作业
.agents/skills/   随仓库维护的 Agent 工作流技能
```

## 改功能从哪开始

| 关注点 | 代码入口 | 说明 |
| --- | --- | --- |
| 画师页、角色页、图库 | [gallery.rs](../apps/desktop/src/gallery.rs)；[collections.rs](../apps/desktop/src/collections.rs) | [收藏与下载](features/COLLECTION_CATALOG.md)、[UI 与交互](overview/UI_DESIGN.md) |
| 质量中心、美学 | [quality.rs](../apps/desktop/src/quality.rs)；[Gemini 筛选适配](../crates/infrastructure/src/aesthetic_screen.rs) | [先筛图再标注](features/AESTHETIC_SCREENING.md) |
| Agent / MCP | [CLI 入口](../apps/agent/src/main.rs)；[Agent 实现](../crates/infrastructure/src/agent)；[桌面工作台](../apps/desktop/src/agent_board.rs) | [控制面与租约](agent-control-plane.md)、[反重力接入](integrations/ANTIGRAVITY_MCP.md)、[审图技能](../.agents/skills/booru-visual-annotation/SKILL.md) |
| SQLite、文件、迁移 | [迁移目录](../crates/infrastructure/src/migrations) | [数据结构](data/DATABASE_SCHEMA.md)、[迁移](data/DATA_MIGRATIONS.md)、[文件存储](data/FILE_STORAGE.md)、[按需图库健康统计](features/CATALOG_HEALTH.md) |
| 来源、裁剪、导出、备份 | [来源适配](../crates/infrastructure/src/providers.rs)；[脚本](../scripts) | [来源站点](integrations/SOURCE_PROVIDERS.md)、[裁剪](features/TRAINING_CROPS.md)、[导出](features/DATASET_EXPORT.md)、[ModelScope](features/MODELSCOPE_BACKUP.md) |

## 开发与交付

- [Windows 调试交接](development/WINDOWS_DEBUG.md) 收录 V3 实测结果、隔离复测命令、渲染日志判读和 Python 兼容性问题。

- 从 [架构](overview/ARCHITECTURE.md) 和 [模块边界](overview/MODULE_BOUNDARIES.md) 入手；规划和验证状态见 [规划目录](planning)。
- 构建遵守 [仓库工作指引](../AGENTS.md)。[Rust CI](../.github/workflows/ci.yml) 生成 Windows 测试包；解压后从同一目录运行 `bdm-desktop.exe` 或 `bdm.exe mcp-serve`。保留随包的 `portable.flag` 与 `scripts/`；仓库里的脚本路径也被打包流程引用。
- 查看 [测试历史](development/TESTING.md)、[发布要求](development/RELEASE.md) 和 [安全边界](security/THREAT_MODEL.md)。正式运行数据，如 `data/`、SQLite、图库、`.env` 和密钥，不进 Git，也不用于 CI 演示。
- [PixelLoop 素材采集](PIXEL_ART_DATASET.md) 是同仓库内的独立流程；其索引不是桌面 BDM 的图库，也不是已经审核可训练的数据。
