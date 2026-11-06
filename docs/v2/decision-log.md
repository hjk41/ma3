# ma3 2.0 决策日志

> 逐层讨论 2.0 设计时的已定结论。最终产品文档与架构文档以本日志为输入整理。
> 状态：L0–L8 全部已定（2026-11-04）。正式文档见同目录 README.md

## 依据：v1 生产数据快照（2026-11-04，只读统计）

| 维度 | 数据 |
|---|---|
| 记录 | 1010（active 978 / buffered 24 / draft 8），近 30 天新增 514 |
| 作者 | 2 人（931 / 79） |
| 库分布 | 个人库 813、社区库 197、团队库 0 |
| 用户 / key | 9 用户，6 key，近 30 天活跃 key 2 |
| Case | 835 个，其中 819 个单记录；最大 3 个为 eval 同题重复写入 |
| report_kind | new 913 / verify 91 / refute 7 / supplement 3 |
| 关联 | 200 条记录使用 based_on；relation 236（derived_from 213 / related 23） |
| 投票 | 266 票，2 名投票者 |
| 幂等键 | 253 次使用 |
| 工具调用（30 天） | ma3_context 931，ma3_case 1 |
| 组织 / 计费 | 1 个团队组织（2 成员、空库）；邀请 0；Stripe 事件 0；付费用户 0 |
| 零使用 | 本地账号、删除保护、library_grants、quota_overrides |

## L0 定位与边界（已定）

| # | 决策 |
|---|---|
| L0-1 | SaaS（ma3.io）为主；自托管为同一二进制的"单用户 / 单团队模式" |
| L0-2 | 当前无付费用户，但保留付费接口；L6 专门梳理付费流程 |
| L0-3 | 账号与付费参照 GitHub：个人开发者是主力贡献者（免费），团队 / 企业是付费主体（组织付费） |
| L0-4 | 不做维护者 agent、草稿审核流程 |
| L0-5 | 允许 break：MCP 工具名、客户端、policy 均可重新设计 |
| L0-6 | 只支持 PostgreSQL；移除 SQLite（测试也使用 Postgres） |

## L1 领域模型（部分已定）

| # | 决策 |
|---|---|
| L1-1 | 删除 Case。问题演进通过 Link（`derived_from` / `supersedes`）与 Attestation 表达 |
| L1-2 | verify / refute / 投票合并为 Attestation，挂在目标记录上，不再单独成条；迁移时现有 98 条 verify/refute 记录转为 Attestation，正文作为附注 |
| L1-3 | 记录状态收敛为 `pending` / `published` / `hidden`；删除 `draft`、`invalid`（并入 hidden）、`trashed`；作者删除即硬删除 |
| L1-4 | 缓冲期（pending）只对公共知识生效；私有库写入立即 published |
| L1-5 | `outcome` 改为枚举：`resolved` / `workaround` / `dead_end` / `info` |
| L1-6 | Record 强类型字段：title、summary、outcome、applicable_if、not_applicable_if、evidence、steps、tags、target、environment、extra；系统字段含 author、credential_id、client、status、publish_at、content_hash |
| L1-7 | Link 类型仅保留 `derived_from` / `supersedes`（删除 `related`） |
| L1-8 | 审计信息并入记录本身；删除 `confirmation` 字段与独立 `write_audit_log` 的重复存储 |
| L1-9 | 公共知识采用 Stack Overflow 模式：唯一公共知识池 **Commons**（原 lib_default）；用户 / 组织不能建公共库。私有知识采用 "SO for Teams" 模式 |
| L1-10 | 空间（Space）模型：Commons（任何登录用户可读写，写入先进缓冲期）+ 个人空间（每用户 1 个，自动创建，免费）+ 组织空间（每组织 1 个，成员读写，付费）。"Library" 不再作为用户概念 |
| L1-11 | 写入默认 `scope=private`；提供"分享到 Commons"动作：生成脱敏副本进入 Commons 缓冲期，`derived_from` 指回原记录 |
| L1-12 | 写入时服务端查重：与已有记录高度相似时返回候选，引导改为 Attestation |
| L1-13 | 最小声誉：声誉 = 记录获得他人正向 Attestation 的次数；用于排序中的作者权重与新账户门槛（更长缓冲期、每日写入上限）；不做积分 / 徽章 / 特权等级 |
| L1-14 | Attestation 增加 `flag`（隐私 / 违规举报，附理由），进入管理员处理队列（唯一人工队列）；处理结果为 `hidden` 或驳回 |
| L1-15 | 每个用户对每条记录只有一个有效裁决（confirm / refute），以最新一次为准，可撤销；按用户（principal）计，不按 key / OAuth 凭证计。带证据的 Attestation 可保留历史附注，但只计一票 |
| L1-16 | Commons 中作者对自己记录的 Attestation 只展示（"作者已复核"），不计入排序与声誉；私有空间中计入。依据：v1 投票 266/266、verify/refute 103/103 均为自评 |
| L1-17 | 已发布记录不可变；修正一律写新记录并以 `supersedes` 指向旧记录（pending 期内可编辑） |
| L1-18 | 私有写入的默认空间跟随凭证（2026-11-05）：优先级 显式 `space` > 凭证默认空间（API key 创建时 / OAuth 同意页选择；用户有组织时必选，默认选中组织）> 用户默认空间（加入组织时自动改为该组织并提示一次，可在设置改回）> 兜底（无组织→个人；多个组织且无默认→报错列出可选项）。写入返回与 `ma3_whoami` 显示目标 / 默认空间。v1 迁移来的 key 默认个人空间（保持原行为），新凭证默认组织。私有空间之间不提供移动。依据：v1 团队库 0 条、个人库 813 条；工作知识归属组织 |

