SET LOCAL search_path = ma3v2, public;

-- 记录每次调用的 MCP clientInfo（"name@version"），用于按 agent 画像行为；
-- 浏览器 session 与不传 session 头的调用为 NULL。
ALTER TABLE usage_events ADD COLUMN client text;
