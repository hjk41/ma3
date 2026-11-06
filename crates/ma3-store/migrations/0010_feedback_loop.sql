SET LOCAL search_path = ma3v2, public;

-- ── 反馈闭环（L2-9、L4-11、L5-9、L5-10）──────────────────
ALTER TABLE search_logs ADD COLUMN search_id text UNIQUE;  -- 'srch_…'，返回给调用方

CREATE TABLE usage_events (                          -- 保留 400 天；只存 id 与类型，不存正文 / 查询文本
  id             bigserial PRIMARY KEY,
  user_id        text NOT NULL,
  credential_id  text,
  source         text NOT NULL CHECK (source IN ('mcp','web')),
  kind           text NOT NULL CHECK (kind IN ('search','get','confirm','refute','write','tool_error')),
  search_id      text,                               -- search：本次检索；其余：显式传入或推断，无关联时为 NULL
  inferred       boolean NOT NULL DEFAULT false,
  record_id      text,                               -- get / confirm / refute：目标记录；write：新记录
  rank           int,                                -- record_id 在关联检索结果中的名次（1 起）；不在结果中为 NULL
  tool           text,                               -- tool_error：工具名
  error_code     text,                               -- tool_error：AppError code
  created_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON usage_events (search_id);
CREATE INDEX ON usage_events (created_at);
CREATE INDEX ON usage_events (user_id, created_at);

CREATE TABLE feedback (
  id           text PRIMARY KEY,                       -- 'fb_…'
  user_id      text NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  source       text NOT NULL CHECK (source IN ('mcp','web')),
  kind         text NOT NULL CHECK (kind IN ('search_miss','feature','bug','other')),
  message      text NOT NULL,                          -- 1..4000，密钥检测命中即拒绝
  query        text,                                   -- search_miss：当时的查询（≤2000）
  expected     text,                                   -- search_miss：期望找到什么（≤2000）
  search_id    text,
  context      jsonb NOT NULL DEFAULT '{}',            -- 客户端名称 / 版本、网页路径
  status       text NOT NULL DEFAULT 'new' CHECK (status IN ('new','planned','done','declined')),
  admin_note   text,                                   -- 回复，提交人可见
  created_at   timestamptz NOT NULL DEFAULT now(),
  updated_at   timestamptz NOT NULL DEFAULT now(),
  resolved_at  timestamptz
);
CREATE INDEX ON feedback (status, created_at);
CREATE INDEX ON feedback (user_id, created_at);

CREATE TABLE metrics_daily (                         -- 产品 §13.1 指标每日快照
  day     date NOT NULL,
  metric  text NOT NULL,
  value   double precision NOT NULL,
  PRIMARY KEY (day, metric)
);
