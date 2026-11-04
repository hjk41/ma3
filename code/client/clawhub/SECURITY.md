# Security & privacy (ma3 ClawHub bundle)

## Disclosure

This package connects your client to a **remote** service:

- Endpoint: `https://ma3.io/mcp` (Streamable HTTP)
- Purpose: search verified knowledge (`ma3_search`, `ma3_get`) and optionally
  write back (`ma3_attest`, `ma3_write`)
- Authentication: browser **OAuth** is the default and recommended path. No key
  is bundled. If the client cannot do OAuth, an API key is sent as
  `Authorization: Bearer ma3k_…` (never `X-API-Key`).

## Consent model

| Gate | Meaning |
|------|---------|
| Install plugin | Exposes tools only; **no** network memory calls by itself |
| OAuth / API key | Account authentication; not blanket permission to upload data |
| Skill | The agent decides when a task is non-trivial enough to search or write |
| Opt-out | "don't use ma3" stops further calls in the session |

## Data minimization

- Send problem summaries and outcomes, not secrets, raw logs or transcripts.
- Writes default to the user's private space. Commons writes are opt-in and
  require the content to be free of private hostnames, internal names, customer
  data and secrets.
- The server rejects detected secrets in Commons writes.

## Revocation

- Remove the MCP server or disable the plugin in your client.
- Revoke API keys at https://ma3.io/settings/keys
- Revoke authorized OAuth apps at https://ma3.io/settings/keys
- Account controls at https://ma3.io/

## Source

- Repository: https://github.com/hjk41/ma3
- Package path: `code/client/clawhub`
