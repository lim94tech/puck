# 端到端验证（E2E）

Puck 的 Tester 不会只读源码或写一份纯文本验收结论：对于 `dev` / `standard` 等需要 E2E 的工作流，它必须在隔离环境里真实启动服务、执行浏览器或接口测试、产出可核验的证据，并写出结构化的 `verification/report.json`。平台会重新计算门禁，不采信自由文本的 `PASS`。

## 1. 验证是怎么发生的

1. Builder（或 Tester）在**任务工作区根目录**编写 `puck.verify.json`，声明服务（host 进程或 Docker Compose）、seed 命令、test 命令、就绪检查等。
2. Tester 执行 `./puck-verify scan` 做环境分析，写 `verification/e2e/ENVIRONMENT.md`，再 `./puck-verify up` 启动环境、`./puck-verify test` 执行 seed + test。
3. Tester 写 `verification/report.json`：schemaVersion=1，requirements（AC）→ checks → evidence；`environment.envId`/`runId` 指向本轮真实 run，evidence 包含本轮 run 日志和截图/日志等文件。
4. 平台运行 `verify::gate_after_tester` 校验报告、证据新鲜度、实跑 run、前端真实服务/截图要求等，结果展示在任务详情「验证」tab。门禁失败会按阶段返工或升级人工。

可用的验证方式：

- **local 模式**：在宿主或 Docker Compose 中启动隔离环境；随机端口，测试数据/临时卷，结束后清理。
- **deploy 模式**：项目 E2E 使用共享测试环境。Tester 先做本地预验收，然后人类通过「部署到测试环境（你）」门确认 URL 与逐 repo 部署 commit，Tester 再用 `remote` profile 在指定环境做 E2E；`allowedHosts` 可限制可确认的测试环境主机。
- **人工豁免**：对无需 E2E 的任务（文档、巡检等），用户可明确回复「不需要 E2E / 豁免 E2E」；平台记录豁免后按交付物本身验收。`diagnose` 工作流不可豁免。

## 2. `puck-verify` CLI

任务工作区会生成可执行 `./puck-verify`（由平台写入，状态保存在 `.puck-verify/`）。命令：

```bash
./puck-verify scan                  # 扫描仓库语言/框架/启动脚本/docker 线索 → verification/e2e/ENVIRONMENT.scan.json
./puck-verify profile               # 查看 puck.verify.json 是否有效及 services/compose/test
./puck-verify up                    # 启动隔离环境（随机端口、独立日志），等待 ready
./puck-verify status                # 最近环境 / 测试运行 / 当前报告门禁
./puck-verify logs [service]        # 查看环境服务日志（--tail N）
./puck-verify test                  # 执行 seed + test；无环境时会先 up
./puck-verify report                # 校验 verification/report.json 并显示门禁
./puck-verify down                  # 停止环境（compose 模式会 down -v 清理容器/卷）
```

全局支持 `--json` 便于脚本读取。

## 3. `puck.verify.json`

必须放在任务工作区根目录。

### host 进程模式

```json
{
  "version": 1,
  "baseService": "web",
  "services": [
    {
      "name": "web",
      "cwd": "repos/demo-web",
      "command": "npm run dev -- --port ${PORT}",
      "portEnv": "PORT",
      "ready": "/health",
      "readyTimeoutSec": 90
    }
  ],
  "seed": "node verification/e2e/seed.cjs",
  "test": "node verification/e2e/e2e.cjs",
  "testTimeoutSec": 600
}
```

- `cwd` 相对 profile 目录（工作区根），不能含 `..`。
- 服务端口可使用平台分配值（如 `{{port}}` / `${PORT}` 或见 profile 字段）；`ready` 可以是路径（拼 `baseService`）或完整 URL。
- 前端项目要求 `services` 至少一个 `cwd` 位于 `repos/<name>`、命令是仓库自身的 dev/build/start，不能是 `verification/e2e` 下自建 harness/stub。

### Docker Compose 模式

```json
{
  "version": 1,
  "baseService": "web",
  "compose": {"file": "verification/e2e/docker-compose.e2e.yml", "project": "puck-e2e"},
  "services": [
    {"name": "web", "port": 0, "ready": "/health", "readyTimeoutSec": 120}
  ],
  "seed": "node verification/e2e/seed.cjs",
  "test": "node verification/e2e/e2e.cjs",
  "testTimeoutSec": 900
}
```

compose 文件使用平台分配的随机端口变量 `PUCK_VERIFY_PORT_<SERVICE_NAME大写>`，例如：

```yaml
services:
  mysql:
    image: mysql:8.0
    environment: {MYSQL_ROOT_PASSWORD: test, MYSQL_DATABASE: e2e}
    ports: ["127.0.0.1:${PUCK_VERIFY_PORT_MYSQL}:3306"]
  web:
    image: demo-web:e2e
    environment: {DB_HOST: mysql, DB_PORT: "3306"}
    depends_on: [mysql]
    ports: ["127.0.0.1:${PUCK_VERIFY_PORT_WEB}:80"]
```

