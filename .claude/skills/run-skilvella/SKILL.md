---
name: run-skilvella
description: Skilvella（ローカルWeb UI＋MCPサーバー）をビルド・起動・実行し、検索やMCP読み込みの動作確認、画面のスクリーンショット撮影、テストを行う。
---

Rust 製のローカルスキル管理アプリ。`driver.mjs` が隔離データで起動し、headless Chrome（CDP）で画面を検索し、MCP で読み込むまで通す。
前提は Windows、Rust（`rust-toolchain.toml`）、Bun、インストール済みの Chrome（別の場所なら `CHROME_PATH`）。

## 起動して操作（まずこれ）

```powershell
cargo build --locked
bun --no-env-file .claude/skills/run-skilvella/driver.mjs
```

最後に `OK` が出れば成功。画面は `%TEMP%\run-skilvella\skilvella.png`（引数で出力先フォルダーを変更）。
driver は架空のホームとスキル1件を作り、`--data-dir`・`--port 0`・`--no-tray`・`--no-autostart` と
`USERPROFILE`・`APPDATA`・`CODEX_HOME` の差し替えで起動し、終了時に自分の PID だけ止めて作業データを消す。

## テスト

```powershell
cargo test --locked --test watch
```

全件と隔離の条件は `AGENTS.md` と `docs/agents/test-isolation.md`。

## 落とし穴

- 引数なしで起動すると、サインイン時の自動起動とスタートメニューへ登録する。手で起動するときも上の引数と環境変数を省かない。
- 既定ポート 7465 は常用中の Skilvella が使うことがある。`--port 0` にして出力の `Browser:` の URL を使う。
