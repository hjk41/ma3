"""Seed the local preview server (design/console/preview/env.sh) with realistic data.

Run after `ma3 admin create` for users hct, mira, kito (password previewpass123).
Uses only the public web forms and MCP endpoint, so it exercises real flows.
"""
import html
import http.cookiejar
import json
import re
import sys
import urllib.parse
import urllib.request

BASE = "http://127.0.0.1:8090"
PASSWORD = "previewpass123"


class Client:
    def __init__(self, username):
        self.username = username
        self.jar = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))
        self.csrf = ""

    def get(self, path):
        with self.opener.open(BASE + path) as r:
            return r.geturl(), r.read().decode()

    def post(self, path, data):
        body = urllib.parse.urlencode(data, doseq=True).encode()
        req = urllib.request.Request(BASE + path, data=body, method="POST", headers={"Origin": BASE})
        try:
            with self.opener.open(req) as r:
                return r.geturl(), r.read().decode()
        except urllib.error.HTTPError as e:
            return path, f"HTTP {e.code}: {e.read().decode()[:300]}"

    def refresh_csrf(self, page="/home"):
        _, body = self.get(page)
        m = re.search(r'name="_csrf" value="([^"]+)"', body)
        self.csrf = m.group(1) if m else ""
        return body

    def login(self):
        url, body = self.post("/auth/local", {"username": self.username, "password": PASSWORD, "next": "/home", "lang": "zh-CN"})
        if "/handle" in url:
            m = re.search(r'name="_csrf" value="([^"]+)"', body)
            self.post("/handle", {"_csrf": m.group(1), "handle": self.username, "next": "/home", "lang": "zh-CN"})
        self.refresh_csrf()
        assert self.csrf, f"login failed for {self.username}"

    def create_key(self, name, extra=None):
        data = {"_csrf": self.csrf, "lang": "zh-CN", "name": name}
        data.update(extra or {})
        _, body = self.post("/settings/keys", data)
        m = re.search(r"(ma3k_[A-Za-z0-9_\-]+)", body)
        assert m, f"no key in response: {body[:400]}"
        return m.group(1)


def mcp(key, name, arguments):
    payload = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}}
    req = urllib.request.Request(
        BASE + "/mcp",
        data=json.dumps(payload).encode(),
        headers={"content-type": "application/json", "accept": "application/json, text/event-stream", "authorization": f"Bearer {key}"},
        method="POST",
    )
    with urllib.request.urlopen(req) as r:
        raw = r.read().decode()
    if raw.startswith("event:") or "\ndata:" in raw or raw.startswith("data:"):
        raw = "".join(line[5:] for line in raw.splitlines() if line.startswith("data:"))
    out = json.loads(raw)
    res = out.get("result", {})
    if res.get("isError") or "error" in out:
        print("  ! MCP error", name, json.dumps(out, ensure_ascii=False)[:400], file=sys.stderr)
        return None
    return res.get("structuredContent")