平台以 `docker compose -p <project>-<envId> -f <file> up -d --remove-orphans` 启动，结束 `down -v --remove-orphans`；`envId` 追加到项目名以保证隔离。纯 compose 也可以不写 `services`，但需在 test 脚本里自行等待就绪。

### remote 模式（deploy）

```json
{
  "version": 1,
  "remote": {
    "baseUrl": "https://staging.example.com",
    "commits": [{"repo": "demo-web", "commit": "<deployed sha>"}]
  },
  "test": "node verification/e2e/e2e-remote.cjs"
}
```

`remote.baseUrl` 必须等于部署门确认的 URL，`commits` 必须与交付分支 HEAD 一致；`remote` 与 `compose` 互斥，remote 模式下 `services` 必须为空。

### 平台注入的环境变量

`seed` 与 `test` 运行时可见：

- `PUCK_VERIFY_BASE_URL`、`PUCK_VERIFY_ENV_ID`、`PUCK_VERIFY_PROFILE_DIR`、`PUCK_VERIFY_ARTIFACTS_DIR`
- `PUCK_VERIFY_PORT_<NAME>`（每个声明的服务）
- 前端测试时 `NODE_PATH` 指向 Playwright 依赖，可直接 `require('playwright-core')`

## 4. `verification/report.json`

```json
{
  "schemaVersion": 1,
  "verdict": "PASS",
  "summary": "验收摘要",
  "environment": {
    "envId": "venv_...",
    "baseUrl": "http://127.0.0.1:41234",
    "runId": "vrun_..."
  },
  "requirements": [{"id": "AC-1", "text": "可观察的验收标准"}],
  "checks": [{
    "id": "TC-1",
    "requirementIds": ["AC-1"],
    "title": "浏览器验证首页提交",
    "result": "passed",
    "detail": "实际观察到的结果",
    "evidence": [
      "verification/evidence/home.png",
      "verification/evidence/runs/vrun_....log"
    ]
  }]
}
```

硬性门禁（平台重算）：

- 每个 requirement 至少被一个 check 覆盖；`passed` 的 check 必须引用 `verification/` 下真实非空文件（`report.json`/`acceptance.md` 不算）且至少一份为本轮新生成；`skipped` 不算通过；`blocked` 视为环境阻塞。全部必须项都有通过证据才 PASS。
- **实跑证明**：本轮必须有一次 `status=passed` 的 `./puck-verify test` 运行（记录在 `verify_runs`）；`report.environment.envId` 必须等于该 run 的 envId（建议同时写 `runId`）；`checks[].evidence` 必须包含该 run 的日志 `verification/evidence/runs/<runId>.log`（或 runId）。缺任一项 → `FAIL（e2e-attestation-missing）`。
- **环境分析**：`verification/e2e/ENVIRONMENT.md` 必须存在且非空（≥40 字），说明仓库入口、依赖服务、启动方式、seed/隔离与清理方案。
- **前端任务**：必须启动仓库真实前端服务（见上）并提供 Playwright/Chromium 脚本；passed check 必须引用本轮真实 `.png/.jpg/.webp` 截图；`baseUrl` 普通浏览器直开应能看到可交互页面。
- 报告必须在本轮 Tester run 开始后重写（mtime 检查）；旧报告无效。
- 工作流带 `puck.verify.json` 但未提交 `report.json` → FAIL；无 profile 且属于 `dev`/`standard` → FAIL（不得只读源码/单测/写 acceptance 代替 E2E）。

## 5. 最佳实践

- 用真实仓库构建/启动脚本；只 mock 外部不可达依赖，不要 mock 页面结构/组件/样式。
- 测试数据隔离：临时容器/volume、随机端口、测试账号；不要使用生产账号/数据。
- 证据：截图、请求/响应日志、浏览器 console/pageerror、服务日志；每项 AC 都要能追溯到证据。
- 每次修改代码或报告后重新执行 `./puck-verify test`，不要引用旧 run。
- 环境/依赖起不来时诚实记 `blocked` 并附日志与阻塞原因，不要编造 PASS。

## 6. 自测插件

验证功能自带隔离自测脚本：

```bash
python3 scripts/verify_selftest.py
# 可选：PUCK_TEST_CHROME='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
```

它会用临时数据目录启动 `puck-server`，构造一个最小 demo 服务，验证 profile 解析、环境启停、浏览器测试、证据门禁、负向门禁与清理。需要先构建 `server/target/release/puck-server`，以及 Playwright Chromium（或通过 `--chrome` 指定 Chrome）。
