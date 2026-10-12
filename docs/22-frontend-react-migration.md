# Frontend: migrating the Dojo UI to React (investigation)

Branch: `feat/react-frontend-investigation`. Investigation only — no code in
this branch yet. The inventory below is measured against the pinned `tt-rss/`
reference (the spec).

## 1. What the current frontend is

### Scale (measured)

| piece | size |
|---|---|
| app JS (`js/*.js`, excludes the Dojo lib) | **~9.6k lines** (25 files) |
| Dojo itself | 1.17.3, tt-rss's own patched build (`lib/dojo-src/` + `tt-rss.profile.js`) |
| themes | 5 (light, night, night_blue, compact, high-contrast) — LESS + compiled CSS |
| PWA | `manifest.webmanifest` + installable standalone mode |

Largest app files: `App.js` (2.0k), `Headlines.js` (1.7k), `PrefHelpers.js`
(838), `Feeds.js` (754), `CommonDialogs.js` (707), `PrefFeedTree.js` (563),
`FeedTree.js` (516), `Article.js` (478).

### Dojo API surface actually used

| API | uses | role |
|---|---|---|
| `dijit.byId` / `getEnclosingWidget` | 126 | widget lookup everywhere |
| `dijit.MenuItem` / `Menu` / `Toolbar` / `Popup*` | 60+ | all context menus + toolbars |
| `dijit.form.*` (Button, TextBox, ValidationTextBox, CheckBox, Form) | 60+ | every dialog form |
| `dijit.layout.*` (BorderContainer, ContentPane, TabContainer) | 15 | the page shell + prefs tabs |
| `dijit.Tree` (`fox.FeedTree` subclass) + `dojo.data.ItemFileWriteStore` | 4 | **the feed tree** (lazy, server-paged) |
| `dojo.xhrPost` + `objectToQuery` | ~10 | the entire RPC transport |
| `dojo.parser.parse` | 8 | declarative widget boot (dialogs, shell) |
| `dojo.connect` / `create` / `query` | ~35 | event wiring + DOM building |

### What is *not* coupled to Dojo (and therefore survives the migration as-is)

1. **The RPC contract.** Everything talks to `backend.php` (or the port's
   `/tt-rss/backend.php` shim) via **form-encoded POST** (`op`, `method`,
   params, `csrf_token`) returning JSON. `js/common.js::xhr` is a ~60-line
   Promise wrapper over `dojo.xhrPost` — the protocol is
   framework-independent. **Zero backend changes** for a React client; the
   Rust port already speaks exactly this protocol.
2. **i18n.** `__(msg)` / `ngettext(s1, s2, n)` resolve to `App.l10n.*`
   (a gettext JS catalog). A React app needs only a two-line `__` shim over
   the same catalogs.
3. **The server-rendered surfaces we keep**: the login page, the feed-update
   debugger page, prefs *forms* are PHP/JS hybrids (see risks).

### The Dojo-coupled core (what must be rewritten, not swapped)

- **The feed tree** — `dijit.Tree` subclass with lazy loading from
  `op=Pref_Feeds&method=getfeedtree`, localStorage-persisted expanded state,
  delegated context menus, unread counters, filtering.
- **The headlines list** (`Headlines.js` + `Article.js`, ~2.2k lines) — the
  most complex surface in the app: imperative DOM building, scroll
  management (scroll-to-top rules, "move on expand"), **sticky headers via
  IntersectionObserver**, selection model, pagination via `since_id`,
  view modes (unread/starred/published/…), keyboard navigation + hotkey
  actions, pull-to-refresh (phone). This is modern JS *style* (ES2017+,
  IntersectionObserver, template literals) wrapped around Dojo — a port,
  not a translation.
- **Dialogs** (`CommonDialogs.js`, `SingleUseDialog.js`) — `dijit.Dialog`
  shells injected via innerHTML; ~10 dialogs (subscribe, edit feed, filters,
  labels, share, …).
- **Preferences screens** — mostly PHP-rendered HTML + Dojo widget
  enhancement (`dojo.parser.parse`), plus JS-side stores for the
  feed/filter/label trees on the prefs tabs.
