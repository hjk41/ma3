# Cloudflare rollout

## Status on 2026-11-11

- Complete GoDaddy zone reviewed across both pages: 14 records, comprising
  11 service records plus the provider-managed NS pair and SOA. The automatic
  Cloudflare scan missed `rsend.ma3.io CNAME send.forge.rmta.net`; this was added
  **DNS only**. All 11 service records, including MX priorities and the full
  SPF/DKIM/DMARC values, now match. Apex, `www`, `_domainconnect`, and all mail
  records remain DNS only. Cloudflare also contains the proxied `cf-test` A
  record, for 12 records total.
- GoDaddy accepted the change to `kay.ns.cloudflare.com` and
  `wilson.ns.cloudflare.com` at approximately **05:46 UTC / 13:46 CST**. The UI
  displayed “Geslaagd / Je aanvraag wordt uitgevoerd” and then reported that
  nameservers were being updated. GoDaddy DNSSEC was not enabled, and a public
  DS lookup was empty. The prior NS pair was `ns01/ns02.domaincontrol.com`.
- Full-zone backup evidence is in
  `/private/tmp/ma3-cloudflare-20261111-resume/`: `godaddy-dns-page1.png`,
  `godaddy-dns-page2.png`, the corresponding row JSON, and
  `dns-reconciliation.json`. The zone-file download returned an empty file;
  the two complete UI pages and structured comparison are the verified backup.
- Full (strict) and the dynamic-content bypass rule are saved. Bot Fight Mode
  was observed off; the managed ruleset and HTTP DDoS protection were on.
- Caddy 2.11.4 on the production host now trusts the 22 official Cloudflare IP
  ranges and sanitizes XFF. Three isolated forwarding checks passed. The
  pre-trust production Caddyfile backup is
  `/root/ma3-cloudflare-backups/20261111T050309Z/Caddyfile`.
- All 16 baseline checks passed from both the local direct network and the
  origin-host network, including authenticated MCP. Local cold-connection
  health median was 895.0 ms; origin-host median was 52.1 ms. These are direct
  baselines, **not a Cloudflare performance comparison**.
- Following the NS submission, all 16 checks also passed through normal public
  DNS, including authenticated MCP; local cold-connection health median was
  711.6 ms. Report: `main-after-ns-submit.json` in the evidence directory.
- **Active, verified from 06:32 UTC / 14:32 CST:** public NS are
  `kay.ns.cloudflare.com` and `wilson.ns.cloudflare.com`; the dashboard also
  confirms activation. Only `cf-test` is proxied. Apex still resolves directly
  to `47.84.49.254`; apex, `www`, and all other service records remain DNS only.
- The candidate differed from the current live Caddyfile only by adding
  `cf-test.ma3.io` to the existing site. Backed up the live config to
  `/root/ma3-cloudflare-backups/20261111T063303Z/`, validated the candidate and
  installed file, and reloaded successfully. Production health and readiness
  stayed healthy, version `51c7685938ea`.
- Initial ACME attempts failed: Cloudflare cannot pass TLS-ALPN validation,
  and origin port 80 timed out (HTTP challenge returned 522). Temporarily set
  **only `cf-test`** to DNS only, obtained the Caddy/Let's Encrypt certificate
  over TLS-ALPN at about **06:38 UTC**, and restored proxying immediately.
  The origin certificate expires **2027-02-09 05:39:39 UTC**; the verified edge
  certificate covers `*.ma3.io` and expires **2027-02-09 05:00:38 UTC**.
  HTTPS through Cloudflare now returns HTTP 200 with `cf-ray` and
  `cf-cache-status: DYNAMIC`. Certificate/header evidence:
  [verification.json](reports/2026-11-11/verification.json).
- Application IP verification passed using before/after Postgres RPM counters:
  a normal proxied request increments the real client IP's counter, and a
  direct request ignores forged XFF and `CF-Connecting-IP`. All three isolated
  forwarding checks passed again. The live 22 CIDRs match Cloudflare's official
  endpoint. [IP evidence](reports/2026-11-11/client-ip.json) omits client IPs.
  Authenticated whoami passes through both paths; OAuth metadata stays identical
  with the canonical issuer `https://ma3.io`.
- Comparison reports are below. The first workstation proxy run reached the
  temporary DNS-only answer and correctly failed the `cf-ray` requirement;
  [that propagation report](reports/2026-11-11/workstation-dns-propagation.json)
  is retained separately. After DNS TTL expiry, macOS resolver caches were
  flushed before the final run. No origin ingress rules were changed.
- **Awaiting user review:** keep apex/`www` DNS only and keep origin ingress
  unchanged. Resolve ACME renewal through the proxy before a later cutover:
  port 80 must be reachable for HTTP validation, or another renewal method
  must be configured and verified. The temporary DNS-only bootstrap is not
  unattended renewal.