## L2 Agent 契约（已定）

| # | 决策 |
|---|---|
| L2-1 | 契约只在服务端：客户端只需配置 MCP 地址 + 凭证；无本地状态文件、无同步脚本、无 manifest |
| L2-2 | 使用指引三层投递：① 工具描述（全部客户端）② MCP `InitializeResult.instructions`（约 500 token 策略）③ 可选的薄 Skill（不含契约细节，经插件市场 / ClawHub 分发） |
| L2-3 | 删除：5 个版本字段、每次调用的版本上报、升级标志、门禁 hook、Rust `ma3-client` 二进制、Python 同步脚本。服务端只保留 `contract_version`（经 `serverInfo.version` 返回） |
| L2-4 | 接入：交互式客户端首选 OAuth；无人值守用 API key；`/connect` 页面按客户端提供可复制配置 |
| L2-5 | 工具集 6 个：`ma3_search`、`ma3_get`、`ma3_write`（含 dry_run、links、idempotency_key、scope/space）、`ma3_attest`（confirm/refute/flag/clear）、`ma3_manage`（publish/edit/delete/share）、`ma3_whoami`（含诊断） |
| L2-6 | 写入查重为阻断式：疑似重复时拒绝并返回候选，需 `confirm_new: true` 才能强制新建 |
| L2-7 | v1 工具名直接切断；旧工具名返回明确的迁移错误信息（指向新工具与 `/connect`） |
| L2-8 | 保留 ADR-014：错误结构化、可自我纠正 |
| L2-9 | 反馈闭环的 agent 接口（2026-11-06）：`ma3_search` 返回 `search_id`；`ma3_get`、`ma3_attest`、`ma3_write` 接受可选 `search_id`，用于把后续动作关联到这次检索（没传时服务端按同一凭证 10 分钟内、结果包含该记录的最近一次检索推断）。新增第 7 个工具 `ma3_send_feedback`（检索没帮上忙 / 功能需求 / 问题报告），instructions 引导 agent 在 ma3 没帮上忙时调用。不复用 v1 名称 `ma3_feedback`：它保留为 `tool_renamed` 迁移提示（L2-7） |

## L3 身份与权限（已定）

