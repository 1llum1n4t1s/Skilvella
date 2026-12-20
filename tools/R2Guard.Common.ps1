# R2 配信・清掃スクリプトの共通の判定。副作用（ネットワーク・書込み）は持たず、入力から結果だけを返す
# （tests/release_scripts.rs が pwsh から呼んで検証する）。R2Distribution.Common.ps1 / R2Transfer.Core.cs と違い、
# このリポジトリ固有のファイルで、他のリポジトリとの同一コピーではない。
#
# 背景: 清掃（prune-r2-old-versions.ps1）が旧版の nupkg を消すと、旧版タグの再実行は版付きの照合で止まらず、
# 固定名の Setup と releases.win.json が旧版へ置き換わる。これを2段で防ぐ。
#   1. 今後のタグ: 配信の最初の書込みより前に、公開中の releases.win.json の最大版と今回の版を比べる。
#   2. 既存のタグ（その時点のスクリプトで動くため1では防げない）: 清掃が消した旧版 nupkg のキーに、
#      0 バイトの墓石を残す。Immutable 段は既存キーのサイズ・ハッシュを照合して不一致なら止まるため、
#      旧版の再実行は固定名へ進む前に止まる。

# manifest（releases.win.json の本文）の Assets から、最大の版を返す。形式が壊れていれば throw する。
function Get-ManifestMaxVersion {
    [CmdletBinding()]
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Json, [Parameter(Mandatory)][string]$Source)
    try { $manifest = $Json | ConvertFrom-Json -ErrorAction Stop } catch { throw "$Source is not valid JSON" }
    $assetsProperty = if ($null -ne $manifest) { $manifest.PSObject.Properties['Assets'] } else { $null }
    if ($null -eq $assetsProperty -or @($assetsProperty.Value).Count -eq 0) { throw "$Source has no Assets" }
    $versions = foreach ($asset in @($assetsProperty.Value)) {
        $name = if ($null -ne $asset -and $asset.PSObject.Properties['FileName']) { "$($asset.FileName)" } else { '' }
        if ($name -notmatch '^SkilvellaApp-(?<v>\d+\.\d+\.\d+)-(full|delta)\.nupkg$') { throw "$Source names an unexpected file: '$name'" }
        [version]$Matches.v
    }
    return ($versions | Sort-Object -Descending | Select-Object -First 1)
}

# 配信を進めてよいかの判定。Verdict は次のいずれか。
#   first     公開中の manifest が無い（404）。初回配信として進める。
#   current   今回の版が公開中の最大版以上（同じ版の再実行を含む）。進める。
#   rollback  公開中のほうが新しいが -AllowOlder が指定されている。進める（警告を出すこと）。
#   older     公開中のほうが新しく、-AllowOlder が無い。何も置かずに止める（呼び出し側が throw する）。
# 公開中の manifest が 404 以外で読めない・壊れている場合は、黙って上書きしないよう throw する。
function Resolve-PublishDirection {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$LocalJson, [Parameter(Mandatory)][int]$RemoteStatus,
        [AllowEmptyString()][string]$RemoteContent = '', [switch]$AllowOlder)
    $local = Get-ManifestMaxVersion -Json $LocalJson -Source 'the local releases.win.json'
    if ($RemoteStatus -eq 404) { return [pscustomobject]@{ Verdict = 'first'; Local = $local; Published = $null } }
    if ($RemoteStatus -ne 200) { throw "could not read the published releases.win.json (HTTP $RemoteStatus)" }
    $published = Get-ManifestMaxVersion -Json $RemoteContent -Source 'the published releases.win.json'
    $verdict = if ($published -le $local) { 'current' } elseif ($AllowOlder) { 'rollback' } else { 'older' }
    return [pscustomobject]@{ Verdict = $verdict; Local = $local; Published = $published }
}

# 墓石: 清掃が消した旧版 nupkg のキーに置く 0 バイトのオブジェクト。版付き nupkg の形で、サイズが 0 のものだけ。
function Test-Tombstone {
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Key, [Parameter(Mandatory)][long]$Size)
    return $Size -eq 0 -and $Key -match '^SkilvellaApp-\d+\.\d+\.\d+-full\.nupkg$'
}

# 一覧（key・size を持つ要素）から墓石を除く。清掃の版の数え方・削除対象・存在確認は、墓石を本物として扱わない。
function Select-LiveObjects {
    [CmdletBinding()]
    param([Parameter(Mandatory)][AllowEmptyCollection()][object[]]$Objects)
    return , @($Objects | Where-Object { -not (Test-Tombstone -Key $_.key -Size ([long]$_.size)) })
}
