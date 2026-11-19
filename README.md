# claude-archiver

Archives [Claude Code](https://claude.ai/code) conversations and plan files to a local SQLite database for search, analysis, and long-term storage.

## What it does

Claude Code stores conversations as `.jsonl` files under `~/.claude/projects/`. This tool scans those files, parses the messages and events, and writes them into a structured SQLite database. Plan files (`~/.claude/plans/*.md`) are also archived with full revision history.

### Database schema

| Table | Contents |
|---|---|
| `projects` | One row per project slug; with the `upstream` feature also `repo_id` (root commit hash) and `repo_remote` |
| `sessions` | One row per conversation, with AI-generated title and start time |
| `messages` | Every message (human and assistant), with token counts and API `message_id` |
| `raw_events` | Unrecognised event types stored verbatim as JSON, one row per distinct `(session, type, json)` (repeats of an identical line are not counted) |
| `plan_files` | Plan file revisions keyed by `(origin, slug, mtime)` |
| `processed_files` | Tracks which `.jsonl` files have been ingested (by mtime) |
| `memory_files` | Memory file revisions keyed by `(origin, scope, name, mtime)` |
| `push_state` | Per-upstream push cursors (`upstream` feature) |

## Installation

```sh
cargo install --path .
```

Requires Rust 1.85+ (edition 2024).

## Usage

### One-shot

```sh
claude-archiver
```

Scans `~/.claude/projects/`, archives any new or changed sessions, then exits.

### Watch mode

```sh
claude-archiver --watch 30
```

Polls continuously, starting at 30-second intervals. After 5 consecutive polls with no changes, the interval grows using a Fibonacci-like back-off (each new interval = previous two intervals summed), up to a maximum idle interval (default 20 minutes). The interval resets to the base immediately when a change is detected.

With `--watch 60`, the progression looks like:

| Idle poll | Interval |
|---|---|
| 1–5 | 60s |
| 6 | 120s |
| 7 | 180s |
| 8 | 300s |
| 9 | 480s |
| 10 | 780s |
| 11+ | 1200s (capped) |

```sh
claude-archiver --watch 10 --max-idle-interval 600
```

### Token usage stats

```sh
claude-archiver stats                      # per model
claude-archiver stats --by day --since 2026-11-01
claude-archiver stats --by hour --since 2026-09-18 --until 2026-09-19   # --until is exclusive
claude-archiver stats --by project         # or: model, day, hour, project, session
```

Claude Code writes one line per content block and repeats the same `usage` on every line of an API response, so a plain `SUM` over `messages` overcounts. `stats` deduplicates by the API `message_id` (taking the max of each counter) and skips `<synthetic>` messages.

Rows archived before `message_id` existed have it as `NULL` and are counted as-is (too high); `stats` warns when any exist. To fix them:

1. Back up the database.
2. `claude-archiver --force` backfills the real id from source files that still exist on disk (Claude Code deletes old transcripts after its retention period).
3. `claude-archiver backfill-message-ids` assigns `legacy:` ids to the remaining rows, treating rows of one session with the same model and usage counters as one response. This is a heuristic: it can merge two different responses with identical counters (1 in ~7,800 in testing) and cannot dedup copies of history across forked or resumed sessions.

A later `--force` replaces a `legacy:` id with the real one when the source file is still available.

### Web dashboard

The dashboard is behind the `web` Cargo feature, which is enabled by default. To build without the web server (and its `axum` dependency), use `cargo install --path . --no-default-features`.

```sh
claude-archiver serve                      # http://127.0.0.1:8787/
claude-archiver serve --bind 127.0.0.1:9000
claude-archiver --watch 60 serve           # archive every 60 s and serve the dashboard
```

With `--watch`, the archive loop (same back-off as watch mode, and the same `--source`, `--project`, `--subagents`, `--force` and `--max-idle-secs` flags) runs in the same process as the server, so the dashboard stays current. Ctrl-C stops both; a failed bind stops the watcher too. Without `--watch`, `serve` only reads the database.

It shows the same deduplicated numbers as `stats`. Pick what you want to see with the metric chips: **Total input** (input + cache write + cache read, i.e. every token sent to the model), **Output**, and optionally uncached **Input**, **Cache write**, **Cache read** and **Responses**. The choice drives the summary tiles, the line charts and every table's columns. Each selected metric gets its own line chart with a shared time axis and a synchronized hover tooltip (the metrics differ by orders of magnitude, so they are not plotted on one axis). Group by day, week or month; the range can be 7/30/90 days or all time; the per-model and per-project tables have sortable columns. "View as table" shows the charted periods as a table. The selection is kept in the URL hash, so a view can be bookmarked or shared. **Click a point on the chart** (or a date in the table view) to see what happened in that day, week or month: the sessions that used the tokens (AI title, project, time span, selected metrics), a per-project breakdown and, for a single day, an hourly chart. A drilled-down day is part of the URL too (`#…&d=2026-09-18`). **Read a conversation:** click a session's title in the drill-down to open it. Your prompts and Claude's replies are shown in order with each response's time, model and token counts; tool calls and results are collapsed one-liners you can expand, thinking is hidden until you tick **Thinking**, and a search box filters the whole session. Long sessions load 200 messages at a time (**Load more** / **Load all**); very large tool outputs are cut and can be expanded with **Truncated — show full**, and images load on demand. Text is always shown escaped, never as HTML. Back returns to the dashboard; an open conversation is part of the URL (`#…&s=<session id>`). Subagent sessions are only shown if they were archived with `--subagents`. Messages are shown in time order, so branches created by rewinding a conversation appear interleaved.

There is no authentication and the dashboard exposes **full conversation contents** (prompts, code, tool output), so keep `--bind` on a loopback address (a warning is logged otherwise). The page is embedded in the binary and loads nothing from the network.

### Upstream server (several machines, one archive)

The `upstream` feature adds a central ingest server and a push option, so archivers on several machines can feed one shared archive. It is opt-in (it pulls in an HTTP client and the PostgreSQL driver): `cargo install --path . --features upstream`.

**Which database?** Use **PostgreSQL** for the upstream server: it handles many concurrent writers, and you can back it up and query it with the usual tools (`pg_dump`, `psql`). Use **SQLite as the backup**: every machine keeps its own complete local SQLite archive, and pushing only reads it (the only thing written locally is a push cursor), so the local files remain an independent copy if the server is ever lost. A SQLite-backed upstream (omit `--database-url`) also works and suits a single small installation.

```sh
# on the server: a shared token (16+ characters), kept out of the process list
openssl rand -hex 32 > ~/.config/claude-archiver-token && chmod 600 ~/.config/claude-archiver-token

# PostgreSQL (recommended); the URL holds the password, so pass it via the environment
export ARCHIVER_UPSTREAM_DATABASE_URL='postgres://archiver:secret@127.0.0.1/archive'
claude-archiver upstream --token-file ~/.config/claude-archiver-token   # 127.0.0.1:8788

# SQLite instead
claude-archiver --db /srv/archive.db upstream --token-file ~/.config/claude-archiver-token

# on each machine: archive locally as usual, and also push
claude-archiver --watch 60 --push-url https://archive.example.com --push-token-file ~/.config/claude-archiver-token --origin laptop
```

- **Same project or not?** A project slug is only the working-directory path, so it cannot decide that. With the `upstream` feature the archiver records each session's `cwd` and asks git for the repository's **root commit hash** (the same in every clone, fork and worktree, at any path, on any machine); the `origin` URL, with any credentials removed, is stored as a label. The upstream merges projects with the same root commit into one, even when the slugs differ (the first slug seen becomes its name). Projects that **cannot be identified** (path no longer exists, not a git repository, a repository with no commits, a shallow clone, or archived before this feature) are never merged: they are kept per machine as `<origin>:<slug>`. Two different repositories that share a slug stay apart (`-path~<first 8 of the hash>`). When an identity is found later, the already-pushed sessions of that project move to the merged one on the next push.
- Identity is looked up while a project's session files are archived and it has none yet, so a project that was not a repository (or whose path was missing) when first archived is re-checked the next time one of its sessions changes, or when you run once with `--force`. A root-commit lookup uses `git`, which must be on `PATH`.
- The schema is created automatically (`migrations_pg/` for PostgreSQL). The server only listens for `POST /api/ingest` (bearer token) and `GET /healthz`.
- The server speaks plain HTTP and the token and conversations travel in it, so keep `--bind` on loopback and put a TLS reverse proxy in front (for nginx set `client_max_body_size 256m;`). The client warns when `--push-url` is plain `http://` to a non-loopback host.
- `--origin` (default: the host name) is recorded on sessions, plan revisions and memory revisions so machines can be told apart. It is a label sent by the client; all machines share one token, so it is not authenticated.
- A push is incremental and idempotent: progress is kept per upstream URL and advanced only after the server acknowledged a batch, a failed push is retried on the next poll (in one-shot mode it makes the command exit with an error), and re-sending a batch never creates duplicates. Messages are keyed by uuid, so the same session pushed from two machines merges.
- A session title, or a message id, that changes on an already-pushed row is only sent again once that session gets a new message.
- **Limits:** `serve` and `stats` read SQLite only. With a SQLite upstream, run them against its file (`claude-archiver --db /srv/archive.db serve`); with PostgreSQL, query the tables with SQL for now (they mirror the SQLite schema, timestamps included as text). The dashboard is deliberately not part of the ingest server, which is the only thing you should expose beyond loopback.

### Options

| Flag | Default | Description |
|---|---|---|
| `--db PATH` | `~/claude-archive.db` | Path to the SQLite database |
| `--source PATH` | `~/.claude/projects/` | Root directory to scan for `.jsonl` files |
| `--project SLUG` | _(all)_ | Only process a single project |
| `--force` | false | Re-process files even if mtime is unchanged |
| `--watch SECONDS` | _(disabled)_ | Enable watch mode with this base interval |
| `--max-idle-interval SECONDS` | `1200` | Maximum poll interval when idle (watch mode only) |
| `--push-url URL` | _(disabled)_ | Also push to this upstream server (`upstream` feature) |
| `--push-token-file PATH` | _(env `ARCHIVER_PUSH_TOKEN`)_ | File holding the upstream token |
| `--origin NAME` | host name | Machine name recorded upstream |

### Logging

Log level is controlled via the `RUST_LOG` environment variable:

```sh
RUST_LOG=debug claude-archiver --watch 30
```

## License

[![](https://www.gnu.org/graphics/agplv3-155x51.png)](https://www.gnu.org/licenses/agpl-3.0.txt)

Copyright (C) 2026 KunoiSayami

This program is free software: you can redistribute it and/or modify it under the terms of the GNU Affero General Public License as published by the Free Software Foundation, either version 3 of the License, or any later version.

This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License along with this program. If not, see <https://www.gnu.org/licenses/>.
