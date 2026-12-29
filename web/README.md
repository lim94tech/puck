# Puck 工作台 · SolidJS 前端

Puck 的浏览器工作台（`web/`），由 Rust 平台（`../server`）托管构建产物 `dist/`。开发时使用 Vite（默认端口 4318）并把 `/api` 代理到平台（默认 `http://127.0.0.1:8000`）。

- 技术栈：SolidJS 1.9、Vite 6、`vite-plugin-solid`、`marked` 15；产物预览按需懒加载 `docx-preview` / `pdfjs-dist` / `pptx-preview` / `xlsx`，结构化数据用 `yaml` / `smol-toml`
- 安全：Markdown 先经 `src/components/ui.jsx` 的 `sanitizeHtml()` allowlist 过滤再渲染
- 无全局状态库：服务端状态经 `src/lib/api.js` 的 `useApi()` + SSE `/api/events` tick 刷新

## 开发与构建

```bash
cd web
npm ci
npm run dev        # http://127.0.0.1:4318，/api 与 /healthz 代理到 :8000
npm run build      # → web/dist（由 puck-server 托管）
npm run preview    # 预览生产构建
npm test           # node --test src/lib/*.test.js
```

把开发代理指向别的后端：`PUCK_API_TARGET=http://127.0.0.1:8001 npm run dev`。

## 页面 / 路由（Hash 路由）

| 分组 | 页面 | 路由 | 说明 |
| --- | --- | --- | --- |
| — | 总览 | `#/` | 待签收 / 进行中 / 需你处理、最近任务与动态、用量概览 |
| 任务 | 待办 | `#/todos` | 聚合待签收、待确认、待处理任务与问题 |
| 任务 | 执行中 | `#/running` | 正在执行的普通任务与定时任务：当前角色 / CLI / 模型 / 思考强度 / MCP / Skills，一键打开执行过程 trace |
| 任务 | 任务 | `#/tasks`、`#/tasks/:code?group=:slug` | 列表 / 看板 / 分组、筛选、搜索、排序；详情含概览、运行记录、会话、产物、验证 |
| 任务 | 已归档 | `#/archived` | 归档任务只读留档 |
| 任务 | 定时任务 | `#/schedules`、`#/schedules/new`、`#/schedules/:id/edit` | 规则 / 模板 / 执行记录（分页、状态筛选、执行过程 trace）、立即运行 |
| 资源 | 项目 | `#/projects`、`#/projects/:id` | 项目、仓库关联、E2E 配置与验收手册 |
| 资源 | 代码库 | `#/repos` | Git 仓库登记 |
| 资源 | 产物库 | `#/artifacts` | 普通任务 / 定时任务两类产物、筛选、多格式预览、下载、分享、单删与批量清理 |
| 资源 | 智能体 | `#/agents?tab=roles\|workflows` | 子 Agent（角色指令 / 执行器 / 模型 / 思考强度）与工作流（阶段画布 / 门禁 / 自动识别规则） |
| 资源 | 工具与技能 | `#/tools?tab=mcp\|skills` | MCP 服务器与 Skills 管理/测试 |
| 统计 | Session | `#/sessions` | 主 Agent / 任务 / Agent 会话、handoff、运行轨迹 |
| 统计 | 用量 | `#/usage` | Token / 成本 / 模型单价与重算 |
| 空间设置 | 工作空间 | `#/settings?tab=workspace` | 名称、编号前缀、Logo、自动归档周期、定时任务产物保留天数 |
| 空间设置 | 运行策略 | `#/settings?tab=policy` | 交接阈值、门禁开关、平台反馈迭代目标 |
| 空间设置 | 执行器与 Runtime | `#/settings?tab=runtime` | 执行器 CLI、Runtime 执行平面与角色执行器入口 |
| 底栏 | 反馈 | `#/feedback` | 反馈提交、状态流转、转为迭代任务 |
| — | 阅读页 | `#/preview/:taskCode?artifact=:id` | 交付物只读分享页（支持多格式预览） |

旧链接兼容：`#/runs` → Session 页；`#/capabilities?tab=roles|mcp|skills|repos|workflows` → 对应页面；`#/tasks?status=archived` → 已归档页；`#/workflows` → 智能体 → 工作流。

侧栏：固定顶部（品牌 / 空间切换）、中部菜单独立滚动、底部反馈 / 运行时状态 / 用户信息固定；一级分组可折叠并记忆；桌面端（≥961px）可收起为 80px 图标 rail（状态存 `localStorage`），移动端保持抽屉；「新建任务」位于「任务」子菜单内。

## 源码结构

```text
web/src/
├── main.jsx                 # render(App) + 全局样式
├── App.jsx                  # 外壳、侧栏导航、hash 路由、工作空间切换、新建任务/工作空间、toast
├── pages/                   # dashboard / todos / running / tasks / task-detail / projects /
│                            # artifacts / schedules / agents / capabilities / sessions / usage /
│                            # settings / feedback / preview / trace / verify-tab / workflows…
├── components/              # artifact-viewer.jsx（多格式预览）、ui.jsx（Modal、SelectMenu、
│                            # Markdown、Toggle…）、icons.jsx
├── lib/                     # api.js（fetch/useApi/SSE/格式化/路由）、datetime.js
└── styles/                  # index.css 汇总；base/theme + 页面/响应式样式；sidebar.css、
                             # artifact-viewer.css、running.css、schedules.css
```

## 约定

- 页面默认使用 hash 路由；任务/项目/产物链接需携带当前工作空间 `group` 参数（`withGroup` / `taskHref`）。
- 服务端接口错误统一为 `{"error": "..."}`；前端 `api()` 会抛出错误信息。
- 新增样式优先复用 `base.css` 的组件类与 `theme.css` 的语义 token，避免新增裸色值/裸圆角。
- 不提交 `node_modules/`、`dist/`；UI 文案为中文。
