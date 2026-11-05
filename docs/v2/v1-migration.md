# ma3 v1 → v2 迁移规范

> 状态：定稿草案（2026-11-04）
> 依据：[决策日志](decision-log.md) L8-1、L8-2、L8-3、L8-10 · [架构设计 §4](architecture.md#4-数据模型)
> 执行工具：`ma3 migrate-v1`（M1-11）

---

## 1. 范围与原则

- 源：生产 Postgres 中 v1 的表（`public` schema）。目标：同库 `ma3v2` schema（L8-2）。
- **v1 表只读，不修改、不删除**；回滚即切回 v1 二进制。
- 迁移可重复执行：`migrate-v1` 先清空 `ma3v2` 中的业务表再全量导入（仅在切换前允许；切换后该命令拒绝运行，除非 `--force-rebuild`）。
- 所有 id 尽量沿用 v1（记录 `vk_…`、用户 `user:…`），保证外部引用（用户笔记、agent 记忆中的 id）继续有效。

## 2. v1 数据快照（2026-11-04，只读统计）

| 项 | 数量 |
|---|---|
| 记录 | 1,011（active 979 / buffered 24 / draft 8） |
| 其中 verify / refute | 99（verify 92 / refute 7）；被其他记录 based_on 引用 44，未被引用 55 |
| 关联 `record_relations` | 236（derived_from 213 / related 23） |
| 投票 `record_feedback` | 266（全部为作者自评） |
| 用户 | 9；显示名唯一 |
| 库 | 11（community 1 / personal 9 / custom 1，custom 库属于团队组织 houdu，0 条记录） |
| 团队组织 | 1（houdu，成员 admin + member） |
| API key | 6（有效 5）；`key_hash` 为 sha256 hex，均有可解密密文 |
| 向量 | `record_embeddings_versioned`，模型 `qwen3.7-text-embedding-flash`，1024 维 |
| `problem` 长度 | 14 条超过 300 字符（最长 687） |
| `result_summary` 长度 | 最长 3,112 字符（均 ≤4,000） |
| `outcome` | 249 种自由文本，其中 71 条超过 60 字符（被当作句子使用） |
| payload 键 | actions, applicable_if, based_on_record_ids, case_id, confirmation, environment, evidence, goal, library_id, not_applicable_if, observations, outcome, problem, relation_type, report_kind, result_summary, tags, target, target_component, target_product, target_record_id, task_type, versions |

正式迁移时以当时数据为准；本表用于核对数量级。

## 3. 映射规则

### 3.1 用户与身份

| v1 | v2 |
|---|---|
| `principals`（kind=user） | `users`：`id` 沿用；`display_name` 沿用 |
| `principals.sso_user` | `identities(provider='authing', subject=sso_user)` |
| `local_accounts` | `identities(provider='local')` + `local_passwords`（生产为 0 行） |
| handle | `display_name` 小写后若匹配 `^[a-z0-9][a-z0-9_-]{1,38}$` 则直接使用；否则（如中文名）生成 `u-<6 位 hex>`，首次登录提示修改（L3-8 允许修改）。**L3-13 后**：不再生成 handle，改为生成公开 ID `u_…`，`handle` 列已在迁移 0009 删除 |

### 3.2 空间与组织

| v1 | v2 |
|---|---|
| `lib_default` | `spaces(id='commons', kind='commons')` |
| `kind='personal'` 的库 | `spaces(kind='personal', owner_user_id=owner_principal_id)`；`id` 生成新值，并记录 `library_id → space_id` 映射 |
| 团队组织（`organizations.kind='team'`） | `orgs`：`slug` 由名称生成（冲突加后缀），`created_by = owner_principal_id`，`trial_ends_at = 切换时间 + 14 天`（L6-5） |
| 团队组织的库（`kind='custom'`） | 该组织的 `spaces(kind='org')`；同一组织多个库时合并到一个组织空间（L1-10），生产只有 1 个 |
| `org_members` | `role`：admin → owner，member → member；`seat_status != 'active'` 的行丢弃 |
| `org_default`、个人组织（kind=personal） | 丢弃 |
| `org_invites`、`library_grants` | 丢弃（生产均为 0 行） |

### 3.3 记录

| v2 字段 | 来源 |
|---|---|
| `id` | `records.id` |
| `space_id` | `library_id` 经映射 |
| `author_id` | `created_by` |
| `credential_id` | `write_audit_log.api_key_id`（按 record_id 关联，取最早一条） |
| `client` | NULL |
| `title` | `problem`；超过 300 字符时截取到 300 字符内最后一个句末标点（无则硬截断并加 `…`），原文存 `extra.problem_v1` |
| `summary` | `result_summary` |
| `outcome` | 按 §3.4 映射，原值存 `extra.outcome_v1` |
| `applicable_if` / `not_applicable_if` / `tags` | payload 同名字段 |
| `steps` | payload `actions[]`：`{action, detail: rationale ∥ note, ref}` |
| `evidence` | payload `evidence[]` 原样（字段兼容） |
| `target_product` / `target_component` | payload `target.product/component`，缺省时取 `target_product` / `target_component` |
| `environment` | payload `environment`；payload `versions` 并入 `environment.versions` |
| `extra` | `goal`、`task_type`、`observations`、`problem_v1`、`outcome_v1`、`v1_case_id`、`v1_report_kind` |
| `status` / 时间 | 见下表 |
| `embedding` | `record_embeddings_versioned` 中同模型、同维度的向量（小端 f32 → `vector(1024)`）；`embedding_hash = NULL`（视为过期，见 §5） |
| `search_text`、`content_hash`、`size_bytes` | 按 v2 规则计算（[架构 §7.1](architecture.md#71-向量与文本)）；`size_bytes` 超过 16 KB 的不拒绝，记入核对报告 |

| v1 状态 + 位置 | v2 状态 | 时间字段 |
|---|---|---|
| active（任意库） | published | `published_at = created_at` |
| buffered，个人库（23） | published | `published_at = created_at`（L1-4：私有空间无缓冲期） |
| draft，个人库（8） | published | `published_at = created_at` |
| buffered，Commons（1） | pending | `publish_at` 沿用；入队 `publish_pending` |
| invalid / trashed | 不迁移（生产为 0） | — |

丢弃的 payload 键：`case_id`（存入 `extra.v1_case_id`）、`library_id`、`confirmation`、`relation_type`、`based_on_record_ids`（转为 Link，§3.5）、`target_record_id`（用于 §3.6）、`report_kind`（存入 `extra.v1_report_kind`）、`problem` / `outcome` / `result_summary`（与列重复）。

### 3.4 outcome 映射

按顺序匹配（不区分大小写，取第一条命中）：

| 顺序 | 正则 | v2 |
|---|---|---|
| 1 | `fail\|block\|not_impl\|dead\|abandon\|reject\|unsupported\|cannot\|impossible` | `dead_end` |
| 2 | `partial\|workaround\|mitigat\|limit\|pending\|caveat` | `workaround` |
| 3 | `resolv\|success\|fix\|verif\|repair\|configur\|complet\|deploy\|restor\|migrat\|install\|working\|done\|pass` | `resolved` |
| 4 | 其他 | `info` |

快照上的分布：resolved 809 / info 103 / workaround 62 / dead_end 37。原值保留在 `extra.outcome_v1`，网页详情页可展示。

### 3.5 关联

| v1 | v2 |
|---|---|
| `relation_type='derived_from'`，两端都迁移为记录 | `record_links(kind='derived_from')` |
| `relation_type='related'`（23） | 丢弃（L1-7） |
| 源记录是"未被引用的 verify / refute"（转为 Attestation，§3.6） | 丢弃（快照上 39 条） |
| `source_deleted=1` | 丢弃 |

### 3.6 verify / refute 记录

设 `v` 为 `report_kind ∈ {verify, refute}` 的记录，`t = v.target_record_id`。

| 情况 | 处理 |
|---|---|
| `v` **未被**任何记录 based_on 引用（快照 55） | 不迁移为记录；在 `t` 上生成 Attestation：`user = v.created_by`，`verdict = confirm/refute`，`note = v.result_summary`（若 `v.problem` 与 `t.problem` 不同，前置 `v.problem`），`environment = v.payload.environment`，`evidence = v.payload.evidence`，`created_at = v.created_at` |
| `v` **被**引用（快照 44） | 按 §3.3 迁移为普通记录（保留 id）；补 `record_links(v → t, 'derived_from')`（快照上 29 条已有，需补 15 条）；同时在 `t` 上生成 Attestation（同上） |
| `t` 不存在或不可迁移 | 当作普通记录迁移，不生成 Attestation（快照为 0） |

同一用户对同一 `t` 有多条 verify / refute：按 `created_at` 取最新的 verdict，note 取最新一条，其余写入 `attestation_events`。

### 3.7 投票

| v1 | v2 |
|---|---|
| `record_feedback(vote=1)` | `attestations(verdict='confirm')` |
| `record_feedback(vote=-1)` | `attestations(verdict='refute')` |
| 投在"未被引用的 verify / refute 记录"上的票（快照 12） | 丢弃（目标不再是记录） |
| 与 §3.6 同一 `(user, record)` 冲突（快照 45 对） | 合并为一行：verdict 取时间较新者（投票 `updated_at` vs verify `created_at`），note / environment / evidence 取 verify 的 |

每个来源项各写一条 `attestation_events`。自评照常写入；排序时按 L1-16 处理。

### 3.8 凭证

| v1 | v2 |
|---|---|
| `api_keys`（`revoked_at IS NULL`，5 个） | `api_keys`：`secret_hash = key_hash`（同为 sha256 hex，原 key 继续可用）；用 v1 `MA3_API_KEY_ENCRYPTION_SECRET`（Fernet）解密 `key_ciphertext`，再用 v2 `MA3_SECRET_KEY` AES-GCM 加密写入 `secret_ciphertext`；`prefix = key_prefix`；`name = label`；`expires_at` 沿用；`read_only=false`、`space_ids=NULL`（等于用户全部权限）（L8-10） |
| 已吊销的 key、`api_key_grants` | 丢弃 |
| `mcp_oauth_tokens`、`mcp_oauth_auth_codes`、`portal_sessions` | 丢弃（用户重新登录 / 授权） |

### 3.9 不迁移

`cases`、`write_audit_log`（只取 credential_id）、`record_deletions`、`report_idempotency`、`record_search_index`、`record_embeddings`（旧表）、`embedding_*` 迁移表、`plans`、`billing_*`、`quota_overrides`、`usage_*`、`account_rate_*`、`metrics_counters`、`instance_settings`。

## 4. 迁移顺序

```text
1. users / identities（含 handle 生成）
2. orgs / org_members
3. spaces（commons、personal、org）+ library_id→space_id 映射
4. 识别 verify/refute 集合：referenced / unreferenced
5. records（排除 unreferenced verify/refute）+ embedding
6. record_links（§3.5 + §3.6 补边）
7. attestations + attestation_events（§3.6 + §3.7 合并）
8. api_keys（解密 → 重新加密）
9. jobs：Commons pending 记录的 publish_pending；全部记录的 embed_record（向量文本更新）
10. REFRESH MATERIALIZED VIEW user_reputation
11. 生成核对报告
```

步骤 1–8 在一个事务内执行；失败整体回滚。

## 5. 向量处理

- 迁移时直接复用 v1 向量（同模型同维度），保证切换后检索立即可用。
- v2 的向量文本包含更多字段（[架构 §7.1](architecture.md#71-向量与文本)），因此迁移后对全部记录入队 `embed_record`，后台逐步替换；`embedding_hash` 写入后即视为最新。
- 约 1,000 条记录、在线接口即可完成；无需 Batch。

## 6. 核对清单（`migrate-v1 --verify-only` 自动输出）

| # | 检查 | 期望 |
|---|---|---|
| V1 | 用户数 | = v1 user principal 数 |
| V2 | 每个用户恰有 1 个个人空间；Commons 恰 1 个；组织空间数 = 迁移的团队组织数 | 全部满足 |
| V3 | 记录数 | = v1 记录（active+buffered+draft）− 未被引用的 verify/refute（快照约 1,011 − 55 = 956） |
| V4 | 状态分布 | pending = v1 Commons buffered 数；其余 published；hidden = 0 |
| V5 | 每条记录有 embedding | 100% |
| V6 | Link | 每条 `source_id` 存在；`target_id` 均存在（迁移时无悬空）；数量 = 保留的 derived_from + 补边数（报告给出明细） |
| V7 | Attestation | 每条 `record_id` 存在；数量 = 投票保留数 + verify/refute 的 (user,target) 对数 − 冲突对数（快照约 254 + 91 − 45 = 300） |
| V8 | outcome | 只含 4 个枚举值；每条有 `extra.outcome_v1` |
| V9 | 抽样比对 | 随机 30 条：title / summary / 条件 / 标签 / 步骤 / 证据与 v1 逐字段一致（截断的 title 有 `extra.problem_v1`） |
| V10 | API key | 5 个 key 均可用 `Authorization: Bearer` 调用 `ma3_whoami` 成功（演练环境用测试副本验证哈希与解密，不调用生产） |
| V11 | 检索冒烟 | 随机 20 条记录，以其 title 为查询，作者身份检索，目标记录出现在 top-3 的比例 ≥ 90% |
| V12 | 超限记录 | 列出 `size_bytes > 16384` 的记录（期望 0） |

任一项不满足即中止切换。

## 7. 切换步骤

### 7.1 演练（切换前，至少一次）

1. 生产 `pg_dump` → 恢复到临时库 `ma3_rehearsal`。
2. 在临时库上 `ma3 migrate` + `ma3 migrate-v1`，执行 `--verify-only`，全部通过。
3. 用临时库启动 v2（本机或预发环境），三个客户端各跑一次闭环（实施计划 M1 验收）。
4. 记录耗时，作为正式切换的停机预估。
5. 删除临时库。

### 7.2 正式切换

```text
T-1 天   通知用户切换时间与需要做的配置变更（§8）
T0       Caddy 切到维护页（MCP 返回 503 + Retry-After），停止 v1 写入
T0+      pg_dump 全量备份（保留）
         ma3 migrate（创建 ma3v2）
         ma3 migrate-v1
         ma3 migrate-v1 --verify-only → 全部通过
         启动 v2 于空闲端口 → /readyz → 切换 Caddy upstream → 公网冒烟
           （/healthz、/r/{id}、OAuth PRM、ma3_whoami、ma3_search）
T0+完成  解除维护页；发送"已切换"通知
```

### 7.3 回滚（切换后 2 周内）

- 触发条件：阻断性缺陷且无法在 24 小时内修复。
- 步骤：维护页 → 切回 v1 二进制（v1 表未被修改）→ 解除维护页。
- 代价：切换期间写入 v2 的新数据不会回到 v1；回滚前用 `ma3v2` 导出这些记录（JSON），修复后重新切换时再导入。

### 7.4 退役（切换 2 周后）

- 删除 `public` schema 中的 v1 表（先单独备份）、v1 二进制与发布目录、`code/rust/ma3`。
- 移除 `MA3_API_KEY_ENCRYPTION_SECRET` 等 v1 专用配置。

## 8. 用户通知模板

> **ma3 2.0 已上线**
>
> 1. MCP 配置：
>    - 推荐：在 Cursor / Claude Code / ChatGPT 中重新添加 `https://ma3.io/mcp`，按提示授权即可，无需 key；
>    - 或继续使用原 API key，但请求头改为 `Authorization: Bearer ma3k_…`（不再支持 `X-API-Key`）。
> 2. 删除本地旧文件：`~/.ma3/`（同步脚本、状态文件）、各客户端中的 `ma3-agent-policy` 规则与旧版 ma3 Skill、Cursor hooks 中的 ma3 门禁。
> 3. （可选）安装新的 ma3 Skill：见 https://ma3.io/connect
> 4. 工具已更名：`ma3_context → ma3_search`，`ma3_report → ma3_write`，`ma3_feedback → ma3_attest`（旧名调用会返回提示）。
> 5. 你在 v1 的全部记录都已迁移；Case 不再存在；个人空间中待发布 / 草稿状态的记录已直接发布（仅你可见）。
