# Agent Instructions

Notebook is a self-hosted multi-vault Markdown notes app.
A full-stack Laravel for Rust application serves a JSON API, an MCP endpoint and one
Inertia + Svelte 5 + TypeScript page whose CodeMirror 6 editor reads and writes the notes
straight from the vault directories.

Read `PRODUCT.md` for user intent and `DESIGN.md` before changing the frontend.

The `README.md` and `justfile` own setup and usage.
They are written for humans: avoid big restructures, but update them when changes are user facing.

## Project Layout

- `src/app.rs`: application configuration (`Application::configure()`): the `Notebook` service, routing and middleware.
- `src/config/notebook.rs`: the app's own settings (`NOTEBOOK_*`) and what they mean. The listen address is the framework's `SERVER_HOST` and `SERVER_PORT`.
- `src/notebook.rs`: the vaults one instance serves, opened once, with the settings the API and MCP share.
- `src/vault/`: all file access and the in-memory search snapshot, free of the framework. `mod.rs` (a vault, opened as a capability so nothing reaches outside it), `paths.rs`, `notes.rs` (read, save, create), `entries.rs` (folders, moves, trash, images), `list.rs` (the walk and the listing), `cache.rs` and `search.rs` (the snapshot and search), `frontmatter.rs` and `yaml.rs` (properties and tags), `fold.rs`, `casefold.rs` and `glob.rs` (text folding and exclude patterns), `time.rs`.
- `src/routes/`: `api.rs` (the probes and `/api`; no session, no CSRF), `mcp.rs` and `web.rs` (the page).
- `src/http/handlers/`: `api/` is the JSON API, one module per resource; `mcp.rs`; `probes.rs`; `shell.rs` renders the page.
- `src/http/`: `mod.rs` (the shapes of answers: JSON, problem JSON, plain text), `body.rs` (request bodies and the JSON checks), `query.rs`, `files.rs` (images with byte ranges and conditional requests), `url.rs` (URLs as the host and origin rules read them).
- `src/http/middleware/`: `front` (the write guard of the API, unclean paths, the answers for unknown paths and methods, the headers every answer carries) and `protect_mcp` (the host and origin policy of `/mcp`).
- `src/mcp/`: `mod.rs` answers JSON-RPC messages (stateless, one answer per POST), `tools.rs` holds the tools, `schema.rs` checks their arguments, `tools.json` their definitions.
- `src/go.rs`: JSON and text as Go wrote them, so answers keep their bytes.
- `resources/js/pages/App.svelte`: the one page, with its own router over the location hash; `resources/js/components/` and `resources/js/lib/` (the editor in `lib/editor/`, the state in `lib/state/`) hold the rest. `resources/css/`: `app.css` and `editor.css`.
- `tests/fixtures/go/`: what the Go app this one replaced answered for invented vaults: paths, folding, frontmatter, tags, globs, queries, snippets, settings, and every HTTP and MCP exchange with the files left on disk after each one. `tests/logic.rs`, `tests/settings.rs` and `tests/exchanges.rs` compare this app with those files; keep them passing rather than editing the files. See the commit that added them for the code that wrote them.
- `tests/vault.rs`, `tests/pages.rs`: behavior the recordings do not reach. Tests never read `.env` or a real vault (`src/testing.rs`): they put a notebook over vaults of their own in the container with `app.swap(..)`.

## Behavior Invariants

- The Markdown files are the source of truth. There is no database, persistent
  index, embeddings, or note cache; search uses an in-memory snapshot refreshed by
  size and modification time at most every 2 seconds.
- Never rewrite text the user did not edit. Opening a note and saving it without
  edits must not change the file: the editor document is exactly the file text,
  the line separator (LF or CRLF) and BOM are preserved, and content is never
  truncated or re-encoded. A parser or rendering limit may look raw; it must never
  alter the file.
- Writes are atomic and revisioned. The revision is the lowercase hex SHA-256 of
  the file bytes; saving requires the revision the editor loaded, and a mismatch is
  a conflict that writes nothing. Write a hidden temp file in the same directory
  (`.<name>.<8 hex digits>.tmp`, with the permission bits of the note), sync it, then
  rename it over the target. New notes are `0644` and new folders `0755`. Rename and
  move never overwrite; delete moves the entry to `.trash/` inside the vault.
- Any path component starting with `.` is hidden and inaccessible, and symlinks are
  never listed or followed. File access stays confined to the vault root: a vault is
  opened as a directory capability (`cap-std`), and every component of a path is
  checked. A note is a UTF-8 `*.md` file of at most 2 MiB.
- Mutating API requests need `X-Notebook: 1`, a same-host `Origin` if present,
  `application/json` when they have a body, and at most 4 MiB.
  `NOTEBOOK_READONLY=true` answers 405 to all of them. The guard runs before a route
  is looked for and reads the body itself (`front`).
- The API's routes, statuses, JSON and problem JSON are what other programs know:
  the recorded exchanges hold them to the byte. Unknown paths and methods are plain
  text, as the Go router answered them; there is no CORS and no generated API
  documentation.
