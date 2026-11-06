# ma3 2.0 实施计划

> 状态：定稿草案（2026-11-04）
> 依据：[决策日志](decision-log.md) L8-4 · [产品设计](product-design.md) · [架构设计](architecture.md) · [v1 迁移规范](v1-migration.md)
> 只列依赖顺序与验收标准，不估工期。

---

## 1. 总体路线

```text
M0 清理与骨架 ──► M1 知识核心 + MCP ──► 切换（自用 1–2 周）──► M2 网页 ──► M3 组织 + 计费 ──► M4 发布准备
                                         ▲
                                  v1 → v2 数据迁移
```

原则：

- **M1 结束即切换生产**，用自己的真实使用验证核心闭环；组织与计费放到后面（L8-4）。
- 每个里程碑结束时 CI 全绿、可部署；未完成的功能不暴露入口。
- v1 的 Rust 代码作为参考实现：可复用的部分（OAuth AS、Authing 接入、embedding 客户端、蓝绿脚本、限流）迁入新结构后改造，不整体保留。

---

## 2. 外部前置事项（尽早启动，与开发并行）

| # | 事项 | 阻塞 | 说明 |
|---|---|---|---|
| P1 | 注册 Paddle（个人卖家）并完成身份验证 | M3 | 域名审核需要价格页、用户协议、隐私政策、退款政策已上线（L8-9），所以 M3 前半段先上线这些页面再提交审核 |
| P2 | 用户协议 / 隐私政策 / 退款政策 / 内容许可文本 | M3 | 含 L3-12（内容许可与数据授权）、L6-11（允许共享账号）；建议律师审核 |
| P3 | 邮件服务选型与域名 SPF / DKIM / DMARC | M3 | 见风险 R4 |
| P4 | 确认 Authing 应用配置可沿用（回调地址改为新路由） | M1 | — |
| P5 | Payoneer 或银行账户用于 Paddle 提现 | 首笔收入前 | Paddle 提现方式为电汇或 Payoneer |

---

## 3. 里程碑

### M0 清理与骨架

**目标**：仓库只剩 2.0 需要的东西；新 workspace 能编译、能测试、能跑迁移。