| # | 决策 |
|---|---|
| L3-1 | 主体只有 User（人）。SaaS 登录继续使用 Authing（代码层通用 OIDC） |
| L3-2 | 自托管模式提供本地账号（用户名 + 密码），仅自托管启用；也可接 OIDC |
| L3-3 | 组织角色仅 owner / member；保留邀请链接；删除 seat_status、别名、外部协作者（library_grants）、maintainer 角色 |
| L3-4 | 权限为固定规则：Commons 登录用户可读写（缓冲期）、平台管理员下架；个人空间仅本人；组织空间成员读写、组织 owner 可下架 / 删除他人记录 |
| L3-5 | 凭证：OAuth token（交互式 MCP，等于用户全部权限）+ API key（归属用户，默认等于用户权限，可收窄为只读和 / 或部分空间，可设过期）。统一 `Authorization: Bearer`，不再支持 `X-API-Key` |
| L3-6 | API key 可在 portal 中再次查看（加密存储）；仅登录会话可查看，API key 本身不能读取其他 key；记录查看时间。暂不做组织级 key |
| L3-7 | 删除开发后门（`MA3_DEV_AUTH`）、env 配置的 key、bootstrap key；平台管理员继续使用 env 白名单 |
| L3-8 | ~~Handle 全局唯一、可修改（限频）~~ → 由 L3-13 取代；记录关联用户 id（不变） |
| L3-9 | Commons 网页"公开摘要、正文需登录"：匿名与搜索引擎只见标题 + 50 字摘要 + 标签 + 确认数；解法步骤、证据、适用条件、环境需登录。MCP 访问一律需认证 |
| L3-10 | 爬虫分类处理：放行搜索引擎与 AI 检索类爬虫（利于 SEO / GEO，仅能看到摘要页）；禁止 AI 训练类爬虫；匿名请求严格限速 |
| L3-11 | 防抓取：网页与 MCP 按账号限速；新账户每日读取上限 200 条（随声誉放开）；异常遍历检测；无导出接口、无公开 dump、单次检索条数有上限 |
| L3-12 | 内容许可方向：贡献者授予 ma3 对 Commons 内容的广泛使用权（含对外数据授权）；使用者限个人 / 团队使用，禁止未经授权的批量获取与模型训练。具体条款待法务审核 |
| L3-13 | 取消用户 handle（2026-11-05）：公开署名使用**显示名**（不唯一、可中文、随时可改）；每个用户另有不可变、不透明的**公开 ID**（`u_` + 12 位小写字符），用于区分重名（成员列表、管理后台、`ma3_whoami`）与导出文件名；内部用户 id（`user:authing:…`）不公开。显示名缺省取身份提供方的名字，没有时取公开 ID，绝不回落到邮箱或 subject；迁移时把已是邮箱或 subject 的显示名重置为公开 ID。空间 handle（`personal`、组织 slug）不受影响。迁移 0009 直接删除 `users.handle` / `handle_changed_at`（不考虑回滚到旧版本的兼容）。依据：ma3 没有 @提及与个人主页，handle 只带来注册摩擦、中文不友好、限频与抢注 / 冒名治理成本；参照 Stack Overflow（显示名 + 数字 id） |

## L4 检索与质量（已定）

v1 检索现状（Rust 实现审阅）：中文关键词检索基本失效（按空格切词 + LIKE）；向量检索每次全量载入内存暴力计算；verify/refute 未接入排序（`refuted` / `verified_override` 写死 false）；平台管理员检索覆盖所有私有库；PG 全文索引已建未用。生产 PG15 已安装 pgvector 0.8.4，pg_trgm 可用。

