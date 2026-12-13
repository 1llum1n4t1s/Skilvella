# Windows SDKとVelopackをつなぐ開発用の梱包入口。
#
# 出力（packages\）は自動更新の更新元として R2 へ置く一式（Setup・releases.win.json・full nupkg など）。
# 配信は tools/publish-windows-installer-r2.ps1 が行う。
#
# -Sign は Sigilune (https://github.com/1llum1n4t1s/Sigilune) で Certum SimplySign のクラウド鍵を使って署名する。
# SimplySign Desktop は不要。手元は `sigilune setup` で登録済みであること、GitHub Actions
# (.github/workflows/release.yml の installer ジョブ) は Environment "release" の Secrets を
# SIGILUNE_EMAIL / SIGILUNE_TOTP_URI で渡す。
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $WorkDirectory,
    [switch] $Sign,
    # 省略時は作業ディレクトリ内の target。CIは署名用Secretsを渡さない前段のstepで同じ条件の
    # cargo build を済ませ、その出力先を渡す（このスクリプトのcargo buildは再コンパイルしない）。
    # skilvella-release（release-tools）も同じソースから前段で同じ出力先へビルドしておくこと
    # （渡したときはビルドせず、古い exe が残っていると古い README を同梱する）。
    [string] $CargoTargetDirectory
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'Pack the installer on Windows x64.'
}
if (![IO.Path]::IsPathFullyQualified($WorkDirectory)) {
    throw 'Specify an absolute path to an empty work directory.'
}
$work = Get-Item -LiteralPath $WorkDirectory -Force
if (!$work.PSIsContainer -or
    (Get-ChildItem -LiteralPath $work.FullName -Force | Select-Object -First 1)) {
    throw 'The work directory must be an empty, ordinary directory.'
}
for ($folder = $work; $null -ne $folder; $folder = $folder.Parent) {
    if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "The work path contains a reparse point: $($folder.FullName)"
    }
}
# Velopack (vpk) は常に最新安定版を使う: NuGet から実行時に最新 (プレリリース除く) を解決して pin する。
$vpkVersion = (Invoke-RestMethod 'https://api.nuget.org/v3-flatcontainer/vpk/index.json' -TimeoutSec 30).versions |
    Where-Object { $_ -notmatch '-' } | Select-Object -Last 1
if (!$vpkVersion) {
    throw 'Could not resolve the latest stable vpk version from NuGet.'
}
Write-Host "vpk latest stable: $vpkVersion"
# velopack crate と vpk CLI の版が食い違うと nupkg・更新形式の互換が崩れる恐れがあるため、一致を照合する。
$cargoToml = Get-Content -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'Cargo.toml') -Raw
if ($cargoToml -notmatch '(?m)^velopack\s*=\s*\{[^}]*version\s*=\s*"=?([^"]+)"') {
    throw 'Could not read the velopack crate version from Cargo.toml.'
}
if ($Matches[1] -ne $vpkVersion) {
    throw "The velopack crate ($($Matches[1])) and the latest stable vpk ($vpkVersion) differ. Update the velopack crate to the latest stable version and re-run."
}
# 版が違えば uninstall してから指定版を入れる。
$installedVpk = dotnet tool list --global |
    Select-String -Pattern '^vpk\s+' |
    ForEach-Object { ($_.Line -split '\s+')[1] } |
    Select-Object -First 1
if ($installedVpk -ne $vpkVersion) {
    if ($installedVpk) {
        dotnet tool uninstall --global vpk
    }
    dotnet tool install --global vpk --version $vpkVersion
}
# GitHub Actions では vpk が色付け用のエスケープシーケンスを出し、`\b` の照合が外れるため取り除いてから比べる。
$vpkHelp = (vpk --help 2>&1 | Out-String) -replace "`e\[[0-9;]*m", ''
if ($vpkHelp -notmatch "\bVelopack CLI $([regex]::Escape($vpkVersion))\b") {
    Write-Host $vpkHelp
    throw "Velopack CLI $vpkVersion could not start."
}