| # | 任务 |
|---|---|
| M0-1 | 删除遗留（L7-9）：`code/server/`（Python）、`code/client/lib`、`code/client/scripts`、`code/client/templates/hooks`、`code/rust/dist/`、`code/rust/migration/`、`benchmarks/`、`code/eval/`、`deploy/` 下 Python 部署与探测脚本（`_deploy_*`、`_probe_*`、`_run_*`、`_setup_*`、`_smoke_*`、`_test_*`、`_write_and_probe.py`、`patch_ma3_io.ps1`、`run_*_wsl.sh`、`deploy.sh`（Python 版）、`common/` 中 Python 相关）、`deploy/rust/legacy-python-bridge.sh` |
| M0-2 | 删除 v1 文档（L7-10）：`docs/01-*` ~ `docs/09-*`；`docs/README*` 改为指向 `docs/v2/`；根 README 改写为 2.0 简介 |
| M0-3 | 建立 Cargo workspace：`crates/ma3-core`、`ma3-store`、`ma3-app`、`ma3-web`、`ma3`；v1 `code/rust/ma3` 暂留作参考（M1 切换后删除） |
| M0-4 | `ma3-store`：`sqlx migrate` 框架 + `ma3v2` schema 初版（[架构 §4.1](architecture.md#41-ddl-初稿)）；`sqlx` 离线模式（`.sqlx/` 入库）以便 CI 无库编译 |
| M0-5 | `ma3-core`：领域类型、`authorize()` 与完整权限矩阵测试、记录状态机、`Outcome` 等枚举、校验、密钥检测规则与样本测试 |
| M0-6 | CI：fmt / clippy / 单元测试 / Postgres 集成测试（`pgvector/pgvector` 服务容器）/ `sqlx prepare --check` |
| M0-7 | `ma3` 二进制骨架：配置加载与 `check-config`、`migrate`、`serve`（仅 `/healthz`、`/readyz`）、jobs worker 框架 |

**验收**：CI 全绿；`authorize()` 测试覆盖产品设计 §9 的每一格；`ma3 migrate` 在空库上建出完整 schema；仓库中不再有 Python 运行时代码。

### M1 知识核心 + MCP

**目标**：agent 可以完整跑通"查 → 做 → 写回 → 确认"；v1 数据可迁入；可以替换生产。

| # | 任务 |
|---|---|
| M1-1 | 账号：Authing 登录、首次登录建用户 + 个人空间（~~handle 设置~~，L3-13 已取消）；会话与 CSRF；`MA3_ADMIN_USER_IDS` |
| M1-2 | 凭证：API key（创建、可再次查看、收窄、过期、删除；`Authorization: Bearer`）；OAuth AS（PRM、AS metadata、CIMD / DCR、authorize + 同意页、token + refresh 轮换、revoke、已授权应用） |
| M1-3 | Embedder：DashScope 客户端（迁自 v1 `embedding.rs`）、`embed_record` 任务、`ma3 reembed` |
| M1-4 | 写入管线（[架构 §5](architecture.md#5-写入管线)）：校验、空间解析、幂等、密钥检测、配额、查重（0.85 / 0.80）、落库、pending + `publish_pending` 任务 |
| M1-5 | 检索（[架构 §7](architecture.md#7-检索)）：向量 / 关键词 / 标识符三通道、RRF、排序、声誉物化视图与刷新任务、`search_logs` 与 30 天清理 |
| M1-6 | Attestation（confirm / refute / clear + 历史事件）、flag 入库（处理界面在 M2）、`ma3_manage`（publish / edit / delete / share） |
| M1-7 | MCP 层：Streamable HTTP、协议版本协商、6 个工具 + outputSchema、instructions、错误模型、`tool_renamed` |
| M1-8 | 限流：`rate_counters`；rpm、Commons 每日读取、新账户写入上限 |
| M1-9 | 最小网页：登录、~~handle 设置~~（L3-13 已取消）、`/settings/keys`（含已授权应用）、`/connect`（Cursor / Claude Code / Codex / ChatGPT 配置）、`/r/{id}`（登录后全文，匿名摘要可放到 M2） |
| M1-10 | 薄 `SKILL.md`；ClawHub 插件改为 MCP 地址 + 薄 Skill |
| M1-11 | `ma3 migrate-v1`（[迁移规范](v1-migration.md)）+ `--verify-only` 核对报告 |
| M1-12 | 部署：新二进制接入现有蓝绿流程；`/metrics` 与告警规则更新 |

**验收**：

- 集成测试覆盖写入管线、检索、Attestation、OAuth、限流。
- MCP 契约快照建立；v1 工具名返回 `tool_renamed`。
- 在**生产快照恢复出的临时库**上完整跑通 `migrate-v1`，核对报告全部通过（迁移规范 §6）。
- 用 Cursor、Claude Code、Codex 各完成一次闭环：`ma3_search` → 采用 → `ma3_attest(confirm)` → `ma3_write`（含一次被查重拦截、一次 Commons 写入被密钥检测拦截）。
- 三个客户端是否读取 instructions 的实测结论记录在案（风险 R5）。

### 切换（Cutover 1）

按[迁移规范 §7](v1-migration.md#7-切换步骤) 执行。完成后：

- 通知 9 个用户：更新 MCP 配置（`Authorization: Bearer`，或改用 OAuth）、删除本地 v1 policy / Skill / 同步脚本、安装薄 Skill（L8-3）。
- 自用 1–2 周；收集检索质量问题（查询日志 + `/admin/search-lab` 雏形可先用 SQL）。
- 2 周后：删除 v1 表（`public` schema 中的 v1 表）与 v1 二进制、`code/rust/ma3`（L8-2）。

### M2 网页

| # | 任务 |
|---|---|
| M2-1 | `/home`（近期记录、待发布、收到的 Attestation、声誉、各凭证最后调用时间） |
| M2-2 | `/search`（同引擎）、`/r/{id}` 完整交互（发布 / 编辑 / 删除 / 分享 / 确认 / 反驳 / 举报）、`/me/records`（筛选 + 批量） |
| M2-3 | 匿名摘要页（服务端裁剪、schema.org、canonical）、`robots.txt`、`sitemap.xml`、Caddy 爬虫 UA 规则与匿名限速 |
| M2-4 | 举报处理：`/admin/flags`（Commons）；hidden 流程与作者可见原因 |
| M2-5 | `/admin`（运营指标）、`/admin/users`（封禁）、`/admin/search-lab`（explain、查询回放、标注评估集） |
| M2-6 | `abuse_scan` 任务 |
| M2-7 | 自托管：本地账号、`ma3 admin create`、`MA3_COMMONS_ENABLED=false` 时隐藏 Commons、Docker Compose |
| M2-8 | i18n（zh-CN / en-US）、`/settings/profile`（~~handle 修改限频~~，L3-13 后为显示名与公开 ID） |
| M2-9 | 检索评估基线：从查询日志标注首批评估集，记录 nDCG@5 / 命中率基线 |

**验收**：Playwright 冒烟通过；匿名访问 `/r/{id}` 的 HTML 中不含步骤 / 证据 / 适用条件 / 环境；禁止名单 UA 被 403；自托管 Compose 从零启动到 agent 写入成功。

### M3 组织 + 计费

前半段先完成 M3-1 ~ M3-3 并上线法律页与价格页，再提交 Paddle 审核（L8-9）。

| # | 任务 |
|---|---|
| M3-1 | 价格页 `/pricing`、`/terms`、`/privacy`、`/refund`（P2 文本） |
| M3-2 | 组织：创建（自动 14 天试用）、组织空间、成员、邀请链接、角色、移除；组织 owner 删除 / 下架；`/orgs/{slug}/flags` |
| M3-3 | 组织状态推导与只读执行（[架构 §9.1](architecture.md#91-组织状态推导ma3-corequota)）；配额（个人 5,000 条、组织每席位 20,000 条） |
| M3-4 | `PaymentProvider` + `PaddleProvider`：订阅结账（USD / CNY × 月 / 年）、微信预付（一次性 Transaction）、加席位补差价、customer portal |
| M3-5 | Webhook + `reconcile_payment` / `reconcile_all`；结账防重复；`seat_sync` |
| M3-6 | Mailer + 通知模板（试用、扣款失败、只读、90 天、预付到期、席位变化） |
| M3-7 | `/orgs/{slug}/billing`、`/orgs/{slug}/settings`（含导出）、个人空间导出 |
| M3-8 | 团队价值面板：`rollup_org_usage` + `/orgs/{slug}` 面板 |
| M3-9 | `/admin/orgs`：人工开通（合同 / 对公付款，L6-23；`billing_mode=manual`、席位、有效期）、计划覆盖 |

**验收**（Paddle sandbox）：

- 试用 → 银行卡订阅 → 加席位（折算）→ 扣款失败（PastDue 全功能 + 邮件）→ 取消 → 只读 → 恢复订阅。
- 支付宝订阅；超过 ¥1,600 时结账页给出提示。
- 微信月度预付 → 到期前提醒 → 宽限 7 天 → 只读；预付期内加席位补差价。
- 乱序与重复 webhook 不影响最终状态；重复点击结账不产生第二个订阅。
- 导出包含组织空间全部记录、关联与 Attestation（JSON）。

### M4 发布准备

| # | 任务 |
|---|---|
| M4-1 | 正式文档：`docs/` 按 2.0 重写（产品、架构、ADR 001–013、运维手册、自托管指南）；定稿后出英文版（L8-5） |
| M4-2 | 告警规则与值班手册；备份与恢复演练 |
| M4-3 | 检索评估回归纳入发布检查 |
| M4-4 | Skill / 插件市场上架（ClawHub 等）、`/connect` 各客户端实测 |
| M4-5 | 发布检查清单（安全、性能、计费、法律页、爬虫策略） |

**验收**：发布检查清单全部通过。

---

### M5 反馈闭环与持续优化（L2-9、L4-11、L4-12、L5-9、L5-10）

| # | 任务 |
|---|---|
| M5-1 | 迁移 0010：`search_logs.search_id`、`usage_events`、`feedback`、`metrics_daily` |
| M5-2 | `ma3_search` 返回 `search_id`；`ma3_get` / `ma3_attest` / `ma3_write` 接受可选 `search_id`，写 `usage_events`（显式或推断）；网页检索结果链接带 `sid`，记录页记 get |
| M5-3 | MCP 工具报错写 `usage_events(kind=tool_error)` |
| M5-4 | `ma3_send_feedback` 工具 + instructions 更新 + 契约快照 |
| M5-5 | 网页 `/feedback`、侧栏入口、检索页"没找到想要的？"；`/admin/feedback` 处理队列 + 状态变更邮件 |
| M5-6 | `rollup_metrics` 每日快照 + `/admin/insights`（指标、知识缺口、被反驳记录、工具报错、反馈概况） |
| M5-7 | `weekly_digest` 每周摘要邮件 |
| M5-8 | `ma3 eval`（nDCG@5、命中率、基线比较）；检索实验室"待标注"队列（来自知识缺口）与隐式信号提示 |
| M5-9 | 交错实验、留存分群细化（流量足够后） |

**验收**：一次检索 → get → confirm 的链路在 `usage_events` 中可见并计入有效命中率；agent 与网页都能提交反馈，管理员处理后提交人收到邮件；`/admin/insights` 指标与手工 SQL 核对一致；`ma3 eval` 在基线上可复现、退化时非零退出。

---

### M6 检索实验室（L4-13、L5-11）

设计与验收详见 [检索实验室设计](search-lab.md)。

| # | 任务 | 状态 |
|---|---|---|
| M6-1 | 权限内范围、筛选、空状态；共用检索管线的通道追踪与排除原因；预期记录检查；实验流量隔离 | 本地验收通过 |
| M6-2 | 评测样本、意图 / 分类 / 理由、未召回记录补标、明确负例、覆盖率；统一网页与 CLI 指标 | 本地验收通过 |
| M6-3 | 实验参数比较、版本化报告与不可比门禁、关键用例；反馈 / 知识缺口 → 样本 → 改动 → 验证闭环 | 本地验收通过 |

每批由 OpenCode 实施，独立 review 后进入下一批；最终运行 workspace 检查、迁移检查、真实网页及回归门禁验收。

---

## 4. 风险与应对

| # | 风险 | 影响 | 应对 |
|---|---|---|---|
| R1 | Paddle 审核不通过或周期长 | M3 计费上线延后 | 尽早上线法律页与价格页并提交；备选 Creem（个人可开户、支付宝提现，但支付宝不支持订阅） |
| R2 | 支付宝订阅单次 ¥1,600 上限 | 国内较大团队无法年付 | 结账页引导月付或银行卡；更大客户联系我们人工开通团队版（L6-23） |
| R3 | 无主体，不能开中国发票 | 国内企业客户流失 | 先服务接受国际发票的客户；需求出现时注册个体户 / 公司并接官方渠道（L8-8） |
| R4 | 邮件到达率（QQ / 163 等国内邮箱） | 欠费、试用通知收不到 | Mailer 为 trait；一期建议 Resend（接入简单），若国内到达率不佳切换阿里云邮件推送；关键状态同时在网页横幅展示 |
| R5 | Cursor、ChatGPT 等不读取 instructions | "先查再做"执行率下降 | 工具描述独立成立；M1 实测；必要时做可选的客户端插件（不进核心） |
| R6 | 查重阈值样本量小 | 误拦或漏拦 | 0.85 / 0.80 可配置；上线后用查询日志与 `duplicate_suspected` 记录持续校准 |
| R7 | 迁移出错 | 数据损坏 | v2 独立 schema、v1 表不动、快照演练、核对报告、2 周回滚窗口（L8-2） |
| R8 | 个人收入的税务处理 | 合规 | Paddle 代缴销售税 / VAT；个人所得税申报咨询会计 |
| R9 | 单机部署 | 可用性 | 蓝绿 + 每日备份 + 每月恢复演练；规模上来后再考虑主从 |
| R10 | agent 不传 `search_id` | 检索效果统计偏低 | 服务端按凭证 + 时间窗 + 结果包含关系推断（标记 `inferred`）；工具描述说明用途 |
| R11 | 反馈与查询中含隐私 / 密钥 | 泄露 | 反馈正文做密钥检测；共享知识缺口只列纯 Commons 查询并脱敏，排除混合 / 私有范围；私有空间只出聚合数字；`usage_events` 不存正文 |

---

## 5. 完成定义（每个任务）

- 代码通过 fmt / clippy / 测试；涉及 SQL 的有集成测试。
- 涉及权限的改动在 `authorize()` 矩阵测试中有对应用例。
- 涉及 MCP 契约的改动更新快照，并在 PR 描述中说明对 agent 的影响。
- 涉及排序 / 阈值的改动附检索评估结果。
- 用户可见的改动同步更新 `docs/v2/` 对应章节。

## 进度（2026-11-05）

| 阶段 | 状态 |
|---|---|
| M0 清理与骨架 | 完成 |
| M1 知识核心 + MCP | 完成；生产快照演练 12/12 通过 |
| 切换 1 | 完成：2026-11-04 23:54 UTC 切到 v2（维护窗口约 31 秒）；v1 表与二进制保留至 2026-11-18 用于回滚（`deploy/rust/cutover-v1-to-v2.sh rollback`） |
| 运维 | 生产改为 systemd 管理的蓝绿槽位 `ma3@<port>`（零停机部署 / 回滚） |
| L1-18 默认写入空间 | 完成并上线 |
| M3 组织 + 计费 | 完成：沙盒全流程验收通过（订阅 / 取消 / 只读 / 恢复 / 预付 / 加席位 / 席位同步 / 欠费 / 邮件）；2026-11-05 Paddle Live 认证通过并切换到 Live；邮件 Resend + ImprovMX 上线 |
| M2 网页 | M2-1 ~ M2-6、M2-8 完成并上线；剩余 M2-7 自托管验收、M2-9 检索评估基线（标注工具已就绪） |
| M4 发布准备 | 未开始 |
| M5 反馈闭环 | 第一、二阶段完成并上线（3ae727e）；交错实验待流量充足 |
| M6 检索实验室 | 三批完成，380 个测试及本地网页验收通过；未部署 |