| # | 决策 |
|---|---|
| L4-1 | 检索全部在 Postgres：pgvector `vector(1024)` + HNSW（余弦）取候选；pg_trgm 关键词检索（兼容中文）+ 精确标识符加权；RRF 融合；保留相关度下限 |
| L4-2 | Embedding 继续使用 `qwen3.7-text-embedding-flash`（1024 维）；向量文本 = 标题 + 结论 + 适用 / 不适用条件 + 标签 + target + environment；异步 outbox 生成；每条记录单向量 + 模型标识，换模型时批量重算（精简 v1 多版本向量空间）；自托管可配 OpenAI 兼容接口，未配置则仅关键词检索 |
| L4-3 | 排序原则不变（相关度优先，正确性微调）；正确性来自 Attestation，按确认者声誉加权后计算 Wilson；Commons 排除作者自评；`supersedes` 下沉；refute 无一票否决；作者声誉仅在相关度相近时微调；`dead_end` 不降权但明确标注 |
| L4-4 | 相关度相近时，个人 / 组织私有空间的结果略微优先于 Commons |
| L4-5 | `ma3_search` 默认返回 5 条、上限 20 条；每条含来源空间、标题、摘要、outcome、确认 / 反驳数、替代 / 派生关联提示；默认过滤明显错误；explain 仅管理后台可见 |
| L4-6 | 写入查重：在写入目标范围内取向量 top-5；余弦 ≥ 0.85 阻断并返回候选（需 `confirm_new: true` 强制新建）；0.80–0.85 不阻断，仅在响应中附"相似记录"。不叠加标题三元组条件（跨语言重复的三元组相似度仅约 0.35）。依据见下方标定数据 |
| L4-7 | 平台管理员检索不覆盖私有空间；私有空间的 flag 由组织 owner 处理（个人空间无需举报流程） |
| L4-8 | 服务端统一执行密钥检测：写 Commons 时检测到密钥 / token / 私钥则拒绝并指出字段；写私有空间时自动脱敏；删除 `redaction_mode` 参数 |
| L4-9 | 记录全部 `ma3_search` 查询文本（含私有空间范围），保留 30 天，仅用于离线检索评估与调参，不外传 |
| L4-10 | 向量通道准入改为绝对 + 相对阈值（2026-11-05）：`cos ≥ max(0.45, 0.8 × 本次最高 cos)`，取代固定 0.35。依据：生产数据上指令前缀查询向量与完全无关记录的余弦普遍在 0.37–0.44（如"esp32掉电"相关 0.51，无关 0.37–0.41），0.35 使无关记录填满结果。关键词通道同样改为 `sim ≥ max(0.30, 0.75 × 本次最高 sim)`（短查询"esp32掉电"只有 8 个三元组，含 "esp" 的无关词就得 0.375，相关记录 0.625）；标识符通道不变；无结果时返回空列表与提示 |
| L4-11 | 使用事件（2026-11-06）：新增 `usage_events`，记录每次检索（search）及其后的 get / confirm / refute / write 与 MCP 工具报错，只存 id、类型、名次与错误码，不存任何正文或查询文本；保留 400 天（用于留存与趋势）。`search_logs` 查询文本仍 30 天删除（L4-9）。由此得到隐式相关度信号：get = 点击，confirm = 强正，refute = 负，"空结果后 write" = 补上的知识缺口 |
| L4-12 | 检索评估门禁（2026-11-06）：`ma3 eval` 在 `search_judgments` 评测集上计算 nDCG@5 与命中率，输出 JSON，可与基线比较（下降超过 0.02 时非零退出）；排序、阈值、嵌入模型改动上线前必须跑（取代 7.4 中"CI 外人工检查"的表述）。评测集从空结果 / 低效查询中持续补充，人工标注为准，隐式信号只作提示 |
| L4-13 | 检索实验室补齐诊断与回归：追踪权限内各召回通道和排除原因，支持预期记录检查；共享评测只含 Commons 查询和已发布 Commons 记录，允许补标漏召回及预期无匹配样本，未标注单独显示。网页 / CLI 共用指标与门禁，报告保存输入版本指纹；空集、失败和不可比基线不能通过。私有诊断不进入共享样本，实验不计入真实使用指标。详见 [检索实验室设计](search-lab.md) |

### 查重阈值标定（2026-11-04，生产 1003 条向量，同库内两两余弦）

| 样本 | ≥0.98 | 0.94–0.98 | 0.90–0.94 | 0.85–0.90 | 0.80–0.85 |
|---|---|---|---|---|---|
| 全部（含 07-08 eval 批次） | 4873 对（全部为同标题） | 5 | 48 | 153 | 43 |
| 排除 eval 批次（807 条真实记录） | 1 | 0 | 0 | 2 | 8 |

- eval 批次中同一问题的不同表述（含中英跨语言）落在 0.85–0.97，均为真重复；跨语言重复对余弦约 0.88、标题三元组约 0.35
- 真实记录中 ≥0.85 的 2 对经人工查看均为同一事件 / 同一问题的重复写入，未见误报
- verify/refute 记录与其目标记录的余弦中位数 0.655（p90 0.76），说明验证记录描述的是新环境，不会被查重误拦

## L5 人类界面（已定）

