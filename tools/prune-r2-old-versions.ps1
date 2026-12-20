#requires -Version 7.2
<#
.SYNOPSIS
Cloudflare R2（skilvella-updates）に残った旧版の配布物を清掃する。現行版（最新）と直前の1版だけを残す。

.DESCRIPTION
release.yml の publish ジョブが、配信（publish-windows-installer-r2.ps1・publish-portable-r2.ps1）が全部成功した後に呼ぶ。
R2 の無料枠（保存量10 GB）に収めるため、版ごとに増えるオブジェクトを減らす。

削除の対象は、版付きの名前だけ:
  SkilvellaApp-<版>-full.nupkg / SkilvellaApp-<版>-win-Setup.exe     （Windows 版。releases.win.json が指す）
    ただし nupkg は消さず、同じキーを 0 バイトの墓石（Cache-Control: no-store）へ置き換える。旧版タグの再実行が
    新規作成として通り、固定名が旧版へ戻るのを、版付きの照合（サイズ不一致）で止めるため。サイズ 0 の nupkg
    （墓石）は削除対象にも、版の数え方にも含めない（冪等）。manifest が墓石を指していれば、何も消さずに止まる。
  portable/<版>/Skilvella-windows-x86_64.zip・Skilvella-macos-aarch64.tar.gz・SHA256SUMS.txt （ZIP版・macOS版）
版は Windows 側・portable 側で別に数え、新しい順に2つ（現行版と直前の1版）を残す。
固定名（SkilvellaApp-win-Setup.exe・RELEASES・assets.win.json・releases.win.json・portable/ 直下の固定名・portable/latest.json）と、
上の形に合わないキーは、一切消さない。

安全策（どれか1つでも崩れたら、何も消さずに throw する）:
  - 公開中の releases.win.json と portable/latest.json を取得でき、形式が正しいこと。
  - -ExpectedVersion を渡したときは、両方がその版を指していること（配信の失敗・後退配信のときは清掃しない）。
  - manifest が指す全ファイルと固定名が、R2 の一覧に実在すること（アップロード漏れのときは清掃しない）。
  - manifest の版が、R2 にある各側の最新版と一致すること（manifest より新しい版が置いてあるときは清掃しない）。
削除に失敗したキーは警告にとどめ、残りは続ける（次の配信でもう一度試される）。

