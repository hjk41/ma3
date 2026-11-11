#!/usr/bin/env python3
"""Low-volume HTTPS/MCP checks and timing samples, without logging credentials.

MA3_PROBE_API_KEY enables the authenticated whoami check. curl reads the key
from stdin, never from its command line. --origin-ip preserves TLS verification
and the public Host/SNI while connecting directly to a specified origin.
"""
import argparse
import json
import os
import pathlib
import statistics
import subprocess
import tempfile
import urllib.parse


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base_url")
    parser.add_argument("--origin-ip")
    parser.add_argument("--proxy", help="Explicit curl proxy; default is direct")
    parser.add_argument("--expect-cloudflare", action="store_true")
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--output", type=pathlib.Path)
    args = parser.parse_args()
    parsed = urllib.parse.urlsplit(args.base_url)
    if parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password or parsed.query or parsed.fragment or parsed.path not in ("", "/"):
        parser.error("base_url must be a plain HTTPS origin")
    if not 1 <= args.samples <= 20:
        parser.error("samples must be between 1 and 20")
    api_key = os.environ.get("MA3_PROBE_API_KEY", "")
    results = []
    session = None

    def request(name, path, status, payload=None, authenticated=False, json_required=False, dynamic=False, session_required=False):
        nonlocal session
        options = {
            "url": args.base_url.rstrip("/") + path,
            "connect-timeout": "8",
            "max-time": "25",
            "proxy": args.proxy or "",
            "noproxy": "" if args.proxy else "*",
        }
        if args.origin_ip:
            options["resolve"] = f"{parsed.hostname}:{parsed.port or 443}:{args.origin_ip}"
        headers = ["Accept: application/json, text/event-stream", "User-Agent: ma3-cloudflare-probe/1"]
        if payload is not None:
            headers.append("Content-Type: application/json")
            options["data"] = json.dumps(payload)
        if authenticated:
            headers.append("Authorization: Bearer " + api_key)
        if session_required and session:
            headers += ["Mcp-Session-Id: " + session, "MCP-Protocol-Version: 2025-11-25"]
        config = "\n".join(key + " = " + json.dumps(value) for key, value in options.items())
        config += "\n" + "\n".join("header = " + json.dumps(value) for value in headers)
        with tempfile.TemporaryDirectory(prefix="ma3-cf-probe-") as temp:
            body_path = pathlib.Path(temp) / "body"
            header_path = pathlib.Path(temp) / "headers"
            response = subprocess.run(["curl", "--disable", "--silent", "--show-error", "--config", "-", "--output", str(body_path), "--dump-header", str(header_path), "--write-out", "%{json}"], input=config, capture_output=True, text=True)
            row = {"check": name, "ok": False}
            if response.returncode:
                row["error"] = "curl_exit_" + str(response.returncode)
                results.append(row)
                return None
            timing = json.loads(response.stdout)
            body = body_path.read_text(errors="replace")
            response_headers = {}
            for line in header_path.read_text(errors="replace").splitlines():
                if ":" in line:
                    key, value = line.split(":", 1)
                    response_headers[key.lower()] = value.strip()
        row.update({"status": timing["http_code"], "total_ms": round(timing["time_total"] * 1000, 1), "ttfb_ms": round(timing["time_starttransfer"] * 1000, 1), "cache": response_headers.get("cf-cache-status"), "cloudflare": "cf-ray" in response_headers})
        problems = []
        if row["status"] != status:
            problems.append("unexpected HTTP status")
        if args.expect_cloudflare and not row["cloudflare"]:
            problems.append("missing Cloudflare response header")
        if response_headers.get("cf-mitigated") == "challenge":
            problems.append("Cloudflare challenge")
        if dynamic and row["cache"] not in (None, "DYNAMIC", "BYPASS"):
            problems.append("dynamic response was eligible for caching")
        value = None
        if json_required:
            try:
                value = json.loads(body)
            except ValueError:
                problems.append("expected JSON response")
        if name == "health" and value is not None and value.get("status") != "ok":
            problems.append("unhealthy origin")
        if name == "initialize" and value is not None:
            if "result" not in value or "serverInfo" not in value["result"]:
                problems.append("invalid MCP initialize")
            session = response_headers.get("mcp-session-id")
        if name == "tools/list" and value is not None and not value.get("result", {}).get("tools"):
            problems.append("missing MCP tools")
        if name == "authenticated whoami" and value is not None:
            result = value.get("result")
            if not result or result.get("isError") or value.get("error"):
                problems.append("authenticated MCP call failed")
        row["ok"] = not problems
        if problems:
            row["error"] = "; ".join(problems)
        results.append(row)
        return value

    request("home", "/", 200, dynamic=True)
    request("static first", "/static/favicon.svg", 200)
    request("static repeat", "/static/favicon.svg", 200)
    request("OAuth metadata", "/.well-known/oauth-authorization-server", 200, json_required=True, dynamic=True)
    request("protected-resource metadata", "/.well-known/oauth-protected-resource", 200, json_required=True, dynamic=True)
    request("private page", "/settings/keys", 303, dynamic=True)
    request("metrics hidden", "/metrics", 404, dynamic=True)
    request("MCP GET", "/mcp", 405, dynamic=True)
    request("initialize", "/mcp", 200, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "ma3-cloudflare-probe", "version": "1"}}}, json_required=True, dynamic=True)
    request("tools/list", "/mcp", 200, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}, json_required=True, dynamic=True, session_required=True)
    if api_key:
        request("authenticated whoami", "/mcp", 200, {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "ma3_whoami", "arguments": {}}}, authenticated=True, json_required=True, dynamic=True, session_required=True)
    for _ in range(args.samples):
        request("health", "/healthz", 200, json_required=True, dynamic=True)
    timings = [row["total_ms"] for row in results if row["check"] == "health" and row["ok"]]
    report = {"base_url": args.base_url, "route": "origin" if args.origin_ip else "dns", "network": "explicit proxy" if args.proxy else "direct", "passed": all(row["ok"] for row in results), "authenticated_checked": bool(api_key), "health_median_ms": round(statistics.median(timings), 1) if timings else None, "checks": results}
    rendered = json.dumps(report, indent=2, ensure_ascii=False) + "\n"
    if args.output:
        args.output.write_text(rendered)
    print(rendered, end="")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