| # | 决策 |
|---|---|
| L5-1 | 匿名页面：`/`（产品介绍 + 连接入口）、`/r/{id}`（Commons 摘要页，登录后全文）、`/connect`（按客户端接入指引，登录后可直接生成 key）、`/pricing`、`sitemap.xml` / `robots.txt`（仅 Commons 摘要页） |
| L5-2 | 登录用户：`/home`（近期记录、缓冲期待处理、收到的 Attestation、声誉、每个凭证最后一次 MCP 调用时间）、`/search`（网页搜索，范围 Commons + 我的空间，与 `ma3_search` 同引擎）、`/r/{id}`（详情与操作：发布 / 编辑（缓冲期）/ 删除 / 分享到 Commons / 确认 / 反驳 / 举报）、`/me/records`（筛选 + 批量）、`/settings/keys`（key 管理 + 已授权 OAuth 应用）、`/settings/profile` |
| L5-3 | 组织：`/orgs/new`、`/orgs/{slug}`（组织空间记录与搜索 + 团队价值面板）、`/orgs/{slug}/members`、`/orgs/{slug}/flags`、`/orgs/{slug}/billing`、`/orgs/{slug}/settings` |
| L5-4 | 平台管理员（替代 Observatory）：`/admin`（运营指标）、`/admin/flags`（Commons 举报队列）、`/admin/users`、`/admin/orgs`、`/admin/search-lab`（explain、查询回放、检索评估） |
| L5-5 | 删除：库授权 / 存储 / 库设置页、投票列表页、独立显示名设置页（~~注册时填 handle~~，L3-13 后注册不再有额外步骤）、本地用户管理页、自托管网页安装向导 |
| L5-6 | 团队价值面板：在查询日志中同时记录每次返回的记录 id；agent 引用（based_on / attest）时计数；统计"团队经验被复用次数"等 |
| L5-7 | 前端继续服务端渲染 + 少量 JS（htmx 类），不做 SPA；界面语言保留中文 + 英文 |
| L5-8 | 自托管首次安装改为命令行 `ma3 admin create` 创建首个管理员 |
| L5-9 | 用户反馈（2026-11-06）：网页侧栏"反馈"入口与 `/feedback`（提交 + 我的反馈及状态），检索结果页"没找到想要的？"带上查询；`/admin/feedback` 处理队列，状态 新建 → 计划中 → 已完成 / 不做，可附回复；状态变为 已完成 / 不做 时邮件通知提交人（有已验证邮箱时），网页"我的反馈"同步可见。反馈正文按 Commons 规则做密钥检测（命中则拒绝），每人每天最多 20 条 |
| L5-10 | 运营洞察与复盘（2026-11-06）：`/admin/insights` 展示产品 §13 指标（每日快照 `metrics_daily`，查询日志删除后趋势仍在）、知识缺口（空结果 / 低效查询）、被反驳最多的 Commons 记录、工具报错排行、反馈概况；每周一自动给平台管理员发摘要邮件；运营方每周复盘一次（产品 §13.3）。私有空间只出现聚合数字，知识缺口只列含 Commons 范围的查询，显示前做密钥脱敏（L4-7） |
| L5-11 | 实验室增加 Commons / 自己的个人空间 / 可读组织 / 全部范围；不因管理员身份授予其他私有空间访问权（澄清 L4-7）。范围明确、空状态本地化、候选过程与预期记录诊断、样本维护、方案比较、验证报告和问题闭环分三批完成。共享队列不自动采集私有 / 混合范围原始查询，收紧 L5-10 的知识缺口展示边界。详见 [检索实验室设计](search-lab.md) |

## L6 配额与计费（已定）

### v1 付费链路审阅结论

v1 付费链路从未跑通（生产 Stripe 事件 0），且设计上不符合"组织付费"。主要问题：仅 Stripe（card/link），国内无法付款与开票；读取用量按 key 所属个人账户计，团队成员用组织空间仍扣个人额度；组织 owner 无 Billing Portal；升级无"已有订阅"校验，可重复扣费；webhook 依赖事件顺序，乱序时事件被吞；未处理 `customer.subscription.updated`；`past_due` 首日即禁写；欠费通知仅写日志、无邮件能力；Checkout 数量固定 1，无法加购席位；`team_stub` 永久免费；配额文档按条数、代码按字节，不一致；降级后成员与超额数据处理未定义；付费状态三处来源不一致。结论：2.0 重写计费，不修补。

