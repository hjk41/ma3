# ma3 web redesign — "Console" implementation spec

You are re-skinning the server-rendered web UI of ma3 (Rust, axum + Askama templates, htmx).
The visual direction is fixed and the design system is already written. Your job is to rewrite
page templates so they use it. **Behaviour must not change.**

## 1. References (read these first)

| File | What it is |
|---|---|
| `crates/ma3-web/static/theme.css` | The complete design system. Every class you need exists here. Read it fully. |
| `crates/ma3-web/templates/base.html` | App shell (sidebar for signed-in users, top nav for anonymous visitors). Already done. |
| `crates/ma3-web/templates/home.html` | **Golden example** of a converted page. Copy its patterns. |
| `design/mockups/c-console.html` (+ `design/mockups/png/c-console-*.png`) | Approved visual mockup (landing, home, search, record detail). Match its look. |
| `docs/v2/product-design.md` §8 | What each page is for. |

## 2. Hard rules

1. **Scope of edits.** Only edit the templates assigned to your phase, the two i18n catalogs
   (`crates/ma3-web/i18n/en-US.json`, `zh-CN.json`) and, if a template needs a display-only value,
   the view structs in `crates/ma3-web/src/pages/**` (e.g. add `outcome: String` next to
   `outcome_label`). Never change handlers' logic, permissions, routes, queries, other crates,
   tests, `base.html`, `app.js` or `htmx.min.js`.
2. **CSP.** `style-src 'self'; script-src 'self'`. Therefore: **no `style="…"` attributes, no
   `<style>` blocks, no inline `<script>`, no `on*=` handlers, no external fonts/CDNs.** Every visual
   variation must use a class from `theme.css`. If something is truly missing, append a small rule
   at the end of `theme.css` under a comment `/* ── phase N additions ── */` and mention it in your report.
3. **Preserve every behaviour-bearing attribute** exactly: `<form method action>`, all `hx-*`
   attributes, `hx-confirm` + `data-confirm`, hidden inputs (`_csrf`, `lang`, `next`, …), input
   `name`/`value`/`required`/`pattern`/`maxlength`/`type`, element ids referenced by labels or htmx
   targets (`#record-error`, `#reveal-{id}`, `tab-*`/`panel-*`, `paddle-*`), `data-copy`, and every
   `{% if … %}` permission/visibility condition. Do not drop any field, list, action or message the
   page currently shows. You may reorder and regroup.
4. **Keep every currently rendered i18n string visible** (tests search the HTML for them). Use
   `base.t.t("key")`. New strings need new keys in **both** catalogs; keep the JSON sorted by key and
   2-space indented. Never hard-code user-visible text (brand names like "Cursor" excepted).
5. **Askama**: `{% if a %}…{% else if b %}…{% endif %}`, `!list.is_empty()`, `list.len()`,
   method calls allowed. Output is auto-escaped — never add `|safe` to user data.
6. **No dead classes.** Do not use the old class names (`button`, `button-small`, `badge`, `page-header`,
   `subnav`, `record-list`, `meta-grid`, `stack` forms with bare labels, `checkbox-row`, …) unless they
   are also defined in the new `theme.css` (the pricing/legal classes are).
7. Must pass, run from the repo root with the env in §6:
   `cargo fmt --all -- --check`, `cargo clippy -p ma3-web --all-targets -- -D warnings`,
   `cargo test -p ma3-web`.

## 3. Page skeleton

Signed-in pages render inside `.main` of the app shell. Start every page with a page head:

```html
<header class="page-head">
  <h1>{{ base.t.t("x.title") }}</h1>                 <!-- or <span class="crumbs"><a>…</a> / <b>…</b></span> -->
  <div class="page-actions">…buttons…</div>          <!-- optional, right-aligned -->
  <p class="page-sub">{{ base.t.t("x.subtitle") }}</p> <!-- optional -->
  <nav class="tabs-nav">…</nav>                        <!-- optional section tabs (org/admin) -->
</header>
```

Then content. Use layout helpers: `.stack` (vertical, 18px gap), `.grid-2` (main 1.65fr + side 1fr),
`.grid-aside` (main + 320px side panel), `.grid-halves`, `.grid-thirds`, `.grid-kpi`,
`.page-narrow` (max 760px, for forms/settings), `.page-mid` (max 1040px).

Anonymous pages render in the site shell (`.site-main`, centered 1180px). The same `page-head`
markup works there (it becomes a large plain heading). For a full-bleed marketing page add
`{% block site_main_class %} site-main-flush{% endblock %}`.