RECORDS = [
    dict(scope="commons", title="Rust 交叉编译到 aarch64-unknown-linux-musl 时链接 openssl 失败",
         summary="openssl-sys 默认链接系统 libssl，而 musl 目标的 sysroot 中不存在。为 openssl 启用 vendored feature，在构建期静态编译 OpenSSL，无需改 TLS 实现或安装交叉 libssl。",
         outcome="resolved", tags=["rust", "musl", "openssl", "cross"], target={"product": "openssl-sys", "component": "cross"},
         applicable_if=["目标为 *-musl，依赖树中含 openssl-sys", "可以接受构建时间增加约 40 秒"],
         not_applicable_if=["需要使用系统 OpenSSL（FIPS 合规）", "glibc 目标且能安装 libssl-dev"],
         steps=[{"action": "确认来源：cargo tree -i openssl-sys --target aarch64-unknown-linux-musl", "detail": "先找出是谁引入了 openssl-sys"},
                {"action": "在 Cargo.toml 加入 openssl = { version = \"0.10\", features = [\"vendored\"] }"},
                {"action": "确保构建环境有 perl 与 make（vendored 构建需要）"},
                {"action": "cross build --release --target aarch64-unknown-linux-musl"}],
         evidence=[{"kind": "command", "summary": "构建通过，file 输出 statically linked", "ref": "file target/aarch64-unknown-linux-musl/release/app"}],
         environment={"os": "ubuntu 24.04", "rust": "1.84.0", "cross": "0.2.5"}),
    dict(scope="commons", title="用 rustls 替换 native-tls 来规避 musl 链接问题 —— 此路不通",
         summary="reqwest 切换到 rustls 后，依赖树里仍有 openssl-sys（来自 sqlx 的 postgres TLS），链接错误不变。先用 cargo tree -i openssl-sys 找到真正的来源。",
         outcome="dead_end", tags=["rust", "tls", "musl"],
         steps=[{"action": "reqwest 关闭 default-features 并启用 rustls-tls"}, {"action": "重新构建，错误依旧"}],
         evidence=[{"kind": "observation", "summary": "cargo tree 显示 sqlx-postgres → native-tls → openssl-sys"}]),
    dict(scope="commons", title="GitHub Actions 容器作业中 pipefail 失败：需要显式指定 bash",
         summary="容器作业默认使用 sh，set -o pipefail 等语法会失败。为 job 设置 defaults.run.shell: bash。",
         outcome="resolved", tags=["ci", "github-actions"],
         steps=[{"action": "在 job 下添加 defaults: { run: { shell: bash } }"}]),
    dict(scope="commons", title="pgvector HNSW 索引在 ef_search 低于 40 时召回率骤降",
         summary="在 100 万条 1024 维向量上测试，ef_search=40 时 recall@10 为 0.95，降到 20 时只有 0.81。查询前 SET hnsw.ef_search = 64 是比较稳妥的默认值。",
         outcome="info", tags=["postgres", "pgvector", "search"]),
    dict(scope="private", title="macOS 27 SDK stub 导致 cargo 链接失败，改用 15.4 SDK",
         summary="CommandLineTools 自带的 macOS 27 SDK 中部分 tbd 为 stub，链接时报 undefined symbols。设置 SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk 后正常。",
         outcome="workaround", tags=["macos", "rust", "linker"],
         steps=[{"action": "export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk"}]),
    dict(scope="private", title="Linux CI 纳秒时钟导致数据库往返比较不相等",
         summary="Postgres timestamptz 只保存微秒精度，Linux 上 Utc::now() 带纳秒，写入再读出后比较不相等。生成时间戳时截断到微秒。",
         outcome="resolved", tags=["postgres", "chrono", "ci"]),
]

ORG_RECORDS = [
    dict(title="北京到新加坡链路丢包，部署改为主机侧从 GitHub 拉取制品",
         summary="运维机到生产主机约 200ms RTT、10% 丢包，scp 大文件经常中断。改为 release 工作流发布制品，主机侧用 gh 拉取，部署时间从 10 分钟降到 1 分钟。",
         outcome="workaround", tags=["deploy", "network"]),
    dict(title="Paddle webhook 在 Nginx 反代后签名校验失败",
         summary="Nginx 默认对请求体做了缓冲与重写，签名基于原始字节计算。确保 proxy_request_buffering 不改写 body，并在应用中用原始 bytes 校验。",
         outcome="resolved", tags=["paddle", "nginx", "webhook"]),
]


def main():
    hct, mira, kito = Client("hct"), Client("mira"), Client("kito")
    for c in (hct, mira, kito):
        c.login()
        print("logged in", c.username)

    # Organization for hct (self-host allows one).
    url, body = hct.post("/orgs/new", {"_csrf": hct.csrf, "lang": "zh-CN", "name": "Acme", "slug": "acme"})
    print("org:", url)

    hct_key = hct.create_key("Claude Code")
    hct.create_key("ci-deploy", {"read_only": "1"})
    hct.create_key("codex-laptop")
    mira_key = mira.create_key("Cursor")
    kito_key = kito.create_key("Cursor")

    ids = []
    for rec in RECORDS:
        out = mcp(hct_key, "ma3_write", dict(rec, confirm_new=True))
        rid = out and (out.get("id") or out.get("record", {}).get("id"))
        print("write", rec["outcome"], rid)
        ids.append(rid)
    for rec in ORG_RECORDS:
        out = mcp(hct_key, "ma3_write", dict(rec, scope="private", space="acme", confirm_new=True))
        print("write org", out and out.get("id"))

    # Publish two Commons records early, leave the others pending.
    for rid in ids[:2]:
        if rid:
            hct.refresh_csrf(f"/r/{rid}")
            hct.post(f"/r/{rid}/publish?lang=zh-CN", {"_csrf": hct.csrf, "lang": "zh-CN"})
    print("published", ids[:2])

    # Attestations from other users.
    if ids[0]:
        mcp(mira_key, "ma3_attest", {"record_id": ids[0], "verdict": "confirm", "note": "Debian 12 + rust 1.85 下同样成立", "environment": {"os": "debian 12"}})
        mcp(kito_key, "ma3_attest", {"record_id": ids[0], "verdict": "confirm"})
    if ids[1]:
        mcp(mira_key, "ma3_attest", {"record_id": ids[1], "verdict": "confirm"})
        mcp(kito_key, "ma3_attest", {"record_id": ids[1], "verdict": "refute", "note": "在 Alpine 3.20 下其实可行"})
    print("done")


if __name__ == "__main__":
    main()