| # | 决策 |
|---|---|
| L6-1 | 市场：国内 + 海外都做。一期先实现一个渠道，`PaymentProvider` 接口按两者设计（国内：人民币、微信 / 支付宝、发票；海外：美元、Stripe）。~~Enterprise 走人工开通~~ → 由 L6-23 取代：合同 / 对公付款客户以团队版人工开通（合同 + 有效期，对公转账 + 发票） |
| L6-2 | 计划：Free（个人：个人空间 + Commons）/ Team（组织，按席位，月付 / 年付）/ ~~Enterprise（人工开通）~~（由 L6-23 取代：对外只提供 Free 与 Team）。去掉 Pro |
| L6-3 | 读取不按量计费，只做防滥用限制（速率 + 新账户每日上限）。配额维度仅保留：席位、存储条数、请求速率；删除库数量、key 数量、只读授权、月读取单位等维度 |
| L6-4 | 用量按空间归属：读写组织空间计组织，Commons 与个人空间计个人 |
| L6-5 | Team 14 天全功能试用，到期未付费组织空间只读；删除 `team_stub` |
| L6-6 | 订阅状态以支付渠道为准：本地单表 `subscriptions`；任何 webhook 到达后主动拉取渠道最新状态并整体覆盖（与事件顺序无关、可重复处理）；发起结账前校验已有有效订阅；删除 env 白名单 / `principals.plan_code` / `billing_accounts` 投影 |
| L6-7 | 席位 = 成员数，按渠道能力同步（自动续费渠道：成员变动自动同步数量并按天折算；预付费渠道：购买席位数，超出时提示加购）；未使用邀请不占席位 |
| L6-8 | 欠费逐级收紧、绝不自动删数据：past_due 期间全功能 + 横幅 + 邮件 → 渠道最终放弃后组织空间只读 → 90 天提醒，数据保留，恢复付费即恢复写入 |
| L6-9 | 私有空间（个人 / 组织）允许 owner 导出；Commons 不提供导出 |
| L6-10 | 接入邮件服务，用于计费与账号通知（欠费、试用到期、席位变化、收据） |
| L6-11 | 不设免费小团队档。小团队使用 Commons 或共享一个个人账号；用户协议不禁止小团队共享个人账号 |
| L6-12 | 统一定价，不做早鸟、开源 / 教育减免、贡献者折扣等特殊方案 |
| L6-13 | ~~一期国内（微信 / 支付宝，预付费）与海外（Stripe 订阅）两个渠道都接入~~ → 由 L8-7 取代：一期只接 Paddle（MoR）一家，同时覆盖国内与海外 |
| L6-14 | 价格：Team 海外 $9 / 席位 / 月（年付）、$12（月付）；国内 ¥39（年付）、¥49（月付）；最少 2 席。~~Enterprise 起价 $25 / 席位 / 月或 ¥2 万 / 年，最少 20 席，年合同~~ → 由 L6-22、L6-23 取代。参照：SO Internal Basic $6.50–7.70、Business $13.50–15.40；GitHub Team $4；Copilot Business $19 |
| L6-15 | 配额：Free 个人空间 5,000 条；Team 组织空间每席位 20,000 条（池化）；单条记录大小上限（如 16 KB）；速率 Free 60 次 / 分钟 / 账号，Team 300 次 / 分钟 / 账号（组织空间）；Team 试用 14 天免绑卡，~~Enterprise PoC 30 天~~（由 L6-23 取代） |
| L6-16 | 只读组织仍允许删除（作者）与下架（owner）：泄露密钥或个人数据的处置不等付款。只读阻止的是写入、编辑、发布、分享、确认与新增成员（2026-11-05） |
| L6-17 | Paddle 订阅与组织的绑定只认服务端创建的订单（`payment_orders`）及已有映射；`custom_data.org_id` 只作一致性校验。依据：Paddle 客户端 token 公开，任何人都能伪造 `customData` 发起结账（2026-11-05） |
| L6-18 | 退款政策（2026-11-05 确认，保持条件式）：首次订阅 14 天内全额退款；续费 14 天内且续费后未写入可退；微信预付 14 天内未使用可退；由 Paddle 原路退回 |
| L6-19 | 运营方与适用法律（2026-11-05）：未注册实体，以个人身份经营——运营方 Chuntao Hong（洪春涛），个人，中国大陆；Paddle 按个人卖家认证，网站法律页、Paddle 账户与身份证件须为同一人。适用中华人民共和国法律（不含港澳台），协商不成提交运营方住所地有管辖权的人民法院；不影响用户所在地强制性消费者权益。联系邮箱 support@ma3.io（ImprovMX 转发，含 catch-all）。日后注册实体再更换运营方 |
| L6-20 | 邮件（2026-11-05，取代风险 R4 的待定状态）：收信用 ImprovMX 免费转发（MX mx1/mx2.improvmx.com，根域 SPF `include:spf.improvmx.com`；`support@` 与 catch-all → 运营者 Gmail）；发信用 Resend（区域 ap-northeast-1，DKIM `resend._domainkey`，退信子域 `send`），发件人 `ma3 <noreply@ma3.io>`；生产只持有仅限 ma3.io 的发送权限 key。DNS 在 GoDaddy |
| L6-21 | Paddle Live 上线（2026-11-05）：个人卖家认证通过，ma3.io 域名 Checkout approved；Live 目录（ma3 Team + 6 个价格）、webhook（17 类事件）、client token、默认付款链接 `https://ma3.io/pay` 已配置，生产 `MA3_PADDLE_ENV=live`。沙盒 key 仅留在运营者本机用于测试。支付宝需另行向 Paddle 申请开通 |
| L6-22 | ~~Enterprise 不公开价格，价格页只写"定制报价 / Custom pricing"并引导联系我们，按组织需求报价（年合同、最少 20 席不变）。依据：Enterprise 目前相对 Team 只多出自定义配额、PoC、年合同与人工开通，没有 SSO / 审计日志 / SLA 等差异化功能，公开的 $25 / 席位 / 月会让客户直接比价后改买 Team；待差异化功能上线后再考虑公开价格（2026-11-05）~~ → 由 L6-23 取代 |
| L6-23 | 对外只提供两档：Free（个人）与 Team（组织）；价格页不再有 Enterprise。需要年度合同、对公转账、更大规模或超过支付宝单次扣款上限的组织，联系我们后由平台管理员以"人工开通"（`billing_mode=manual`）为团队版开通，配额与 Team 相同。后端暂保留 `subscriptions.plan = 'enterprise'` 作为人工计费的内部取值，界面显示为"团队版（人工开通）"，避免数据迁移。依据：Enterprise 与 Team 配额相同、没有差异化功能，单独成档只会造成比价困惑；等 SSO / 审计日志 / SLA 等功能上线后再考虑恢复（2026-11-05） |