$signing = @()
# 本人の他アプリと共通のコード署名証明書（Certum）。thumbprintは証明書の年次更新で変わるため、署名者はCNで照合する。
$signerCommonName = 'Open Source Developer Yuichiro Shinozaki'
if ($Sign) {
    . (Join-Path $PSScriptRoot 'Sigilune.Common.ps1')
    $sigilune = Resolve-SigiluneExe
    # ビルド前にログインし、認証の失敗を早く検出する（有効なセッションは再利用する）。
    Connect-Sigilune -SigiluneExe $sigilune
    # Velopackはファイルごとに署名テンプレートを実行する。1ファイルずつ直列に署名し、
    # Sigiluneが署名後に有効性・署名者・タイムスタンプを検証する。--replaceは旧signtoolと同じく
    # 既存の署名を置き換える（Sigiluneは既定で署名済みファイルを拒否するため）。
    $signing = @(
        '--signParallel', '1',
        '--signTemplate', "`"$sigilune`" sign --replace {{file}}"
    )
}

$repo = Split-Path -Parent $PSScriptRoot
$build = if ($CargoTargetDirectory) {
    if (![IO.Path]::IsPathFullyQualified($CargoTargetDirectory)) { throw 'Specify an absolute path for the Cargo target directory.' }
    $CargoTargetDirectory
} else {
    Join-Path $work.FullName 'target'
}
$payload = Join-Path $work.FullName 'payload'
$packages = Join-Path $work.FullName 'packages'
$temp = Join-Path $work.FullName 'temp'
New-Item -ItemType Directory -Path $payload, $packages, $temp | Out-Null

$previousTemp = $env:TEMP
$previousTmp = $env:TMP
Push-Location -LiteralPath $repo
try {
    # RustとVelopackの一時ファイルを、梱包専用のディレクトリに閉じる。
    $env:TEMP = $temp
    $env:TMP = $temp
    $metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'skilvella').version
    # ZIP配布用のビルドと分離し、Velopackのフックを持つ本体だけを梱包する。
    cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir $build --features windows-installer --bin skilvella
    Copy-Item -LiteralPath (Join-Path $build 'x86_64-pc-windows-msvc/release/skilvella.exe') -Destination $payload
    Copy-Item -LiteralPath (Join-Path $repo 'LICENSE'), (Join-Path $repo 'CHANGELOG.md') -Destination $payload
    # README.md の相対リンクは、インストール先ではリンク先の文書が無く読めない。
    # ZIP版の README.txt と同じ書き換え（その版のソースを指す絶対URL）を skilvella-release で行い、README.md の名前で同梱する。
    # 署名用Secretsのある段ではコンパイルしない。-CargoTargetDirectory を渡すときは、前段で
    # `cargo build --features release-tools --bin skilvella-release` を済ませておく。
    $release = Join-Path $build 'x86_64-pc-windows-msvc/release/skilvella-release.exe'
    if (!$CargoTargetDirectory) {
        cargo build --locked --release --target x86_64-pc-windows-msvc --target-dir $build --features release-tools --bin skilvella-release
    }
    if (!(Test-Path -LiteralPath $release -PathType Leaf)) { throw "Build skilvella-release before packing: $release" }
    $sha = (git rev-parse HEAD | Out-String).Trim()
    if ($sha -notmatch '^[0-9a-f]{40}$') { throw 'Expected a full Git commit SHA from git rev-parse HEAD.' }
    & $release readme $sha (Join-Path $payload 'README.md')
    # packIdは既存のデータフォルダー (%LOCALAPPDATA%\Skilvella) と分ける。
    $packOptions = @(
        '--packId', 'SkilvellaApp',
        '--packTitle', 'Skilvella',
        '--packAuthors', 'Kagayoi',
        '--packVersion', $version,
        '--channel', 'win',
        '--runtime', 'win-x64',
        '--instLocation', 'PerUser',
        '--mainExe', 'skilvella.exe',
        '--packDir', $payload,
        '--outputDir', $packages,
        '--icon', (Join-Path $repo 'static/icons/skilvella.ico'),
        '--shortcuts', 'StartMenuRoot',
        '--noPortable',
        '--delta', 'None'
    )
    vpk pack @packOptions @signing
    $setup = Join-Path $packages 'SkilvellaApp-win-Setup.exe'
    if (!(Test-Path -LiteralPath $setup -PathType Leaf)) { throw 'Setup executable was not generated.' }
    # 自動更新の更新元（R2）には、Setup のほか releases.win.json と vpk が書いた full nupkg が必要。
    # Setup だけでは、アプリ側から新版を見つけられない。
    # full nupkg の名前は組み立てない。チャネル名を挟んだ名前を探すと、vpk が書いたファイルと一致せず
    # v1.1.7 の Setup 配信が梱包の直後に止まった。出力にある full nupkg を1件だけ使う。
    if (!(Test-Path -LiteralPath (Join-Path $packages 'releases.win.json') -PathType Leaf)) {
        throw 'Update feed file was not generated: releases.win.json'
    }
    $fullPackages = @(Get-ChildItem -LiteralPath $packages -File -Filter 'SkilvellaApp-*-full.nupkg')
    if ($fullPackages.Count -ne 1) {
        throw "Expected one SkilvellaApp-*-full.nupkg that vpk wrote, found $($fullPackages.Count)."
    }
    # 版付きの不変名の Setup も置く（固定名 Setup は最新版を指す URL として毎回置き換える）。
    Copy-Item -LiteralPath $setup -Destination (Join-Path $packages "SkilvellaApp-$version-win-Setup.exe")
    if ($Sign) {
        $signature = Get-AuthenticodeSignature -LiteralPath $setup
        if ($signature.Status -ne 'Valid' -or
            $signature.SignerCertificate.Subject -notlike "CN=$signerCommonName*" -or
            !$signature.TimeStamperCertificate) {
            throw 'Setup failed Authenticode verification (signer and timestamp).'
        }
    }
    Get-FileHash -LiteralPath $setup -Algorithm SHA256
} finally {
    $env:TEMP = $previousTemp
    $env:TMP = $previousTmp
    Pop-Location
}
