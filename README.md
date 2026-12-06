# Skilvella

[日本語](README.ja.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md) | [한국어](README.ko.md) | [Español](README.es.md) | [Français](README.fr.md) | [Deutsch](README.de.md) | [Português (Brasil)](README.pt-BR.md)

A local app that organizes `SKILL.md` files in your browser and loads only the skills you need through MCP, with just three MCP tools.

Search, edit, tag, publish, and restore skills, with conflict and error checks. Windows, macOS, and Linux.

## Getting started

Run [SkilvellaApp-win-Setup.exe](https://skilvella.kagayoi.com/SkilvellaApp-win-Setup.exe). Or get [Windows x64](https://skilvella.kagayoi.com/portable/Skilvella-windows-x86_64.zip) or [Mac Apple Silicon](https://skilvella.kagayoi.com/portable/Skilvella-macos-aarch64.tar.gz). Verify packages with [`SHA256SUMS.txt`](https://skilvella.kagayoi.com/portable/SHA256SUMS.txt); portable versions up to 1.1.8 need one manual download. Setup starts at sign-in; quit an old ZIP version from its tray icon before installing. For Linux or source builds, see the [development guide](docs/DEVELOPMENT.md).

Open [http://127.0.0.1:7465/](http://127.0.0.1:7465/) or click the tray / menu bar icon (right-click for "Check for updates", "Restart service", "Quit"). Use `--no-tray` without a display.

## Managing your library

Folders are on the left, skills on the right. On first launch `~/.agents/skills`, `$CODEX_HOME/skills`, or `~/.codex/skills` is registered. "+ Add folder" registers a folder as is; files are never moved, and overlapping folders are refused. `SKILL.md` is found recursively (skipping links, `.git`, `node_modules`, `target`, `.work`). If you move a folder, use "Change folder location"; "Stop managing" never deletes files.

New readable skills are published to MCP; change it in the "Status" column. Edits save to the real file, and external edits are watched. Fix problems from "Read errors". Missing skills keep their registrations under "Missing".

<a id="app-updates"></a>

## App updates

Setup checks at startup and every 24 hours and applies updates at the next start; turn it off under "Settings" → "App updates". Portable Windows/Mac versions update with "Install update" after SHA-256 verification and restart with the same arguments; reconnect MCP clients.

<a id="mcp-connection"></a>

## MCP connection

Register `http://127.0.0.1:7465/mcp` with a Streamable HTTP client (read-only).

| Tool | Purpose |
| --- | --- |
| `search_skills` | Search published skills |
| `load_skill` | Get `SKILL.md`, its reference list and `base_dir` (the skill's original folder, for running relative script paths) by ID; continue with `next` until null |
| `read_skill_file` | Get reference text by line; continue with the returned `next` |

To avoid double loading, keep skills outside agents' standard discovery paths.

## Automatic selection and command suggestions

Under "Settings" → "Invocation entry sync", choose Codex, Claude Code, Grok, Cursor, GitHub Copilot, or Devin. Per skill, choose "Invocation mode": Search only (default), Command suggestions only, Automatic selection only, or both. The command (`$name` for Codex, `/name` elsewhere) is shown in the list; bulk changes work per selection or per source.

Sub-commands found in the command table (`## Commands`) of a skill's original `SKILL.md` can be called as one command joined to the skill name, such as `/impeccable-polish`. These shortcuts are created only when the parent's invocation mode includes command suggestions, and they are never selected automatically. A hand-made pinned folder of the same name is replaced if it meets the conditions.

Entries live under each client's folder (such as `~/.claude/skilvella/skills`), linked into `skills` where needed. Same-name skills are never overwritten; conflicts show as sync errors. The only exception is the "Force overwrite all skills" button in Settings, which you press by hand: for the enabled link-based clients (Claude Code, GitHub Copilot, Devin) it deletes the same-name folders, files and links in their skills folder and replaces them with entry links. Deleted items cannot be restored; Codex, Grok and Cursor entries are not affected. The Claude Code entry carries safe frontmatter (`context: fork`, `agent`, `model`, `effort`, …), and a `context: fork` skill embeds its body unless it uses `!` commands or `CLAUDE_SKILL_DIR`. Disabling sync removes only Skilvella's entries.

<a id="display-settings"></a>

## Display settings

Change folder display names, the language (automatic or one of nine), and the theme. CLI and tray follow `SKILVELLA_LANGUAGE`, then the locale.

## Data and backups

Data lives in `%LOCALAPPDATA%\Skilvella`, `~/Library/Application Support/Skilvella`, or `~/.local/share/skilvella`. `library.sqlite3` holds tags, publication, and history; skill files stay in your folders. Quit Skilvella and copy both to back up.

## Options and troubleshooting

```sh
skilvella --data-dir /absolute/path --port 7465 --no-watch
```

If the port is busy, quit the other process or use `--port`. Connections are limited to `127.0.0.1`. Run `skilvella --help` for all options.

The license is [MIT](LICENSE). To contribute, see the [development guide](docs/DEVELOPMENT.md), the [design](DESIGN.md), and the [contributor guidelines](AGENTS.md).