Sub-navigation for org and admin sections is a `tabs-nav` inside the page head; `app.js` marks the
current tab automatically (exact path match), so just list the links:

```html
<nav class="tabs-nav">
  <a href="/orgs/{{ slug }}">{{ base.t.t("orgs.overview") }}</a>
  <a href="/orgs/{{ slug }}/members">{{ base.t.t("orgs.members") }}</a>
</nav>
```

## 4. Component cookbook

**Buttons** — `btn` + optional `btn-primary` | `btn-danger` (outlined red) | `btn-danger-solid` |
`btn-ghost`, size `btn-sm` | `btn-lg`, `btn-block`. One primary action per area.

**Pills** (always `pill pill-{code}`; the code classes exist for every value):
outcome `resolved|workaround|dead_end|info`, status `pending|published|hidden`,
verdict `confirm|refute|flag|clear`, org state `trialing|active|past_due|read_only`, generic
`ok|warn|bad|acc|revoked`. Add `pill-plain` to hide the dot. Neutral metadata → `tag` (`tag-mono` for ids/prefixes).

**Space** — `<span class="space space-{commons|personal|org}"><span class="space-icon">C</span>Name</span>`;
when the kind is unknown use `<span class="space">Name</span>`.

**Card**
```html
<section class="card">
  <header class="card-head">
    <h2>Title</h2> <span class="card-sub">hint</span>
    <div class="card-actions"><a href="…">View all →</a></div>
  </header>
  <div class="card-body">…</div>          <!-- padded body; or .card-sect blocks separated by lines -->
  <div class="card-foot">…</div>          <!-- optional grey footer -->
</section>
```
Variants: `card-accent`, `card-ok`, `card-danger` (danger zone), `card-flush`.

**KPI** — `<div class="card kpi"><span class="kpi-label">…</span><strong class="kpi-value">42 <small>/ 50</small></strong><span class="kpi-note">…</span></div>` inside `.grid-kpi`.
For ratios use `<progress class="progress-acc" max="100" value="…">` (no inline widths).

**List rows** (preferred over tables for records):
```html
<ul class="list">
  <li class="list-item">
    <div class="list-main">
      <a class="list-title" href="/r/{{ id }}">Title</a>
      <p class="list-sub clamp">summary…</p>
      <div class="list-meta"><span class="space">Space</span><span>author</span><span>date</span></div>
    </div>
    <div class="list-side"><span class="pill pill-resolved">…</span><span class="votes"><span class="yes">✓ 3</span><span class="no">✗ 1</span></span></div>
    <div class="list-actions"><form …><button class="btn btn-sm">…</button></form></div>
  </li>
</ul>
```
Activity: `ul.feed > li.feed-item` with `.avatar.avatar-sm` (+ `avatar-ok|avatar-bad`), `<p>`, `.feed-note`.
Selectable rows (bulk actions): `li.list-item.list-item-selectable > input[type=checkbox] + .list-main`.

**Tables** — for admin/tabular data: `<div class="table-wrap"><table class="table">…</table></div>`
directly inside a `.card` (no card-body padding). Numbers `td.num`, primary column `td.t-title`,
action cell `<td><div class="cell-actions">forms…</div></td>`.

**Key/value** — `<dl class="kv"><dt>Label</dt><dd>Value</dd>…</dl>` (`kv-tight` for side panels).

**Forms**
```html
<form method="post" action="…" class="form">
  <input type="hidden" name="_csrf" value="{{ base.csrf }}">
  <div class="field">
    <label for="x">Label</label>
    <input id="x" name="x" …>
    <p class="help">Help text</p>
  </div>
  <div class="form-grid"> <div class="field">…</div> <div class="field">…</div> <div class="field span-2">…</div> </div>
  <label class="check"><input type="checkbox" name="…" value="1"><span>Text</span></label>
  <fieldset><legend>Group</legend><div class="check-list">…checks…</div></fieldset>
  <div class="form-actions"><button type="submit" class="btn btn-primary">Save</button></div>
</form>
```
Filters on list pages: `<form method="get" class="filter-bar">` with `.field` children (`.field-wide` for the text query) and the submit button last.
Inline: `form.inline-form`. Radio chips: `<div class="chips"><label class="chip"><input class="sr-only" type="radio" name="scope" value="all" checked><span>All</span></label>…</div>`.

**Alerts** — `<div class="alert alert-{success|warning|error|info}" role="…"><div class="alert-body">…</div></div>`
(a plain `<p class="alert alert-error">` also works). Keep existing `role` attributes.

**Empty state** — `<div class="empty"><span class="empty-title">…</span>optional text<a class="btn btn-sm">CTA</a></div>`.

