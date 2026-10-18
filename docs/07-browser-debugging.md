# Driving & debugging a live app through MCP

When you need **UX-level truth** — what's rendered, what an XHR actually returned,
what the JS threw — the raw-HTTP diff isn't enough. The surface is the live page.

**MCP is what makes this dynamic.** The `mcp_chrome_*` tools hold a stateful handle
on the real page (a11y tree, in-page JS, network log, console). That turns
debugging into an **observe → act → observe** loop: each step reacts to what the
page *actually* shows, so you can chase a bug to root cause or walk a flow that'd
be painful to pre-script. It's the opposite of a fixed test — no selectors or
wait-logic to get right up front, and you adapt in real time.

## The loop

1. `navigate_page` to the view.
2. `take_snapshot` → an a11y tree with stable per-node `uid`s. **Act by `uid`**
   (`click`/`fill`/`hover`), not by CSS selector — widgets rewrite the DOM, uids
   don't go stale.
3. Read ground truth: `list_network_requests` + `get_network_request` (request and
   **response bodies**), `list_console_messages` (incl. page errors), and
   `evaluate_script` for ad-hoc DOM queries.
4. Repeat.

## Habits that pay off

- **The response *body* is the source of truth, not the HTTP status.** App-level
  errors are usually a 200 + error payload, and a "success" dialog proves nothing
  — read the XHR body.
- **Enumerate the surface, then diff it.** List what the app *will* request (DOM
  `href`/`url` loads, JS call literals, form fields) and compare against what the
  backend *handles*. The gap *is* the bug — found without clicking every path.
  `browser/diff_rpc_surface.py` automates this for the RPC surface.
- **Re-snapshot after any navigation/state change** — uids are per-snapshot.

## The tt-rss classic UI, from the driver's seat

Hard-won navigation notes (2026-10-17, af_readability demo):

- **Two APIs.** External JSON API: `POST /tt-rss/api/` with
  `Content-Type: application/json`, body `{"op": "<camelCase>", ...}` (e.g.
  `op: login`, param is `user` **not** `user_name`; API must be enabled per
  user — admin's is off by default, so prefer the UI). Internal RPC:
  `POST /tt-rss/backend.php` (`op=RPC|Feeds|Article|...`, needs `csrf_token`).
- **Menus.** The toolbar "Actions" button (`haspopup=menu`, title "Actions...")
  holds Subscribe to feed / Edit this feed / Unsubscribe. Right-clicking a feed
  tree row (dispatch a `contextmenu` `MouseEvent` on the `.dijitTreeRow`) gives
  Mark as read / Edit feed / Open site / **Debug feed**.
- **Debug feed opens a *new tab*** (`App.postOpenWindow` →
  `Feeds.updatedebugger`). `list_pages` to find it. "Force refetch" +
  "Force rehash" + Continue re-runs the update; **force_rehash re-runs
  `HOOK_ARTICLE_FILTER` even when the article hash is unchanged** — the only
  UI way to re-fire per-article hooks on existing articles (new articles run
  the hook automatically; the hash gate is faithful to PHP).
- **Feed tree:** rows are `.dijitTreeRow` with `data-feed-id`; categories have
  a `.dijitTreeExpando` span (click it to expand — clicking the row just
  selects). Selecting a feed navigates to `#f=<id>`.
- **Article list:** rows are `div.cdm` (`id=RROW-<article_id>`,
  `data-article-id`). **Clicking the title `<a>` opens the permalink in a new
  tab** (target=_blank) — click the row (or its date/author text) to select
  (adds class `active`).
- **Hotkeys (prefix `a` = article action, `f` = feed action):** `a e`
  toggle *full text*, `a q` close article, `u` toggle unread, `s` mark,
  `f r` refresh current feed, `f D` feed debug update, `f s` subscribe,
  `f e` edit feed. **Bare `e` = "email article"** (pops a dialog) — not
  expand. The full table is `ttrss::hotkeys`.
- **JS dialogs block CDP:** a pending `alert`/`confirm` makes `take_snapshot`
  and `evaluate_script` hang/abort. `handle_dialog` first when calls stop
  returning.
- **codemode has no `setTimeout`** — pace with separate tool calls or in-page
  delays, never `setTimeout` in the sandbox.

## Reproducible capture

For before/after diffs or CI, a small Playwright harness (see
`browser/spa_probe.py`) drives a fixed journey and dumps console / page-errors /
every XHR (status + body) / screenshots. **MCP for exploration, the probe for
repeatable evidence.**