認証: 環境変数 CLOUDFLARE_API_TOKEN（R2 書込み権限。CI では配信と同じ step にだけ渡す）。無ければ
D:\Dev\Secret\secrets.json の cloudflare.api_token を使う。値はログへ出さない。
#>
[CmdletBinding()]
param(
    # 今回配信した版（例 1.3.5）。省略時は manifest の版を現行版とみなす。
    [string]$ExpectedVersion,
    [string]$Bucket = 'skilvella-updates',
    [string]$BaseUrl = 'https://skilvella.kagayoi.com',
    # Cloudflare アカウント ID（秘密ではない。他アプリと同じアカウント）。
    [string]$AccountId = '10901bfadbf1005164774a7350082985',
    # 残す版の数（現行版を含む）。
    [ValidateRange(2, 20)][int]$Keep = 2,
    # 一覧と判定だけを行い、削除しない。
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$BaseUrl = $BaseUrl.TrimEnd('/')
if ($BaseUrl -notmatch '^https://') { throw "BaseUrl must be https: $BaseUrl" }
$versionPattern = '^\d+\.\d+\.\d+$'
if ($ExpectedVersion -and $ExpectedVersion -notmatch $versionPattern) { throw "ExpectedVersion must look like 1.2.3: $ExpectedVersion" }

$SecretsPath = 'D:\Dev\Secret\secrets.json'
if (-not $env:CLOUDFLARE_API_TOKEN) {
    if (-not (Test-Path -LiteralPath $SecretsPath)) { throw 'CLOUDFLARE_API_TOKEN is not set and the local secrets file was not found.' }
    $secrets = Get-Content -LiteralPath $SecretsPath -Raw | ConvertFrom-Json
    if (-not $secrets.cloudflare.api_token) { throw 'secrets.json has no cloudflare.api_token.' }
    $env:CLOUDFLARE_API_TOKEN = $secrets.cloudflare.api_token
}
$headers = @{ Authorization = "Bearer $($env:CLOUDFLARE_API_TOKEN)" }
. (Join-Path $PSScriptRoot 'R2Distribution.Common.ps1')
. (Join-Path $PSScriptRoot 'R2Guard.Common.ps1')
$objectsApi = "https://api.cloudflare.com/client/v4/accounts/$AccountId/r2/buckets/$([uri]::EscapeDataString($Bucket))/objects"

# --- 1. 公開中の manifest（取れない・形式が不正なら、ここで止まる） -------------------------------------
function Read-PublishedJson([string]$Path) {
    $response = Invoke-WebRequest -Uri "$BaseUrl/$Path" -Headers @{ 'Cache-Control' = 'no-cache' } -SkipHttpErrorCheck -MaximumRedirection 0 -TimeoutSec 30
    if ($response.StatusCode -ne 200) { throw "could not read $BaseUrl/$Path (HTTP $($response.StatusCode)); nothing was pruned" }
    try { return ($response.Content | ConvertFrom-Json -ErrorAction Stop) } catch { throw "$BaseUrl/$Path is not valid JSON; nothing was pruned" }
}

$releases = Read-PublishedJson 'releases.win.json'
$assetsProperty = $releases.PSObject.Properties['Assets']
if ($null -eq $assetsProperty -or @($assetsProperty.Value).Count -eq 0) { throw 'releases.win.json has no Assets; nothing was pruned' }
$winVersions = [Collections.Generic.HashSet[string]]::new()
$required = [Collections.Generic.HashSet[string]]::new()
foreach ($asset in @($assetsProperty.Value)) {
    $fileName = if ($asset.PSObject.Properties['FileName']) { "$($asset.FileName)" } else { '' }
    if ($fileName -notmatch '^SkilvellaApp-(?<v>\d+\.\d+\.\d+)-full\.nupkg$') { throw "releases.win.json names an unexpected file: '$fileName'; nothing was pruned" }
    [void]$winVersions.Add($Matches.v)
    [void]$required.Add($fileName)
}
$latest = Read-PublishedJson 'portable/latest.json'
if (-not $latest.PSObject.Properties['version'] -or "$($latest.version)" -notmatch $versionPattern) { throw 'portable/latest.json has no valid version; nothing was pruned' }
$portableVersion = "$($latest.version)"

# 今回配信した版を指していないなら（配信の失敗・古い版の再実行）、清掃しない。
$currentWin = ($winVersions | Sort-Object { [version]$_ } | Select-Object -Last 1)
if ($ExpectedVersion) {
    if ($currentWin -cne $ExpectedVersion -or $portableVersion -cne $ExpectedVersion) {
        throw "the published manifests point at Windows $currentWin / portable $portableVersion, not $ExpectedVersion; nothing was pruned"
    }
}
foreach ($fixed in 'RELEASES', 'assets.win.json', 'releases.win.json', 'SkilvellaApp-win-Setup.exe', 'portable/latest.json',
    'portable/Skilvella-windows-x86_64.zip', 'portable/Skilvella-macos-aarch64.tar.gz', 'portable/SHA256SUMS.txt') {
    [void]$required.Add($fixed)
}
foreach ($name in 'Skilvella-windows-x86_64.zip', 'Skilvella-macos-aarch64.tar.gz', 'SHA256SUMS.txt') { [void]$required.Add("portable/$portableVersion/$name") }
foreach ($version in $winVersions) { [void]$required.Add("SkilvellaApp-$version-win-Setup.exe") }

# --- 2. R2 の一覧（cursor でページング） ------------------------------------------------------------
$objects = [Collections.Generic.List[object]]::new()
$cursor = $null
do {
    $uri = "$($objectsApi)?per_page=1000" + $(if ($cursor) { "&cursor=$([uri]::EscapeDataString($cursor))" } else { '' })
    $page = Invoke-RestMethod -Uri $uri -Headers $headers -TimeoutSec 60 -MaximumRedirection 0
    if (-not $page.success) { throw 'could not list the R2 bucket; nothing was pruned' }
    foreach ($item in @($page.result)) { $objects.Add($item) }
    $info = $page.PSObject.Properties['result_info']
    $cursor = if ($info -and $info.Value -and $info.Value.PSObject.Properties['is_truncated'] -and $info.Value.is_truncated) { $info.Value.cursor } else { $null }
} while ($cursor)

# 墓石（0 バイトの旧版 nupkg）は本物として数えない。manifest が墓石を指していれば、欠けているのと同じ。
$live = Select-LiveObjects -Objects $objects.ToArray()
$keys = [Collections.Generic.HashSet[string]]::new([string[]]@($live | ForEach-Object { $_.key }), [StringComparer]::Ordinal)
foreach ($key in $required) {
    if (-not $keys.Contains($key)) { throw "the R2 bucket is missing $key (or holds only its empty tombstone), which the published manifest needs; nothing was pruned" }
}

# --- 3. 版付きキーを、Windows 側・portable 側で別に数える -------------------------------------------
$winPattern = '^SkilvellaApp-(?<v>\d+\.\d+\.\d+)-(full\.nupkg|win-Setup\.exe)$'
$portablePattern = '^portable/(?<v>\d+\.\d+\.\d+)/(Skilvella-windows-x86_64\.zip|Skilvella-macos-aarch64\.tar\.gz|SHA256SUMS\.txt)$'
function Get-KeepVersions([string]$Pattern, [string]$Current) {
    $found = [Collections.Generic.HashSet[string]]::new()
    foreach ($item in $live) { if ($item.key -match $Pattern) { [void]$found.Add($Matches.v) } }
    $sorted = @($found | Sort-Object { [version]$_ } -Descending)
    # manifest より新しい版が置いてあるなら、何が現行か判断できない。
    if ($sorted.Count -eq 0 -or $sorted[0] -cne $Current) { throw "R2 holds version $($sorted | Select-Object -First 1), not the published $Current as its newest; nothing was pruned" }
    $kept = [Collections.Generic.HashSet[string]]::new([string[]]@($sorted | Select-Object -First $Keep))
    [void]$kept.Add($Current)
    return , $kept
}
$keepWin = Get-KeepVersions $winPattern $currentWin
$keepPortable = Get-KeepVersions $portablePattern $portableVersion
foreach ($version in $winVersions) { [void]$keepWin.Add($version) }

$stale = [Collections.Generic.List[object]]::new()
foreach ($item in $live) {
    if ($item.key -match $winPattern) {
        if (-not $keepWin.Contains($Matches.v)) { $stale.Add($item) }
    } elseif ($item.key -match $portablePattern) {
        if (-not $keepPortable.Contains($Matches.v)) { $stale.Add($item) }
    }
}
$staleBytes = [long]0
foreach ($item in $stale) { $staleBytes += [long]$item.size }
Write-Host ("keep Windows {0} / portable {1}; prune {2} of {3} objects ({4:N1} MB)" -f
    (($keepWin | Sort-Object { [version]$_ }) -join ','), (($keepPortable | Sort-Object { [version]$_ }) -join ','),
    $stale.Count, $objects.Count, ([double]$staleBytes / 1MB))

# --- 4. 削除（失敗は警告にとどめ、残りは続ける） -----------------------------------------------------
# Windows 版の旧版 nupkg は削除せず、同じキーを 0 バイトの墓石で置き換える。旧版タグの再実行は、nupkg のキーが
# 既にあれば内容のハッシュを照合して不一致なら失敗する（Immutable 段）。キーごと消すと新規作成として通り、固定名
# （Setup・manifest）が旧版へ戻るため、墓石でサイズ不一致にして固定名へ進む前に止める。置き換えは1回の条件付き PUT
# （Publish-R2Object が HEAD で得た ETag を if-match に使う。キーが無ければ if-none-match）で、削除と置換の間に
# キーが無い時間は無い。墓石は不変キャッシュにしない。
$tombstoneFile = $null
$failed = 0
try {
    foreach ($item in $stale) {
        $isNupkg = $item.key -match '^SkilvellaApp-\d+\.\d+\.\d+-full\.nupkg$'
        if ($DryRun) { Write-Host $(if ($isNupkg) { "  would replace with a tombstone $($item.key)" } else { "  would delete $($item.key)" }); continue }
        try {
            if ($isNupkg) {
                if (-not $tombstoneFile) {
                    $tombstoneFile = Join-Path ([IO.Path]::GetTempPath()) ('skilvella-tombstone-' + [guid]::NewGuid().ToString('N'))
                    [IO.File]::WriteAllBytes($tombstoneFile, [byte[]]@())
                }
                $result = Publish-R2Object -AccountId $AccountId -Bucket $Bucket -FilePath $tombstoneFile -Key $item.key `
                    -ApiToken $env:CLOUDFLARE_API_TOKEN -ContentType 'application/octet-stream' -CacheControl 'no-store'
                if ($result.Size -ne 0) { throw 'the tombstone was not written as an empty object' }
                Write-Host "  tombstoned $($item.key)"
            } else {
                $result = Invoke-RestMethod -Method Delete -Uri "$objectsApi/$([uri]::EscapeDataString($item.key))" -Headers $headers -TimeoutSec 60 -MaximumRedirection 0
                if (-not $result.success) { throw 'the API reported failure' }
                Write-Host "  deleted $($item.key)"
            }
        } catch {
            $failed++
            Write-Warning "could not $(if ($isNupkg) { 'tombstone' } else { 'delete' }) $($item.key): $($_.Exception.Message)"
        }
    }
} finally {
    if ($tombstoneFile) { Remove-Item -LiteralPath $tombstoneFile -Force -ErrorAction SilentlyContinue }
}
if ($failed -gt 0) { Write-Warning "$failed object(s) were left; the next release retries them." }
# 失敗は上の throw で知らせた。内部のネイティブ呼び出しの終了コードを GitHub Actions に誤って拾わせない。
$global:LASTEXITCODE = 0