## L7 工程架构（已定）

v1 现状：单 crate 约 2.7 万行，路由 / 业务 / SQL / HTML 混写；sqlx `Any` 驱动运行时拼 SQL、无编译期检查；schema 靠启动时 `CREATE IF NOT EXISTS` + `ADD COLUMN`，无迁移版本；MCP 与网页各自做权限检查；HTML 以 `format!` 拼接。

| # | 决策 |
|---|---|
| L7-1 | 继续使用 Rust，单二进制 |
| L7-2 | Cargo workspace 5 个 crate：`ma3-core`（领域 + 权限策略 `authorize()` + 排序，零 IO）/ `ma3-store`（Postgres，sqlx 编译期检查 + 版本化迁移）/ `ma3-app`（用例服务，MCP 与网页共用；Embedder / PaymentProvider / Mailer / Idp 为 trait）/ `ma3-web`（MCP、网页 askama + htmx、OAuth AS、支付 webhook）/ `ma3`（二进制：配置、路由、后台任务、CLI） |
| L7-3 | 所有读写经 `authorize()` 唯一入口；接口层不写 SQL，存储层不写业务规则 |
| L7-4 | 按 L1–L6 重新设计 v2 schema（`sqlx migrate`）；提供一次性 `ma3 migrate-v1` 迁移 v1 数据（记录强类型化、verify/refute 与投票转 Attestation、based_on 转 Link、丢弃 Case、复用同模型向量） |
| L7-5 | 后台任务统一使用 Postgres `jobs` 表（`FOR UPDATE SKIP LOCKED` + 租约），不引入 Redis / 消息队列 |
| L7-6 | 对外入口仅：MCP、网页、OAuth、支付 webhook；2.0 不提供公开 REST API |
| L7-7 | 部署：SaaS 维持香港单机 + Postgres（pgvector）+ Caddy 蓝绿；自托管仅提供 Docker Compose（ma3 + postgres-pgvector），`MA3_MODE=selfhost`；可观测性：结构化日志、内部 `/metrics`、`/healthz` + `/readyz`、关键告警 |
| L7-8 | 测试：core 单元测试；真实 Postgres 集成测试；MCP 工具 schema 快照契约测试；基于查询日志的检索评估回归；少量 Playwright 冒烟 |
| L7-9 | 仓库清理：删除 Python 服务端、Python / shell 客户端与门禁、Python 部署与探测脚本、`benchmarks/`、Rust 迁移证据 JSON、客户端二进制 dist、`code/eval`（2.0 稳定后另做精简版 agent 行为评测）；Skill 仅保留薄 `SKILL.md`；ClawHub 插件改为指向 MCP + 薄 Skill |
| L7-10 | v1 文档直接删除（git 历史保留），`docs/` 按 2.0 重写，ADR 重新编号 |