- **Test host rolled back ~07:10 UTC / 15:10 CST:** the user decided not to
  cut over because measured Cloudflare latency is worse than direct from the
  mainland (see comparison below). The `cf-test.ma3.io` A record was deleted
  in Cloudflare (11 records remain), and `cf-test.ma3.io` was removed from the
  site address in `/etc/caddy/Caddyfile`; Caddy validated and reloaded, and
  `ma3.io` health stays ok. Backup: `/root/ma3-cloudflare-backups/Caddyfile.before-cf-test-removal`.
  The zone stays active on Cloudflare DNS (free hosting only); nothing is
  proxied. Revisit proxying only if the edge routing for mainland clients
  improves or the latency trade-off changes.

## Comparison on 2026-11-11

All four final reports passed **16/16 checks**, including authenticated
`ma3_whoami`. Each health median uses five cold connections; MCP columns are
single-request total times. All timings are milliseconds.

| Path / report | Health median | MCP initialize | tools/list | whoami |
| --- | ---: | ---: | ---: | ---: |
| [Workstation → origin](reports/2026-11-11/workstation-origin.json) | 829.6 | 633.3 | 1086.9 | 2795.2 |
| [Workstation → Cloudflare](reports/2026-11-11/workstation-cloudflare.json) | 1287.1 | 2395.0 | 1051.2 | 2229.2 |
| [Amsterdam proxy → origin](reports/2026-11-11/ams-origin.json) | 2074.9 | 1523.3 | 2672.7 | 2048.1 |
| [Amsterdam proxy → Cloudflare](reports/2026-11-11/ams-cloudflare.json) | 2199.9 | 3496.1 | 1592.2 | 1861.6 |

These samples show higher Cloudflare median health latency on both measured
paths. The Amsterdam path used `linode-ams-reality` with
`--proxy socks5h://127.0.0.1:1080`, GLOBAL set to that node and mode `global`;
its timings include the workstation-to-proxy leg. Routing was restored to
**GLOBAL=DIRECT, mode=rule** and verified after each temporary session.
These five-sample results are a snapshot for review; apex/`www` remain DNS only.

## GoDaddy access on this workstation

Use the already running Chrome session at CDP `http://127.0.0.1:9223`, with
`.tools/cdp-venv/bin/python` and Playwright `connect_over_cdp`. Do not relaunch
Chrome or close its context. `.tools/cdp.py` still targets port 9333, so do not
use its default for this session.

The logged-in GoDaddy UI loaded and accepted the NS change with mihomo in
global mode using `linode-ams-reality`. Keep that routing for the entire GoDaddy
session, including SSO redirects:

```sh
curl -s -X PUT http://127.0.0.1:9090/proxies/GLOBAL -d '{"name":"linode-ams-reality"}'
curl -s -X PATCH http://127.0.0.1:9090/configs -d '{"mode":"global"}'
```

Always restore routing immediately after GoDaddy work, including on failure:

```sh
curl -s -X PUT http://127.0.0.1:9090/proxies/GLOBAL -d '{"name":"DIRECT"}'
curl -s -X PATCH http://127.0.0.1:9090/configs -d '{"mode":"rule"}'
```

Restoration was verified after the NS submission: mode `rule`, GLOBAL `DIRECT`.
Chrome remains running with both authenticated sessions.

Keep the production apex and `www` records **DNS only** until the user reviews
the comparison and unattended renewal is verified. Free plans require full
nameserver setup; partial CNAME setup is a paid-plan feature.

## Origin forwarding

Install `deploy/caddy/cloudflare-trusted.caddy.example` as
`/etc/caddy/cloudflare-trusted.caddy`, refreshing the public CIDRs from
`https://api.cloudflare.com/client/v4/ips`. Import it from the global block:

```caddyfile
{
    import /etc/caddy/cloudflare-trusted.caddy
}
```

Inside the existing application `handle` block, before importing the blue/green
upstream, add:

```caddyfile
request_header X-Forwarded-For {client_ip}
import /opt/ma3_deploy/data/bluegreen/upstream.caddy
```

The application reads the first XFF entry. Trusting Cloudflare alone does not
sanitize a forged XFF prefix. Resolve the IP from `CF-Connecting-IP` only when
the socket peer belongs to Cloudflare, then replace the forwarded chain. Direct
callers fall back to the socket IP. Keep this outside the generated blue/green
upstream file so future application deployments preserve it.

Back up the current Caddyfile, validate the candidate, reload Caddy, and check
public health and authenticated MCP. `check_forwarding.py` runs a separate Caddy
on ephemeral loopback ports and verifies trusted, untrusted, and missing-header
cases without touching the live listener:

```sh
python3 deploy/cloudflare/check_forwarding.py
```

## Cloudflare settings

- Free plan; SSL/TLS **Full (strict)**.
- Keep Bot Fight Mode off and Under Attack Mode off. Machine endpoints must
  not receive browser challenges. Retain the application's crawler policy.
- Keep the Free Managed Ruleset and automatic DDoS protection; investigate any
  individual false positive before adding a narrow exception.
- Keep origin authentication, CSRF, quotas, and user rate limits enabled.
- Keep existing robots.txt content; do not prepend managed robots.txt.
- Cache rule **Bypass cache outside public static assets**, action **Bypass**:

```text
(not starts_with(http.request.uri.path, "/static/")) or (not http.request.method in {"GET" "HEAD"}) or (http.cookie ne "") or (any(http.request.headers["authorization"][*] ne ""))
```

Only unauthenticated GET/HEAD requests under `/static/` remain eligible for
normal caching. Respect origin Cache-Control and retain query strings in cache
keys. Avoid aggressive IP limits on `/mcp`: many agents can share an egress IP.

## DNS and activation

Export and compare the **complete** registrar zone before switching nameservers;
public DNS scans cannot prove that no uncommon records exist. Preserve MX, SPF,
DKIM, DMARC, provider verification, and other service records. Keep non-web
records DNS only. Check parent DS records before migration.

For the zone created on 2026-11-11, the assigned nameservers are
`kay.ns.cloudflare.com` and `wilson.ns.cloudflare.com`; the previous pair is
`ns01.domaincontrol.com` and `ns02.domaincontrol.com`. Confirm the assignment in
the account before using it for any later setup.

Once the zone is active, add `cf-test.ma3.io` to the origin Caddy site and
ensure both origin and edge certificates are valid before measuring the proxy.
If the test host has no origin certificate and HTTP validation cannot reach
port 80, temporarily use a DNS-only test A record for TLS-ALPN issuance, then
restore its proxy and wait for DNS caches to expire. Require `cf-ray` on every
proxied check; a cached direct answer can return a healthy 200 without testing
Cloudflare. Verify an unattended renewal path before any later production
cutover. Keep the canonical application/OAuth base URL as `https://ma3.io`.

## Checks and timing

`probe.py` verifies TLS, public pages, private-page redirects, hidden metrics,
OAuth metadata, MCP initialize/tools/list, authenticated whoami, and repeated
health requests. It rejects browser challenges and cache hits on dynamic
responses. It records timings and selected response metadata only. API keys are
read from `MA3_PROBE_API_KEY`, passed to curl via stdin, and never logged.

```sh
# Mainland network, direct to origin, with the existing public Host and SNI:
python3 deploy/cloudflare/probe.py https://ma3.io --origin-ip ORIGIN_IP

# Same client and network, through the proxied test hostname:
python3 deploy/cloudflare/probe.py https://cf-test.ma3.io --expect-cloudflare

# Repeat from an independent overseas network. --proxy is available to
# measure a specifically identified proxy path, separately from direct access.
python3 deploy/cloudflare/probe.py https://cf-test.ma3.io \
  --proxy socks5h://127.0.0.1:1080 --expect-cloudflare --output REPORT_PATH
```

Save reports with `--output PATH`; compare success rates and health/MCP timings.
For authenticated checks, inject an existing credential through the process
environment without putting it in a shell command or a committed file.

For this workstation's Amsterdam measurement, use the temporary mihomo global
routing commands above and restore GLOBAL=DIRECT plus mode=rule in a `finally`
block. Its SSH config also uses that SOCKS proxy; finish SSH work before changing
GLOBAL, or explicitly bypass it with `-o ProxyCommand=none -o ProxyJump=none`.
If recursive DNS has updated but macOS still resolves the temporary direct
answer, flush its resolver caches before repeating the normal-DNS probe.

Only after user review of the comparison and verification of certificate
renewal should the apex and `www` become proxied.
Recheck the original MCP URL, OAuth discovery, and monitoring after the switch.
Allow existing direct DNS caches to expire before restricting origin web ports
to Cloudflare. Keep SSH access independent. Verify ACME renewal and monitoring
paths before closing origin access.

## Rollback

During the transition, disable the proxy on apex/`www` to restore direct web
traffic. If origin ingress is already restricted, first restore direct ingress
so gray-cloud rollback can work. Caddy's trusted-IP configuration also works for
direct traffic and can remain installed. To undo it, restore the backed-up
Caddyfile, validate, then reload; the unused trust snippet can remain on disk.
Nameserver rollback is a separate, slower operation and must preserve any DNS
changes made after migration.