- MCP is read-only by default. Write tools exist only with `NOTEBOOK_MCP_WRITE=true`
  and never in read-only mode, and they use the same validation as the HTTP API.
  `NOTEBOOK_MCP_EXCLUDE` hides paths from every MCP tool; excluded paths behave as
  not found. Errors are short and never expose filesystem paths. MCP answers only on
  localhost and `NOTEBOOK_MCP_ALLOWED_HOSTS`, and refuses a request whose `Origin` is
  another site.
- The app keeps its own host rules instead of the framework's trusted hosts: the page,
  the API and the probes (`/healthz`, `/readyz`) answer on any host, as probes arrive by
  address. It keeps no session: the page sets no cookie.
- Settings that cannot be read, an exclude that is not a pattern and a vault that is not
  there stop the app from starting.
- Times in answers are UTC. `APP_KEY` is optional: nothing is encrypted with it that must
  outlive the process.

## Commands

Run the `just` recipes from the repo root:

- `just install`: install the frontend dependencies.
- `just dev`: the app server and the Vite dev server, restarting on changes (`pnpm dev`).
- `just check`: `cargo fmt --check`, clippy, the Rust tests, `pnpm check` (oxfmt, oxlint), `pnpm types:check` and the frontend unit tests.
- `just build`: build the frontend assets and the release binary.
- `just image` / `just smoke`: build the container image and run `scripts/container-smoke.sh` against it, the way it is deployed: read-only root, not root, a vault mounted.
- Run one Rust test file with `cargo test --test exchanges`; app commands with `laravel <command>` (for example `laravel route:list`), or `cargo run -- <command>` without the `laravel` CLI.
- The app uses pnpm; where the bundled skills or framework docs say `npm run <script>`, use `pnpm <script>`.

## Conventions

- Check the installed framework docs first. Never guess Laravel for Rust APIs from Laravel PHP or other Rust frameworks: use the `writing-laravel-rust-apps` skill to locate and read the exact Markdown docs for the installed `laravel-rust` version.
- Check sibling files before adding new code and match the application's existing patterns.
- Keep handlers lean and resource-oriented, one module per resource; file work runs through `http::blocking`.
- `src/vault` owns every touch of the disk. Handlers and MCP tools are thin adapters over it and never build filesystem paths themselves.
- Write expressive, direct, idiomatic Rust. Use comments sparingly: only for a non-obvious *why*.
- Keep tests focused on app behavior, over invented vaults made for the test.

## Frontend Conventions

- `DESIGN.md` owns the layout and interaction rules; read it before changing the frontend.
- The server renders one Inertia page, `App`, at `/`. `resources/js/app.ts` mounts it itself: the app keeps its own router over the location hash and reads and writes the JSON API with `fetch`, so Inertia's client router is not loaded.
- The frontend uses ui-sdk (`@ui-sdk/core` and `@ui-sdk/svelte`, pinned exactly) with the Cadence theme.
  `resources/js/design-system/` is synced from the shared design-system repo: never edit it by hand.
  Change it there and run its sync, then commit the result here.
- `resources/js/app.ts` imports the synced design-system CSS first, then `app.css`, then `editor.css`, so app rules win ties with the theme; prefer tokens and class selectors over `!important`. `app.css` holds only layout and notebook-specific pieces and uses theme tokens, never palette values. There is no `palette.css` in this app.
- `vite build` also writes `resources/views/preferences.html`, the script the root view includes so a saved color scheme never flashes the default.
- Helpers imported by unit tests (`resources/js/lib/**/*.ts`) import each other with relative paths and the `.ts` extension, so `node --test` can load them.
- Formatting and linting are oxfmt and oxlint (`pnpm check`), with their configuration in `.oxfmtrc.json` and `.oxlintrc.json`.

## Deployment

- A push to `main` runs the GitHub Actions workflow against the exact commit, checks it,
  builds the image per architecture and publishes `sha-<commit>` and `latest` tags to the
  project's GHCR package. Run `just smoke` locally before deploying.
- The image is distroless, runs as a non-root user (any user id works) with a read-only
  root, and listens on `0.0.0.0:8080`. It needs no volume of its own: mount each vault and
  name it in `NOTEBOOK_VAULTS`. Mount ownership must allow the container's user to create
  folders and atomically replace files.
- Deployment manifests are maintained outside this repository.
- Health: `/healthz` answers `ok`; `/readyz` answers `ok` while every vault directory is
  the one that was opened.

## Skills

Load the relevant skill under `.agents/skills/` when working on these areas:

- `writing-laravel-rust-apps`: locating version-matched framework docs, application structure, resource handlers and Rust style.
- `testing-laravel-rust-apps`: writing feature tests and swapping services.
- `inertia-frontend`: Inertia v3 pages, shared props and Vite assets (this app uses Svelte).
- `upgrading-laravel-rust`: upgrading `laravel-rust` and applying the changes from its bundled `docs/upgrade.md`.
