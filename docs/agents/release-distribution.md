# 配布物の梱包と配信

## ZIP版・macOS版

- ZIP版・macOS版の配布物は `release-tools` 機能の `skilvella-release` で梱包し、R2（`skilvella.kagayoi.com/portable/`）へ配信してください。配信元は `.github/workflows/release.yml` と `tools/publish-portable-r2.ps1` の1経路で、GitHub Release は使いません（起動は main のコミットに付けた軽量タグ `v<版>` の push です）。
- 梱包とアプリ内更新では `src/update.rs` の `verify_archive` を共用してください。
- 公開前に `verify` で両OSのアーカイブとチェックサムを検証し、Windows x64・Apple Silicon Mac の両方で `release-update-test` 機能の `release_update` を実行して、前の公開版から最終配布物への更新と再起動を確認してください。コマンドと手順は [配布物の作成と検証](../DEVELOPMENT.md#配布物の作成と検証) を参照してください。

## Windowsインストーラー（Setup）

- `tools/pack-windows-installer.ps1` で梱包し、公開用の署名は `-Sign`（Sigilune）で行ってください。
- Velopack CLI（vpk）の版はスクリプトが NuGet の最新安定版を解決して導入し、`Cargo.toml` の `velopack` crate と一致しなければ停止します。nupkg・更新形式の互換を保つためです。停止したら crate を最新安定版へ更新し、vpk の版をワークフローやスクリプトへ固定し直さないでください。
- Setup に同梱する README.md は、README.md をコピーせず `skilvella-release readme <ソースのSHA> <出力ファイル>` で書き出してください（ZIP版の README.txt と同じリンクの書き換え）。CIでは署名用Secretsのない前の step で、本体と同じ `--target`・`--target-dir` に `skilvella-release`（`release-tools` 機能）もビルドしておいてください。
- 公開用は `.github/workflows/release.yml`（main のコミットに付けた軽量タグ `v<版>` の push で起動）で作り、署名用Secretsを梱包・署名のstep、R2用の `CLOUDFLARE_API_TOKEN` を配信のstep以外へ渡さないでください。
- Setup版の自動更新は [app-update.md](app-update.md) のとおりで、配信は `tools/publish-windows-installer-r2.ps1` でR2へ行います。版付きの成果物は既存オブジェクトを上書きしないでください。手順は [Windowsインストーラーの追加配布](../DEVELOPMENT.md#windowsインストーラーの追加配布) を参照してください。
- `publish-windows-installer-r2.ps1` は、どの段でも最初の書込みより前に、公開中の `releases.win.json` の最大版と今回の版（手元の `releases.win.json` の最大版）を数値で比べます。公開中のほうが新しければ、何も置かずに失敗します（旧版タグの再実行で固定名・manifest が旧版へ戻るのを防ぐため。このスクリプトを持たない既存タグの再実行は、nupkg が R2 に残っていれば版付きの照合を通り、消えていれば新規作成として通るため、止まりません。後者は R2 の旧版 nupkg を墓石にして防ぎます）。同じ版の再実行は通ります。公開中の manifest が無い（404）なら初回配信として進み、404 以外で読めない・形式が壊れていれば失敗します。意図したロールバックだけ `-AllowOlder` で許し、警告を出します。判定は `tools/R2Guard.Common.ps1`（このリポジトリ固有。`R2Distribution.Common.ps1`・`R2Transfer.Core.cs` の同一コピーとは別）に置き、`tests/release_scripts.rs` が pwsh で検証します。
- `-AllowOlder` は Windows 側だけの指定で、`publish-portable-r2.ps1` は公開中の `latest.json` が新しければ警告して固定名と `latest.json` を更新しない（後退防止）ままです。ロールバックでは両者の版が食い違うため、portable 側も合わせて戻す手順を別に用意してください。ワークフローには `-AllowOlder` を渡す入力を置いていません（手元からの手動配信だけ）。墓石のない保持版へ戻すときは、元の配信と同じ packages（同じバイトの nupkg）が必要です。ビルドし直すと nupkg のハッシュが変わり、Immutable 段の照合で止まります。
- **残存リスク（清掃前からある）**: 墓石のない保持版（いまの v1.3.3、次の版を公開した後の v1.3.4 など）は、元の run の publish ジョブだけを Re-run すると、前回の成果物（`skilvella-windows-installer`。Actions の保持30日、同じバイト）が使われて Immutable 段の照合を通り、Windows の固定名と `releases.win.json` が旧版へ戻りえます（portable は警告で続行し、戻りません）。期間は成果物の保持30日で、v1.3.3 は 2027-01-12 ごろ、v1.3.4 は 2027-01-18 ごろまでです（推測）。回避策は、該当 run の成果物 `skilvella-windows-installer` を削除することです。その版が清掃で墓石になれば、この経路は塞がります。

## R2の旧版清掃

- R2は無料枠（保存量10 GB）に収めるため、配信が全部成功した後に `tools/prune-r2-old-versions.ps1` が旧版を消します。Windows版（`SkilvellaApp-<版>-full.nupkg`・`-win-Setup.exe`）と `portable/<版>/` を別々に数え、現行版と直前の1版だけを残します。
- 旧版の Windows nupkg は削除せず、同じキーを 0 バイトの墓石（`Cache-Control: no-store`）へ置き換えます。旧版タグの再実行は、nupkg のキーが無いと新規作成として通り、固定名（Setup・`releases.win.json` など）が旧版へ戻るためです。墓石があると、Immutable 段の既存キーの照合（サイズ不一致）で固定名へ進む前に失敗します。サイズ 0 の nupkg は削除対象にも版の数え方にも入れず、`releases.win.json` が墓石を指していれば何も消さずに止まります。版付き Setup（`-win-Setup.exe`）と `portable/<版>/` は従来どおり削除します。
- 墓石のある版は `-AllowOlder` を付けても Immutable 段で止まります。その版へロールバックするときは、その nupkg の墓石を人が消してから配信してください。
- 固定名（`SkilvellaApp-win-Setup.exe`・`RELEASES`・`assets.win.json`・`releases.win.json`・`portable/` 直下の固定名・`portable/latest.json`）と、版付きの形に合わないキーは消しません。
- 公開中の manifest を取得できない・形式が不正・今回の版を指していない、manifest の参照先がR2に無い、R2に manifest より新しい版がある、のいずれかなら何も消さずに止まります。清掃の失敗は警告にとどめ、配信の成否に影響させません。
- 清掃の対象を変えるときは、`-DryRun` で消す一覧を確かめてから反映してください。直前の1版を残すのは、配信の途中や手戻りで manifest が1つ前の版を指しても、配布物が欠けないようにするためです。
