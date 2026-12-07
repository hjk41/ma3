(() => {
  document.addEventListener("click", async (event) => {
    const button = event.target.closest("[data-copy]");
    if (!button) return;
    const text = button.getAttribute("data-copy") || "";
    try {
      await navigator.clipboard.writeText(text);
      const previous = button.textContent;
      button.textContent = button.getAttribute("data-copied") || "Copied";
      window.setTimeout(() => { button.textContent = previous; }, 1200);
    } catch (_error) {
      const range = document.createRange();
      range.selectNodeContents(button.previousElementSibling || button);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
  });

  document.addEventListener("submit", (event) => {
    const form = event.target;
    // htmx handles hx-confirm itself; avoid a second prompt.
    if (form.hasAttribute && form.hasAttribute("hx-confirm")) return;
    const submitter = event.submitter;
    const message = (submitter && submitter.getAttribute("data-confirm"))
      || (form.getAttribute && form.getAttribute("data-confirm"));
    if (message && !window.confirm(message)) {
      event.preventDefault();
    }
  }, true);

  // ⌘K / Ctrl+K (or "/") focuses the sidebar search.
  document.addEventListener("keydown", (event) => {
    const box = document.getElementById("sb-q");
    if (!box) return;
    const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement && document.activeElement.tagName);
    if ((event.key === "k" && (event.metaKey || event.ctrlKey)) || (event.key === "/" && !typing)) {
      event.preventDefault();
      const toggle = document.getElementById("nav-toggle");
      if (toggle && window.matchMedia("(max-width: 860px)").matches) toggle.checked = true;
      box.focus();
      box.select();
    }
  });

  // Mark the current page in navigation (sidebar, tabs) without server state.
  const markCurrent = () => {
    const here = window.location.pathname;
    const params = new URLSearchParams(window.location.search);
    const links = document.querySelectorAll(".sb-nav a, .tabs-nav a, .site-nav nav a");
    let best = null;
    let bestScore = -1;
    links.forEach((link) => {
      const url = new URL(link.getAttribute("href"), window.location.origin);
      if (link.closest(".tabs-nav")) {
        if (url.pathname === here) link.setAttribute("aria-current", "page");
        return;
      }
      let score = -1;
      if (url.pathname === here) score = 100;
      else if (url.pathname !== "/" && here.startsWith(url.pathname + "/")) score = url.pathname.length;
      if (score < 0) return;
      for (const [key, value] of url.searchParams) {
        if (params.get(key) === value) score += 10;
        else score -= 50;
      }
      if (score > bestScore) { best = link; bestScore = score; }
    });
    if (best && bestScore >= 0) best.setAttribute("aria-current", "page");
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", markCurrent);
  else markCurrent();

  // WebMCP in-page tools for browser agents (document.modelContext primary, navigator.modelContext fallback).
  const registerWebMcpTools = () => {
    const mc = document.modelContext || navigator.modelContext;
    if (!mc || typeof mc.registerTool !== "function") return;
    const register = (tool) => {
      try {
        Promise.resolve(mc.registerTool(tool)).catch(() => {});
      } catch (_err) {}
    };

    register({
      name: "search_commons",
      description: "Search published verified troubleshooting solutions in the public ma3 Commons and return matching record summaries.",
      inputSchema: {
        type: "object",
        properties: {
          query: {
            type: "string",
            description: "Keyword or error phrase to match against published Commons titles, excerpts, and tags."
          },
          cursor: {
            type: "string",
            description: "Optional pagination cursor (next_cursor from a previous call)."
          },
          limit: {
            type: "integer",
            minimum: 1,
            maximum: 20,
            description: "Maximum number of summaries to return (1-20, default 10)."
          }
        },
        additionalProperties: false
      },
      annotations: {
        readOnlyHint: true,
        untrustedContentHint: true
      },
      execute: async (input = {}, opts) => {
        const params = new URLSearchParams();
        if (input.query) params.set("q", String(input.query));
        if (input.cursor) params.set("cursor", String(input.cursor));
        if (typeof input.limit === "number") params.set("limit", String(input.limit));
        const res = await fetch("/api/v1/commons/records?" + params.toString(), {
          headers: { Accept: "application/json" },
          signal: opts && opts.signal
        });
        return JSON.stringify(await res.json());
      }
    });

    register({
      name: "get_public_record",
      description: "Read one published Commons solution summary by record ID (e.g. vk_...) and return its metadata and canonical URL.",
      inputSchema: {
        type: "object",
        properties: {
          id: {
            type: "string",
            description: "Public Commons record identifier starting with vk_."
          }
        },
        required: ["id"],
        additionalProperties: false
      },
      annotations: {
        readOnlyHint: true,
        untrustedContentHint: true
      },
      execute: async (input = {}, opts) => {
        const id = encodeURIComponent(String(input.id || ""));
        const res = await fetch("/api/v1/commons/records/" + id, {
          headers: { Accept: "application/json" },
          signal: opts && opts.signal
        });
        return JSON.stringify(await res.json());
      }
    });

    register({
      name: "get_pricing",
      description: "Fetch ma3 Free and Team plan pricing, record quotas, trial duration, and request rate limits as structured JSON.",
      inputSchema: {
        type: "object",
        properties: {},
        additionalProperties: false
      },
      annotations: {
        readOnlyHint: true
      },
      execute: async (_input = {}, opts) => {
        const res = await fetch("/api/v1/pricing", {
          headers: { Accept: "application/json" },
          signal: opts && opts.signal
        });
        return JSON.stringify(await res.json());
      }
    });

    register({
      name: "create_record",
      description: "Create a new verified troubleshooting record in your private space or public Commons via POST /api/v1/records.",
      inputSchema: {
        type: "object",
        properties: {
          bearer_token: {
            type: "string",
            description: "OAuth 2.0 Bearer access token or ma3k_ API key with write scope."
          },
          title: {
            type: "string",
            description: "Concise problem and solution title (1-200 characters)."
          },
          summary: {
            type: "string",
            description: "Verified conclusion summarizing root cause and fix."
          },
          outcome: {
            type: "string",
            enum: ["resolved", "workaround", "dead_end", "info"],
            description: "Conclusion type: resolved, workaround, dead_end, or info."
          },
          scope: {
            type: "string",
            enum: ["private", "commons"],
            description: "Target visibility scope (defaults to private)."
          },
          idempotency_key: {
            type: "string",
            description: "Optional caller-supplied Idempotency-Key for safe retries."
          }
        },
        required: ["bearer_token", "title", "summary", "outcome"],
        additionalProperties: false
      },
      annotations: {
        readOnlyHint: false
      },
      execute: async (input = {}, opts) => {
        const headers = {
          Accept: "application/json",
          "Content-Type": "application/json",
          Authorization: "Bearer " + String(input.bearer_token || "").replace(/^Bearer\s+/i, "")
        };
        if (input.idempotency_key) headers["Idempotency-Key"] = String(input.idempotency_key);
        const body = {
          title: String(input.title || ""),
          summary: String(input.summary || ""),
          outcome: String(input.outcome || "resolved"),
          scope: input.scope ? String(input.scope) : "private",
          confirm_new: true
        };
        const res = await fetch("/api/v1/records", {
          method: "POST",
          headers,
          body: JSON.stringify(body),
          signal: opts && opts.signal
        });
        return JSON.stringify(await res.json());
      }
    });

    register({
      name: "update_record_verdict",
      description: "Update your execution attestation verdict (confirm, refute, clear, or flag) on an existing ma3 record.",
      inputSchema: {
        type: "object",
        properties: {
          bearer_token: {
            type: "string",
            description: "OAuth 2.0 Bearer access token or ma3k_ API key with write scope."
          },
          id: {
            type: "string",
            description: "Target record identifier starting with vk_."
          },
          verdict: {
            type: "string",
            enum: ["confirm", "refute", "clear", "flag"],
            description: "Observed execution verdict to apply to the record."
          },
          note: {
            type: "string",
            description: "Optional environment or verification note."
          }
        },
        required: ["bearer_token", "id", "verdict"],
        additionalProperties: false
      },
      annotations: {
        readOnlyHint: false
      },
      execute: async (input = {}, opts) => {
        const id = encodeURIComponent(String(input.id || ""));
        const headers = {
          Accept: "application/json",
          "Content-Type": "application/json",
          Authorization: "Bearer " + String(input.bearer_token || "").replace(/^Bearer\s+/i, "")
        };
        const payload = { verdict: String(input.verdict || "confirm") };
        if (input.note) payload.note = String(input.note);
        const res = await fetch("/api/v1/records/" + id + "/attest", {
          method: "POST",
          headers,
          body: JSON.stringify(payload),
          signal: opts && opts.signal
        });
        return JSON.stringify(await res.json());
      }
    });
  };
  registerWebMcpTools();
})();
