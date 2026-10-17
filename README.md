<p align="center">
  <img src="ttrss-rust.png" alt="ttrss-rust" width="200">
</p>

# ttrss

A drop-in replacement for the [tt-rss](https://github.com/tt-rss/tt-rss)
(Tiny Tiny RSS) server, written in Rust.

This is the **server side**:

- the web application (login, feed tree, headlines, article view,
  preferences, plugins)
- the full JSON API used by third-party clients
- OPML import/export
- the background feed updater

The frontend is **not** re-implemented; the official Dojo/JS frontend is
served byte-for-byte from the frozen PHP reference in [`tt-rss/`](tt-rss/).

## Why this exists

This project is an experiment to see how well a local LLM can port a
complicated legacy PHP codebase to Rust.

I have used the original PHP tt-rss for many years. Since tt-rss is in
maintenance mode now, I spent some time evaluating alternatives, not
knowing if tt-rss would continue to get updates, and always came back to
tt-rss. However, I was not crazy about PHP or the
multi-container architecture (nginx + apache/fpm + updater daemon), so I
figured: why not rewrite it in a modern language and have the LLMs do all
the hard work?

The port was done by Qwen 3.8 27B, running entirely on one consumer GPU
(an RTX 3090, 24 GB VRAM). I know neither PHP nor Rust and wrote no lines
of either; my role was steering and architectural simplification, with the
LLM and harness doing all the heavy lifting. The port went so well that
the experiment has become my daily driver for reading feeds.

The artifacts from the port are documented in [`docs/`](docs/) in
chronological order (milestone planning, research, audits).

The result is a **single Rust process** that keeps everything else intact:

- **One container** replaces the official stack's nginx + PHP-FPM + updater
  services (the feed updater runs in-process).
- **The same database schema**: fresh installs write the stock
  `schema.sql`, and existing installs can be **migrated in place** (below).
- **A verifiable port, not a rewrite**: the upstream PHP codebase is vendored
  as a git submodule and acts as the frozen specification. The test suite is
  a superset of the PHP reference's unit and integration tests, each ported
  1:1, plus new coverage written for the port itself (1,600+ tests in total,
  plus a Playwright e2e golden path).

## The setup

- **Model:** Qwen 3.8 27B, running entirely locally
- **Throughput:** 262k context, 30-60 tokens/s decode
- **Inference:** llama.cpp, plus forks tuned for 24 GB cards (club-3090,
  llamampere, …)
- **Harness:** [pi](https://pi.dev), a minimal coding agent
- **Hardware:** Nvidia RTX 3090 (24GB VRAM)
- **My role:** steering, review, decisions, zero hand-written code

## Quickstart (Docker)

The recommended deployment is a single image + a two-service compose stack
(app + Postgres):

```sh
git clone <this-repo>
cd <repo>/docker
cp .env.example .env      # at minimum: HTTP_PORT, TTRSS_DB_PASS
docker compose up -d
docker compose logs app   # the admin password is printed on first boot
```

Open `http://localhost:<HTTP_PORT>/`, log in as `admin` (password from the
logs; set `ADMIN_USER_PASS` to pin one), add a feed; it updates by itself (the
updater runs in-container). All configuration lives in that `.env`
(base URL, plugins, log level; see `.env.example` for the full list).

## Take it for a spin with your existing data

Import your existing tt-rss database into this deployment. You will need
the source's host, port, database name, user, and password, and the source
must be reachable from this deployment. The source database is left
untouched:

```sh
docker compose exec app ttrss importdb
```

When it finishes, run `docker compose restart app`. Source credentials are
remembered (mode 0600) so re-runs are one keystroke. Details in
[`docker/README.md`](docker/README.md).

## Feature parity

The stock tt-rss server surface is fully ported:

- The complete **external JSON API** that third-party clients speak
  (tt-rss-android, News-App, …)
- The complete **internal backend RPC** the Dojo frontend drives: feed
  tree, headlines, article view, search, counters, catchup, prefs,
  filters, labels, user administration, system settings
- **All 18 first-party plugins** on the same hook contract
  (auth_internal, auth_remote, note, nsfw, share, bookmarklets, the
  article filters, hotkeys, …)
- **i18n** across all 37 bundled gettext locales, resolved per-request on
  every surface (shell, API, plugins)
- OPML import/export, TOTP, app passwords, access keys (syndication),
  media disk-caching, digest rendering

Deliberately **not** (yet) ported. A short, honest list; the full audit
lives in [`docs/18`](docs/18-php-port-gap-scan.md):

- the `update.php` CLI subcommand surface (the functionality is reachable
  elsewhere: automatic schema migration at startup, web OPML, the
  in-process updater, `ttrss users` / `importdb` verbs)
- the web `dbupdate` (in-browser schema updater): the server migrates the
  schema automatically at startup
- a handful of PHP `Config` knobs (13 deliberate omissions + 3 capability
  drops, itemized in the gap scan)

## Development

`make` (or `make help`) lists every target. The essentials:

```sh
make bootstrap   # initialize the tt-rss reference submodule (fresh clone)
make test        # the full workspace test suite
make e2e         # the Playwright golden path (fresh Docker stack)
make image       # build the Docker image
make php-sync    # report tt-rss upstream commits since the pinned pin (docs/21)
```

## Layout

| Path | Contents |
|---|---|
| `crates/ttrss` | the server (library + binary) |
| `crates/test-db` | stable schema + fixtures for the integration tests |
| `crates/harness` | the retired record/replay harness (kept, unwired) |
| `docker/` | the Docker image + compose stack (`Dockerfile` at the repo root) |
| `e2e/` | the Playwright end-to-end golden path |
| `oracle/` | the retired PHP oracle (parity validation during the port) |
| `docs/` | plans, research, audits |
| `tt-rss/` | the upstream PHP reference (git submodule, the spec) |

## License

The Rust port is licensed under **GPL-3.0-or-later** (see `LICENSE`). The
frozen PHP reference in `tt-rss/` remains under its own upstream license
(GPLv3, `tt-rss/COPYING`).
