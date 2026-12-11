# Notebook

A Markdown notes app for Obsidian-style vaults. Ready for self-hosting.

Read and edit your notes from a browser with a Live Preview editor, and let agents
read them over MCP. Your `.md` files stay the source of truth: every edit is
written straight back to them, and text you did not touch is never rewritten.

**Personal project**: This is completely vibe coded for my own personal use. I won't be accepting feature requests or PRs. You're welcome to fork it and make it your own.

![Notebook](docs/screenshot.png)

## Installation

### Docker

```zsh
docker run -it \
  -p 127.0.0.1:8080:8080 \
  -v ~/notes:/vaults/notes \
  -e NOTEBOOK_VAULTS=notes=/vaults/notes \
  ghcr.io/danielfrg/notebook:latest
```

- Open [http://localhost:8080](http://localhost:8080)
- The container runs as UID/GID 65532 unless told otherwise; its user needs write access to the mounted vault
- The root filesystem can be read-only: the app writes nothing outside the vaults

Published images support Linux AMD64 and ARM64. `latest` tracks `main`.

### Standalone

Build the frontend assets and the release binary with `just build` (see
[Development](#development)), then run it from the repository, where `public/` and
`resources/` are:

```zsh
NOTEBOOK_VAULTS=notes=$HOME/notes SERVER_PORT=8080 ./target/release/notebook
```

Open [http://127.0.0.1:8080](http://127.0.0.1:8080).

## Usage

A vault is a folder of Markdown notes. List one or more in `NOTEBOOK_VAULTS` as
`name=/path`, separated by commas. A name starts with a lowercase letter or digit,
may also contain `_` and `-`, and is at most 32 characters.

Live Preview renders notes immediately when opened and reveals Markdown markers
at the cursor while the editor is focused; `Mod-e` switches
to Source mode. Changes save automatically, and a note that changed on disk in the
meantime shows a conflict instead of being overwritten.

Use the **+** menu beside search to create a note or folder. A note or folder's actions
menu offers rename and delete; delete moves it to the vault's hidden `.trash`.
If a note changes on disk, choose **Load disk version** or **Overwrite**. If it
disappears, **Save as new note** keeps the editor text under a name you choose.

Search the current vault from the sidebar. `Mod-o` opens the quick switcher,
`Mod-p` opens commands, `Mod-Shift-f` focuses search, and `Mod-s` saves now
(`Mod` is Command on macOS or Control elsewhere). `[[wikilinks]]` resolve across
the vault; Command/Control-click follows a link. Local image embeds render in
Live Preview; remote images remain links. Tables remain Markdown text.

### Appearance

The theme control switches between dark, light, and system appearance, and the app
starts in dark until a choice is saved. The look comes from the shared design
system (the Cadence theme on ui-sdk). `resources/js/design-system/` is synced from
that repo and is never edited by hand.

### MCP

Agents can read notes through the MCP endpoint at `/mcp` (Streamable HTTP).
Tools: `list_vaults`, `list_tags`, `list_notes`, `get_note`, and `search_notes`.
`list_tags` returns the tags used by visible notes and per-tag note counts.
`search_notes` accepts an optional `tag` alongside its keyword query, so an
agent can narrow a text search to a topic; nested tags count (for example,
`project` matches `project/alpha`).

The write tools `create_note`, `update_note`, and `append_to_note` exist only with
`NOTEBOOK_MCP_WRITE=true`, and never in read-only mode. Hide paths from every MCP
tool with `NOTEBOOK_MCP_EXCLUDE`, for example `notes:transcripts,notes:Private/**`.

MCP only accepts requests addressed to localhost. Behind a proxy, set
`NOTEBOOK_MCP_ALLOWED_HOSTS` to your public hostname.

### Security

There is no authentication: anyone who can reach the service can read and edit every
vault, so run it on a trusted network or behind an authenticated proxy.
Hidden paths and symlinks are inaccessible. MCP sees every visible note unless
excluded with `NOTEBOOK_MCP_EXCLUDE`; exclusions apply only to MCP.

## Configuration

| Variable                     | Default                                         |
| ---------------------------- | ----------------------------------------------- |
| `NOTEBOOK_VAULTS`            | required: `name=/path` entries, comma separated |
| `NOTEBOOK_READONLY`          | `false`                                         |
| `NOTEBOOK_MCP_WRITE`         | `false`                                         |
| `NOTEBOOK_MCP_EXCLUDE`       | unset (MCP can read every visible note)         |
| `NOTEBOOK_MCP_ALLOWED_HOSTS` | unset (MCP allows localhost only)               |
| `SERVER_HOST`                | `127.0.0.1` (the image sets `0.0.0.0`)          |
| `SERVER_PORT`                | `8000` (the image sets `8080`)                  |
| `APP_KEY`                    | unset (a key is made at startup)                |

Settings that cannot be read, or a vault that is not there, stop the app from starting.
Liveness is `/healthz`; readiness is `/readyz`. Both answer on any host.

The JSON API is under `/api/vaults`. A request that changes something needs the header
`X-Notebook: 1`, and a JSON body if it has one.

## Development

Requires Rust 1.99 or newer, Node 26, pnpm 10, and just.

Create a local configuration and vault once:

```zsh
cp .env.example .env
mkdir -p vaults/notes
just install
```

Start the app server and the Vite dev server together:

```zsh
just dev
```

Open [http://localhost:8000](http://localhost:8000). The server restarts when the Rust
code changes and the page reloads when the frontend does. Run `just check` before
sending changes. See `AGENTS.md` for project structure and conventions.

## Build

```zsh
just build
```

```zsh
just smoke
```

The smoke check builds the container image and runs it the way it is deployed: a
read-only root, not root, and a temporary synthetic vault mounted. It verifies the page
and its assets, API writes and revision conflicts, exact BOM/CRLF preservation, the write
guard, MCP exclusions and write tools, the files left on disk, restart persistence, the
trash, another user id, read-only mode, and a graceful stop. It requires Docker, Python 3,
and curl. GitHub Actions runs this check on AMD64 and ARM64 before publishing to GHCR.