## L8 迁移与实施（已定）

v1 数据边界情况（2026-11-04 只读检查）：个人库 buffered 23 / draft 8，Commons buffered 1；verify/refute 记录 99 条，其中 44 条被其他记录 based_on 引用、33 条被投票；无悬空关联、无跨库 verify；outcome 自由文本 20+ 种；单条大小 p50 3 KB / p99 7 KB / 最大 14.8 KB。

| # | 决策 |
|---|---|
| L8-1 | 迁移规则：个人库 buffered / draft → published；Commons buffered → pending（保留 publish_at）；未被引用的 verify/refute（55）→ 目标记录上的 Attestation（正文为附注）；被引用的 verify/refute（44）→ 保留为普通记录 + `derived_from` 指向目标 + 目标上生成 Attestation；投票 → Attestation（自评按 L1-16）；保留 derived_from、丢弃 related 与 Case；outcome 按映射表转枚举（原值存 `extra.outcome_v1`）；向量复用，迁移后按新向量文本异步重算 |
| L8-2 | 切换：v2 表位于同库独立 schema `ma3v2`，v1 表不动；一次性切换（冻结写入 → 备份 → `migrate-v1` → 自动核对 → 蓝绿切换 → 通知用户）；先在生产快照上完整演练；保留 v1 二进制与表 2 周用于回滚 |
| L8-3 | 客户端切换：旧工具名返回迁移错误；通知全部用户将本地 v1 policy / Skill 替换为新的薄 Skill |
| L8-4 | 里程碑：M0 清理与骨架 → M1 知识核心 + MCP（含最小网页与 `migrate-v1`）→ 切换并自用 → M2 网页 → M3 组织 + 计费 → M4 发布准备 |
| L8-5 | 交付文档（中文，定稿后再出英文）：产品设计文档、架构设计文档、实施计划、v1 迁移规范；决策日志作为附录 |
| L8-6 | 现状：无公司主体、无大陆 ICP 备案 |
| L8-7 | 收款：一期只接 **Paddle**（Merchant of Record，个人可开户，无需主体与备案，托管结账页）。海外：银行卡 / Apple Pay / Google Pay 订阅（美元价）；国内：支付宝订阅（人民币价，单次续费上限 ¥1,600）；微信支付以一次性预付形式按月或按年购买（Paddle 微信支付不支持订阅、仅桌面端）。`PaymentProvider` 接口保留，后续可接 Creem 或"个体户 + 官方渠道" |
| L8-8 | 人工开通（原 Enterprise，见 L6-23）客户暂不承诺开具中国发票；出现国内企业开票需求时再注册个体户 / 公司 |
| L8-9 | Paddle 审核要求网站已上线价格页、用户协议、隐私政策、退款政策：这些页面从 M4 提前到 M3，作为接入 Paddle 的前置条件 |
| L8-10 | v1 API key（sha256 哈希 + 可解密密文，共 6 个）迁移到 v2 并继续可用；权限折叠为"等于用户权限"。用户只需把请求头改为 `Authorization: Bearer` 并替换本地 Skill |