- **The page shell** — `dijit.layout.BorderContainer` (feed pane splitter,
  content wrap, toolbar regions), loading overlay, notification toasts
  (`Notify`), the `cmdline` prompt.

### The plugin-JS compatibility surface

`js/PluginHost.js` exposes **19 JS hook points** (article rendered, feed
activated, counters received, scroll handler, …). **8 shipped plugins carry
JS** (`note`, `share`, `toggle_sidebar`, `hotkeys_force_top`,
`shorten_expanded`, `af_psql_trgm`, `af_zz_vidmute`, plus share prefs).
These are the Zimbra-zimlet problem: third-party JS that assumes the
`App`/`Headlines`/`PluginHost` globals and the current DOM. A React cutover
breaks them; a compat bridge (same global names + a DOM hook surface) is the
known mitigation, and even that is a promise, not a guarantee.

## 2. Findings

1. **The migration is a rewrite of ~10k lines of first-party JS, not a
   library swap.** There is no "React adapter for dijit" that maps cleanly;
   the imperative DOM code in Headlines/Article doesn't decompose into
   widgets 1:1. Plan for a port, guided by the RPC protocol + i18n catalogs
   as the stable contract.
2. **The backend is untouched.** `backend.php` RPC + csrf + the port's
   existing shim are the contract. The Rust port's `browser/diff_rpc_surface.py`
   (diffs the app's RPC calls against the backend dispatch) is directly
   reusable as the parity harness for the new client.
3. **The themes must be ported, not reused.** 5 distinct `.dijit*` selector
   families (58 selectors) plus dijit-generated DOM structure that the LESS
   leans on (tree rows, menus, dialogs, layout splitters). The *color
   system* (5 palettes) and the app-class CSS are reusable; the
   widget-structure CSS is not. Realistic read: rewrite the widget CSS per
   component, keep the palettes.
4. **The headline list is the schedule risk.** It encodes the app's most
   subtle behaviors (scroll anchoring, sticky headers, selection +
   hotkeys, phone pull-to-refresh). Budget the depth accordingly; it is
   where "looks done" lies.
5. **Coexistence is the proven pattern** (Mendix, Zimbra — see the
   migration research): build the React client as a *second* docroot
   variant and cut over by serving it, keeping the Dojo docroot
   available. Cutover is cheap here (one docroot swap) precisely because the
   RPC contract is stable; the expensive part is the parity pass, not the
   switch.
6. **Plugin JS is the compatibility tax.** 8 shipped plugins + 19 hooks.
   Options: (a) port their JS to the new client (small set — feasible),
   (b) define a compat bridge exposing the legacy globals, (c) accept the
   break and document it (the Zimbra path). The Rust port's plugin system
   is unaffected (server-side).

## 3. Proposed shape of the new client

- **Tooling**: Vite + React 18 (see decision 2 on TS). Build output =
  `web/` **inside the existing docroot** (served at `<base>/web/` next to
  the classic UI — decision 5). Vite `base: './'` (relative asset URLs): the
  docroot is a frozen build artifact, so the app must work under any
  `TTRSS_SELF_URL_PATH` — the base path cannot be baked in at build time.
  The app's own XHRs are relative too (`../backend.php`, `csrf.json`).
- **Transport**: `fetch` form-encoded POST to the same RPC endpoints
  (one ~40-line client module replacing `xhr`). The classic shell embeds
  `csrf_token` in PHP; the static React app gets it from a port-only
  bootstrap route `GET <base>/web/csrf.json` (session required, additive,
  classic UI untouched).
- **State**: no Redux. The feed tree + counters are server-driven JSON;
  React state + a small module-level store suffices. The tree is *not*
  client-side state — it's a remote, paged structure.
- **Components** (top-down): `Shell` (panes/splitter/toolbar/notifications)
  → `FeedTree` → `Headlines` (+`Article` row, sticky headers, selection)
  → `Dialogs` (one generic dialog shell replacing `dijit.Dialog`) →
  `Prefs` (tabs; PHP-rendered forms become React forms hitting the same
  RPCs) → `Hotkeys` (port the hcc-style action table).
- **i18n**: reuse the existing catalogs via the `__` shim.
- **Themes**: new LESS/CSS per component, reusing the 5 palette definitions.

## 4. Risks

| risk | severity | mitigation |
|---|---|---|
| Headline-list behavioral parity (scroll/anchor/sticky/keys) | high | port incrementally behind the docroot flag; browser-level parity checks (`docs/07`) |
| 5-theme CSS port | medium | palettes reusable; component CSS written once per component |
| plugin JS breakage (8 plugins) | medium | small set — port them (option a); document the break for the long tail |
| "byte-for-byte docroot" policy ends | low (deliberate) | the frozen-docroot parity contract is superseded by RPC-surface parity + visual parity |
| scope creep into feature additions | medium | the spec is the reference UI; deviations get the usual NOTE treatment |

## 5. Rough sizing

- Full parity port: **~3–6 person-months** of focused work (headlines ~1.5
  of those, themes ~1, dialogs/prefs ~1.5, shell/tooling ~0.5–1, parity
  pass ongoing). The number matters more than the breakdown — this is a
  *project*, not a *task*.
- A "v1" (shell + tree + headlines + core dialogs, single theme, no prefs,
  no plugin JS) is realistic at **~6–10 weeks** and enough to judge
  feasibility and feel.

## 6. Phases

0. **Scaffold** — `web/` Vite app, RPC client, `__` shim, served alongside
   the Dojo docroot behind a flag; login → empty shell.
   **DONE** (`43621e1`): `web/` vite+react+ts scaffold; `api.ts` RPC client
   verified against the real backend (browser: login on the classic UI →
   React app renders the `getAllCounters` result); the port serves
   `<base>/web/csrf.json` (session token bootstrap) and `web/index.html`
   (DirectoryIndex). `make web` builds + syncs into `tt-rss/web/`.
1. **Shell + feed tree** — panes, splitter, tree (lazy, counters,
   context menus), notifications.
   **DONE** (this branch): toolbar + leading tree pane + placeholder
   center; the tree renders the real `getfeedtree` store doc with
   material icons, unread/aux/marked/published counter badges,
   expand/collapse persisted to the same "feedTree" localStorage key the
   classic uses, and the four classic context menus (regular feed /
   special feed / category / special category) wired to the same RPCs
   (`RPC/catchupFeed` with reply counters, `opensite`, `updatedebugger`).
   Verified in a real browser with a live-subscribed feed.
2. **Headlines** — list, article rows, expand/collapse, scroll rules,
   selection, view modes. (The deep end; allow the slack.)
   **DONE** (this branch): CDM article rows (the classic's
   `COMBINED_DISPLAY_MODE` default view) over `Feeds::view` — toolbar
   sections (`#toolbar-headlines` feed title/site/last-updated/error +
   select-articles dropdown; `#toolbar-main` view mode / sort / catchup
   dropdowns), row chrome (checkbox, star, publish, title, author, feed
   badge, relative time), article content with server-sanitized HTML,
   per-article mark-as-read on title click (opens the original in a new
   tab, cdm_expanded default), star/publish toggles, checkbox selection
   with the "N articles selected" prompt and the classic dropdown ops
   (all/unread/invert/none, toggle unread/starred/published, mark as
   read, delete), infinite scroll (30/page, `skip`+`fid`), the
   server-rendered empty-state box, scroll-to-top on new load, ForceUpdate
   re-open semantics. Verified in a real browser: feed switch, view-mode
   switch (adaptive/all/starred/published/unread), catchup dropdown,
   batch ops, special feeds + categories. Ported row CSS targets the
   classic class names (`.cdm`, `.Unread`, `.active`, `.Selected`, …).
   Deferred to later phases (the classic's extras, not the core loop):
   sticky headers, score UI, tags/labels editing, notes, enclosures,
   vfeed grouping, keyboard hotkeys, three-panel `.hl` view mode.
3. **Dialogs + toolbar** — subscribe/edit/filter/label dialogs,
   toolbar actions, hotkeys.
   **DONE** (this branch): the four dialogs over their bootstrap RPCs —
   `Feeds::subscribeToFeed`/`add` (subscribe: URL, server-rendered
   category select, update interval, auth; result codes 0–8 with the
   classic's messages, the multi-feed picker), `Pref_Feeds::editfeed`
   (edit: title/URL/site/category/lang/intervals/purge/auth + Unsubscribe
   with confirm), `Feeds::search` (article search: query + language, the
   active search persists across feed switches like the classic and shows
   "Search results: … / Cancel search" in the toolbar), and the feed-tree
   filter (`getfeedtree` `search` param). All toolbar ☰ actions wired
   (same item set as index.php). The hotkey engine mirrors App.js
   (server map from `RPC/sanityCheck`, prefix sequences, #cmdline
   indicator): feed navigation (j/k/J/K), goto (g a/f/s/p/r), s/S/u
   toggles on the active article, select_* , `/` search, `\` cancel,
   `?` help, `Q` catchup-all, f s/e/q feed ops, x collapse.
   Deferred (documented in-code as later-phase): the article cursor keys
   (n/p/r) — the v1 shell tracks the active article by click only.
   Verified in a real browser (MCP chrome): full subscribe round trip
   (live add + the 404 error path), search with results + persistence +
   cancel, tree filter set/clear, every hotkey path above, context-menu
   edit/unsubscribe. This phase also found a port bug: the feed-update
   tsvector language fallback skipped the `DEFAULT_SEARCH_LANGUAGE` pref
   step (PHP RSSUtils.php:381-384) — fixed + regression-tested.
4. **Prefs** — tabs + forms (the largest *surface* area, lowest
   complexity).
   **DONE** (this branch): the classic `prefs.php` as a full-area view
   (`qmcPrefs`, "Exit preferences" returns) over a new bootstrap
   `web/prefs.json` (pref sections + options: languages/themes/timezones/
   intervals/ts-languages, auth block: personal data, app passwords, OTP).
   Three accordion panes (closed panes stay mounted — the dojo accordion
   hides via CSS, so unsaved form state survives pane switches):
   - *Personal data / Authentication*: subtabs — personal data
     (`changepersonaldata`), password (`changepassword`), app passwords
     (`generateapppassword` with the prompt + plaintext toast,
     `deleteapppasswords` with confirm), OTP enable/disable
     (`otpenable`/`otpdisable` with the password+code validation).
   - *Preferences*: the whole pref list from the bootstrap, section
     fieldsets (General/Feeds/Articles/Digest/Advanced/Debugging), controls
     rendered per pref name (selects for the option-listed prefs, textareas,
     the SSL-cert register/clear, the digest time) — `saveconfig`/
     `resetconfig` with the `PREFS_NEED_RELOAD` bootstrap-refetch path
     (theme/language change) and the boolean-prefs defaulting.
   - *Plugins*: `getpluginslist` checkbox list (system plugins
     disabled/checked, per-row version + more-info), `setplugins`
     ("Enable selected" + the classic's reload confirm).
   Deferred (documented in-code as later-phase): profile management
   (`Helpers.Profiles`), the theme CSS customize dialog, the digest
   preview dialog. Verified in a real browser (MCP chrome): personal-data
   save (DB-verified), app-password generate/list/remove (DB-verified),
   password change + login with the new password + revert, a settings
   save (DB-verified `DEFAULT_UPDATE_INTERVAL`), reset-to-defaults
   (overrides wiped, form re-seeded), OTP tab, plugins list, pane-state
   survival, the main shell intact after exit.
5. **Themes (4 remaining) + plugin JS** — visual parity, then the 8
   shipped plugins.
   **DONE** (this branch):
   - *Themes*: no new CSS — the user's classic theme file
     (`tt-rss/themes/<USER_CSS_THEME>`) links in as-is (`<link id="theme_css">`),
     because the React rows/tree reuse the classic class names the theme CSS
     targets; the shell parts re-tint via `html[data-theme]` variable
     overrides. Verified: `night.css` applies the dark palette in the React
     app (all 6 shipped themes work this way).
   - *Plugin JS*: `web/src/plugins.tsx` ports the shipped plugins that
     attach to the article UI — **note** (row note bar + edit dialog,
     `PluginHandler` `editnote`; the row patches in place on save),
     **share** (share dialog with the URL + the "Generate new share URL?"
     confirm + unshare), **af_psql_trgm** (related-articles dialog; an
     empty reply is a valid "no related articles" body),
     **af_zz_vidmute** (mutes all `video` elements after each render),
     **shorten_expanded** (rows ≥ 1.5× window height get an "Expand
     article" prompt), and **toggle_sidebar** (the classic's main-toolbar
     chevron button, toggling the feed pane). The plugin row buttons come
     from the server-rendered view HTML (`buttons`/`buttons_left`), the
     main-toolbar buttons from a new `csrf.json` field
     (`toolbar_plugins` — `HOOK_MAIN_TOOLBAR_BUTTON`); both keep the
     classic `Plugins.*`/`Feeds.open` onclick globals, which
     `installPluginGlobals` routes into the React dialogs. `csrf.json`
     also now carries the user's active plugin list (the gate for the
     ported behaviors, mirroring the classic's per-plugin `<script>`
     loading). Deferred (in-code `TODO(port)`): the hotkey tweaks
     (hotkeys_force_top/noscroll/swap_jk — need the article cursor keys),
     the three plugin prefs surfaces (af_psql_trgm tab, share's
     "Unshare all", …). Verified in a real browser (MCP chrome): toggle
     sidebar, note edit→save→DB, share dialog + URL, related-articles
     dialog, identical surfaces to the classic UI (25/25/25 note/share/
     related), all themes via the shared CSS.
6. **Parity pass + cutover** — `diff_rpc_surface`, browser parity
   (`docs/07`), flip the default docroot, keep the old one served at a
   path for rollback.

## 7. Decisions (2026-10-11)

1. **Target scope**: **v1 first** (phases 0–3: shell, feed tree, headlines,
   dialogs/toolbar + hotkeys) to judge feasibility and feel; full parity
   (phases 4–6) after the v1 verdict.
2. **TypeScript**: **in** (user decision). The new client is written in
   `.tsx` with `strict` mode; it is the only TypeScript in the repo,
   confined to `web/`.
3. **Plugin JS**: **port** the 8 shipped plugins (after v1; small set).
   **Done in phase 5** — the 6 article-attached plugins are ported (note,
   share, af_psql_trgm, af_zz_vidmute, shorten_expanded, toggle_sidebar;
   see the phase 5 entry); the 3 `hotkeys_*` plugins stay deferred — they
   tweak article-cursor navigation, which needs the n/p/r cursor keys (phase
   6 / post-cutover).
4. **Themes at v1**: **one** (light); the other 4 in the parity phase.
   **Superseded in phase 5**: all themes work from the start — the classic
   theme files link in as-is (shared class names), no per-theme CSS needed.
5. **Coexistence**: the React build lives **inside the same docroot** as a
   subdirectory — `/tt-rss/` serves the frozen classic Dojo UI byte-for-byte,
   `/tt-rss/web/` serves the React SPA. Same server, same config, same RPC
   + session; the React client's RPC base is `../backend.php`. Cutover =
   make the base path serve the React app; rollback = delete the dir.

## 8. Retrospective (2026-10-12): React usage + open items

**Branch parked** (user decision 2026-10-12): not merged to main; main
continues without the React port. Any non-React port fixes found during the
phases are listed in §8.3 and tracked in `TODO.txt` for main.

### 8.1 Is the port idiomatic React?

Verdict: **the foundations are idiomatic React 19; the debt is in the
periphery** (verification net + row-render perf), not the architecture.

Kept:
- strict TS, zero `any`, discriminated unions (dialog state), functional
  `setState`, seq-based stale-response handling (30× `useCallback`, real
  effect dep arrays)

Parity pragmatism (spec-driven, **not** laziness — the classic UI is the
spec and it emits server-rendered HTML):
- 11× `dangerouslySetInnerHTML` — article content, dialog bodies,
  empty-state boxes and plugin buttons arrive pre-rendered from the backend
  (which the PHP emits); re-parsing them into React elements would be
  re-implementing PHP
- the `window.Plugins` / `window.Feeds` globals — the server-rendered
  `onclick="Plugins.Note.edit(71)"` attributes reference them; the contract
  is the HTML
- post-render DOM passes (vidmute, shorten) — a direct port of the classic's
  `HOOK_ARTICLE_RENDERED` chain (equally imperative in Dojo)
- module-level bootstrap state in `api.ts` (csrf/theme/plugins) —
  fetched-once config, not reactive state

Real debt (ordered):
1. **No tests, no lint** — 4k lines verified by hand only (the backend has
   689 tests); a `react-hooks` eslint pass would have caught the `#notify`
   sizing bug and the missing `flat` body class sooner
2. **No `React.memo` + per-row closures + an unbounded accumulating
   article buffer** (infinite scroll appends; every state change re-renders
   all rows) — fine at 30 rows, degrades at 1000s; fix = `memo(Row)` +
   stable per-id callbacks, measure before considering virtualization
   (virtualizing changes scroll semantics the classic relies on)
3. **`HeadlinesCtrl` god object** (~30 fields from `useHeadlines`) — works,
   but every consumer re-renders on any field change; "works, watch it"
4. **No `<StrictMode>`** — dropped early (dev double-fetch); cheap to re-add
   behind a flag

Opportunities, low urgency: view-level code splitting (`React.lazy` for
`prefs.tsx` — single 286 kB bundle total), `useReducer` for the buffer
(once test-covered), Suspense (only alongside lazy).

Suggested increment order if the branch is revived: fix the `#notify`
sizing bug → `memo(Row)` + measure → eslint → vitest for the pure logic
(`api.ts` encoding, `i18n`, tree normalization) → `useReducer` → code-split
prefs.

### 8.2 Unacted "decisions to revisit" (per-phase, consolidated)

Phase 2:
- sticky headers, score UI, tags/labels editing, enclosures, vfeed grouping,
  three-panel `.hl` view mode — the classic's row extras, not the core loop
  (notes, hotkeys and enclosures-buttons arrived later via phases 3/5)

Phase 3:
- the article-cursor keys (n/p/r) — the app tracks the active article by
  click only; the 3 `hotkeys_*` plugins block on this too

Phase 4:
- profile management (`Helpers.Profiles`), the theme CSS-customize dialog,
  the digest preview dialog — the only prefs extras not covered
- the reset flow toasts the raw `PREFS_NEED_RELOAD` string — kept because
  that is exactly what the classic does
- form fields carry no `id`/`aria-label` — same shape as the classic; a
  cheap a11y pass is possible if it matters

Phase 5:
- `shorten_expanded` shortens via CSS max-height instead of the classic's
  `.content-shrink-wrap` DOM manipulation — same visible behavior, less
  code; trivially swappable for byte-parity
- the 3 `hotkeys_*` plugins + the plugin prefs surfaces (af_psql_trgm tab,
  share's "Unshare all" prefs section) — in-code `TODO(port)`

Server (applies to main too):
- index-less directories (e.g. `/tt-rss/themes`) answer 404, not Apache's
  301→403 — kept deliberately; only directories **with** an `index.html`
  get the trailing-slash 301 (`719422e`)

### 8.3 Non-React port fixes on this branch — land on main

Found while verifying the React UI; they are backend fixes independent of
the React code. Tracked in `TODO.txt`.

1. `Pref_Feeds::getfeedtree` honored the `search` param (PHP
   `get_category_items` parity) — `5568a62`, `crates/ttrss/src/feeds.rs`
2. feed-update tsvector language fallback now uses the owner's
   `DEFAULT_SEARCH_LANGUAGE` pref before `simple` (PHP RSSUtils.php:381-384)
   — `5568a62`, `crates/ttrss/src/updates.rs` + regression test in
   `crates/ttrss/tests/fetch_one_feed.rs`
3. `UserHelper::authenticate` parity: the stored auth module is the
   **lowercased** plugin class name — `e985aa2`, `crates/ttrss/src/auth.rs`
4. (optional, server-wide, not React-specific) the static handler 301s a
   directory URL without a trailing slash to the slashed form (Apache
   `mod_dir` parity; also fixes the classic's asset dirs) — `719422e`,
   `crates/ttrss/src/http.rs`
