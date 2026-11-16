SET LOCAL search_path = ma3v2, public;

-- tool_error 行记录被拒调用的详情（脱敏后的 arguments + 错误字段 + client），
-- 便于复现 agent 的错误调用；detail 由 purge 在 30 天后清空，行本身保留 400 天。
ALTER TABLE usage_events ADD COLUMN detail jsonb;