**Copy** — `<div class="copy-row"><code>value</code><button type="button" class="btn btn-sm" data-copy="value">{{ base.t.t("common.copy") }}</button></div>`
(`copy-row align-start` with `<pre>` for multi-line snippets). Dark code: `pre.code-block`.

**Disclosure** — `<details class="disclosure"><summary>Edit</summary><div class="disclosure-body">…</div></details>` (works inside cards).

**Record detail pieces** — `.record-head` (`.record-badges`, `h1`, `.record-meta`),
`.summary-box summary-box-{outcome}` with `.summary-label`, `.cond-grid > .cond.cond-yes|.cond-no`,
`ol.steps > li` (+ `.step-detail`), `ul.evidence`, `.attest-panel` + `.attest-actions`, `ul.link-list`,
`.paywall` (anonymous teaser). Search: `.search-panel`, `.search-box`, `.search-scopes`, `.search-meta`, `.hit`.

**Landing** — `.hero`, `.eyebrow`, `.grad`, `.lead`, `.hero-actions`, `.client-row`, `.shot` (`.shot-bar`,
`.shot-body`, `.shot-row`, `.code-block` with `.code-dim|.code-acc|.code-ok`), `.band` / `.band-alt` /
`.band-inner` / `.band-title` / `.band-sub`, `.feature-grid > .card.feature` (`.feature-ic`), `.loop`, `.cta-band`.

Utilities: `muted subtle small tiny strong text-ok text-bad text-warn text-right nowrap truncate break-all
flex flex-wrap flex-1 spacer gap-4|12|16 mt-0|8|16|24 mb-0|8|16|24 sr-only hidden`.

## 5. Page guidance

- **Lists of records** (home, search, me_records, org_detail): list rows with outcome pill, space,
  author/date meta, votes on the side. Add `outcome` / `status` code fields to view structs when only
  labels exist.
- **Search**: big `.search-box` (GET form, `name="q"`), scope as radio chips (`name="scope"`, same
  values as today, including org spaces) that submit with the form, results as `.hit` rows in a card,
  tips in an empty-state card before searching. Confirm/refute counts in `.votes`.
- **Record**: `.grid-aside`. Main: record-head, alerts, summary-box, then a card with `.card-sect`s
  (conditions, steps, evidence, environment `kv`, tags), then links card. Side: attestation panel
  (counts with a `meter`/progress, confirm/refute forms, mine, clear, flag `disclosure`), recent
  attestations feed, author actions card (publish/share/edit disclosure/delete), moderator hide.
  Danger actions use `btn-danger`.
- **Settings / org settings / new org / profile / invite / handle / login**: `.page-narrow`, cards with
  `.card-body` forms. Login/handle/invite for anonymous visitors: center with
  `<div class="auth-wrap"><section class="card auth-card">…</section></div>`.
- **Keys**: created/revealed secret as `alert-success` card with `copy-row`; create form card; each key
  as a list row with prefix `tag-mono`, read-only `pill-warn`, `kv-tight` metadata, reveal slot,
  edit `disclosure`; OAuth grants table.
- **Connect**: endpoint copy-row in a card, OAuth vs API key as two `.grid-halves` cards, client tabs
  card (keep the radio-tab mechanism and ids exactly), optional Skill card.
- **Org pages**: page head with org name, state pill, `tabs-nav` (overview, members, flags, billing,
  settings — only those the user may see). Value panel → `.grid-kpi` + top records list + contributors.
- **Admin**: page head + `tabs-nav` (dashboard, flags, users, search lab, orgs). Metrics as `.grid-kpi`,
  tabular data as `.table` in cards.
- **Pricing/legal**: keep their existing class names (restyled in theme.css); swap `page-header` →
  `page-head`, `button*` → `btn*`, `badge*` → `pill*`, `card` stays.
- **Error page**: centered empty-state card with a link home.

## 6. Environment and checks

```bash
export CARGO_HOME=$PWD/.tools/cargo RUSTUP_HOME=$PWD/.tools/rustup PATH=$PWD/.tools/cargo/bin:$PATH
export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX15.4.sdk
export DATABASE_URL='postgres://ma3:ma3dev@127.0.0.1:15434/ma3?options=-c%20search_path%3Dma3v2%2Cpublic'
cargo fmt --all -- --check && cargo clippy -p ma3-web --all-targets -- -D warnings && cargo test -p ma3-web
```

Do not run `git commit`, do not touch files outside your scope, do not start servers on port 8090.
Finish with a short report: files changed, i18n keys added, view-struct fields added, theme.css
additions (if any), check results.
