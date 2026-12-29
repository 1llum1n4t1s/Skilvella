# 管理画面の設定フォーム

- 管理画面の設定フォームは `data-save-on-change` を付け、保存ボタンは `<noscript>` 内にだけ置きます。
- スキル詳細の管理情報フォームは `data-async-save` も付け、画面を移らずに `fetch` で保存します（本文の未保存の編集を守るため）。属性と `<noscript>` のボタンは他のフォームと同じです。非同期保存は `partial=true` を付けて変えた項目だけを送り、サーバーはその項目だけを更新します。`<noscript>` の送信はフォーム全体を保存します。
- 呼び出し方式のフォーム（`.codex-policy-form`）は `requestSubmit()` を使わず `fetch` で保存します。詳細のフォームは `data-save-on-change` を持ち、一覧の行のフォームは持ちません。
- `static/app.js` のキー操作は、`event.isComposing` を直接見ずに共通の `isComposing(event)` で変換中を除いてください（変換確定の Enter を `keyCode` 229 だけで知らせるブラウザーがあり、入力の途中で保存されるため）。
- 自動保存の欄を持つフォームには `autocomplete="off"` を付けます（「戻る」や再読み込みで古い入力値が復元されないようにするため）。
- `tests/codex_http.rs`・`tests/http_mcp.rs`・`tests/localization.rs` がこの形（属性と `<noscript>` 内のボタン）を検証するため、設定フォームを足すときは同じ形にしてください。
- 管理画面はAskamaテンプレートと同梱アセットを使います。通常ビルドにフロントエンドのビルド工程を加えず、実行時のCDN依存も持ち込まないでください。
- HTTP境界・CSRF・プレビューの安全設定を維持してください。`Referrer-Policy: same-origin` は通常のフォームPOSTのOriginを保持するために必要です。
