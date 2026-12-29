# Puck 文档

本目录是 Puck 开源自托管版的核心文档。建议按下面的顺序阅读：

| 文档 | 适合谁 | 内容 |
| --- | --- | --- |
| [ARCHITECTURE.md](ARCHITECTURE.md) | 想了解/修改内部实现的人 | 组件、请求流、模块职责、工作台（执行中 / 产物库 / 多格式预览）、数据模型、工作区布局 |
| [CONFIGURATION.md](CONFIGURATION.md) | 部署/运维 | 全部环境变量、数据目录、执行器认证、MCP/Skills、内置 MCP 安装、定时产物保留与清理、备份与重置 |
| [WORKFLOWS.md](WORKFLOWS.md) | 使用者与二次开发者 | 六条工作流、阶段引擎、人工门、返工、交付契约、自动分类（含排查类兜底与语义分类重试）、任务状态与归档 |
| [SCHEDULED_TASKS.md](SCHEDULED_TASKS.md) | 使用者与二次开发者 | 定时任务：触发规则与节假日/调休、任务与提醒模式、AI 日报六大板块、周报邮件格式、执行过程 / `SCH-*` 编号、保留策略、API 与配置 |
| [EXECUTORS.md](EXECUTORS.md) | 接入 coding agent 的人 | 四类 CLI 执行器的命令、认证、模型/思考强度、MCP/Skills 注入方式与差异 |
| [VERIFICATION.md](VERIFICATION.md) | Tester / QA / 平台维护者 | `puck.verify.json`、`puck-verify` CLI、报告门禁、local / deploy 模式与最佳实践 |
| [DEVELOPMENT.md](DEVELOPMENT.md) | 贡献者 / 维护者 | 本地开发、构建、测试、调试、改动指引、**上游同步 / 发布流程**与发布检查 |
| [API.md](API.md) | 集成方/脚本作者 | HTTP API 分组、任务动作、执行中、产物清理、验证接口、SSE 与错误格式 |

其它入口：

- 根目录 [README（中文）](../README.md) / [README (English)](../README.en.md)
- 前端开发说明：[web/README.md](../web/README.md)
- 贡献指南：[CONTRIBUTING.md](../CONTRIBUTING.md)
- 安全策略与威胁模型：[SECURITY.md](../SECURITY.md)
- 上游同步与 GitHub 发布流程：[DEVELOPMENT.md](DEVELOPMENT.md) 的「上游同步 / 发布流程」

> 文档中的示例主机名、仓库名、任务编号均为虚构（如 `example.com`、`demo-api`、`PUCK-1`）。请替换为你自己的环境。
