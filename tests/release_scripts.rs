//! 配布スクリプトは、別のツールが書いた成果物の名前や並びを組み立て直さない。
//!
//! `SkilvellaApp-$version-win-full.nupkg` は vpk の実際の名前と違い、v1.1.7 の
//! Setup 配信が梱包直後に止まった（cadee57）。`SHA256SUMS.txt` を `$assets` の順で
//! 連結すると、`skilvella-release checksums` の行順とずれて 1.1.9 の配信が失敗した（835d70d）。

use std::{fs, path::Path};

#[path = "support/line_exception.rs"]
mod line_exception;

#[test]
fn release_scripts_read_the_artifact_the_tool_wrote() {
    let mut seen_pack = false;
    let mut seen_publish = false;
    for path in script_files() {
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let relative = relative_path(&path);
        if relative.ends_with("pack-windows-installer.ps1") {
            seen_pack = true;
        }
        if relative.ends_with("publish-portable-r2.ps1") {
            seen_publish = true;
        }
        let errors = release_script_errors(&relative, &text);
        assert!(errors.is_empty(), "{}", errors.join("\n"));
    }
    assert!(
        seen_pack && seen_publish,
        "release scripts were not scanned"
    );
}

#[test]
fn rejects_the_channel_nupkg_name_from_cadee57() {
    let past = r#"foreach ($required in @('releases.win.json', "SkilvellaApp-$version-win-full.nupkg")) {
    if (!(Test-Path -LiteralPath (Join-Path $packages $required) -PathType Leaf)) { throw "Update feed file was not generated: $required" }
}"#;
    let errors = release_script_errors("tools/pack-windows-installer.ps1", past);
    assert!(
        errors.iter().any(
            |error| error.contains("tools/pack-windows-installer.ps1:1:")
                && error.contains("SkilvellaApp-*-full.nupkg")
        ),
        "{errors:?}"
    );
}

#[test]
fn rejects_the_rebuilt_checksum_list_from_835d70d() {
    let past = r#"$expectedSums = ($assets | ForEach-Object { "$($hashes[$_])  $_" }) -join "`n"
if ($sumsText.Replace("`r`n", "`n").Trim() -cne $expectedSums) { throw "$sumsName does not match the archives" }"#;
    let errors = release_script_errors("tools/publish-portable-r2.ps1", past);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("tools/publish-portable-r2.ps1:1:"));
    assert!(errors[0].contains("SHA256SUMS.txt"));
    assert!(errors[0].contains("src/update.rs"));
}

/// `tools/R2Guard.Common.ps1` の判定を pwsh で実行する。pwsh は CI の3 OS に入っているため、
/// 無い環境では skip ではなく失敗にする（検査が黙って外れるのを避ける）。
fn run_guard(body: &str) -> Vec<String> {
    let guard = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/R2Guard.Common.ps1");
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n. '{}'\n{body}\n",
        guard.display().to_string().replace('\'', "''")
    );
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let file = std::env::temp_dir().join(format!(
        "skilvella-guard-test-{}-{}.ps1",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::write(&file, script).unwrap_or_else(|error| panic!("write {}: {error}", file.display()));
    let output = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(&file)
        .output()
        .unwrap_or_else(|error| panic!("pwsh (PowerShell 7) is required for this test: {error}"));
    let _ = fs::remove_file(&file);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "pwsh failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.lines().map(|line| line.trim().to_string()).collect()
}

const GUARD_CASES: &str = r#"
function Feed([string[]]$Versions) { '{"Assets":[' + (($Versions | ForEach-Object { '{"FileName":"SkilvellaApp-' + $_ + '-full.nupkg"}' }) -join ',') + ']}' }
function Verdict([string]$Local, [int]$Status, [string]$Remote, [switch]$AllowOlder) {
    try { (Resolve-PublishDirection -LocalJson (Feed $Local) -RemoteStatus $Status -RemoteContent $Remote -AllowOlder:$AllowOlder).Verdict } catch { 'throw' }
}
"#;

#[test]
fn refuses_to_publish_an_older_version_over_the_published_one() {
    let lines = run_guard(&format!(
        r#"{GUARD_CASES}
Verdict '1.3.2' 200 (Feed '1.3.4','1.3.3')
Verdict '1.3.4' 200 (Feed '1.3.4','1.3.3')
Verdict '1.3.5' 200 (Feed '1.3.4','1.3.3')
Verdict '1.3.5' 404 ''
Verdict '1.3.2' 200 (Feed '1.3.4','1.3.3') -AllowOlder
Verdict '1.9.0' 200 (Feed '1.10.0')
Verdict '1.10.0' 200 (Feed '1.9.0')
"#
    ));
    assert_eq!(
        lines,
        [
            "older", "current", "current", "first", "rollback", "older", "current"
        ]
    );
}

#[test]
fn a_broken_published_manifest_stops_the_publish_instead_of_being_overwritten() {
    let lines = run_guard(&format!(
        r#"{GUARD_CASES}
Verdict '1.3.5' 200 'not json'
Verdict '1.3.5' 200 '{{"Assets":[]}}'
Verdict '1.3.5' 200 '{{}}'
Verdict '1.3.5' 200 '{{"Assets":[{{"FileName":"other.nupkg"}}]}}'
Verdict '1.3.5' 500 ''
Verdict '1.3.5' 403 '' -AllowOlder
"#
    ));
    assert_eq!(lines, ["throw"; 6]);
}

#[test]
fn a_tombstone_is_an_empty_versioned_nupkg_and_is_not_counted_as_live() {
    let lines = run_guard(
        r#"
(Test-Tombstone -Key 'SkilvellaApp-1.2.0-full.nupkg' -Size 0)
(Test-Tombstone -Key 'SkilvellaApp-1.2.0-full.nupkg' -Size 12)
(Test-Tombstone -Key 'SkilvellaApp-1.2.0-win-Setup.exe' -Size 0)
(Test-Tombstone -Key 'releases.win.json' -Size 0)
(Test-Tombstone -Key 'portable/1.2.0/SHA256SUMS.txt' -Size 0)
$objects = @(
    [pscustomobject]@{ key = 'SkilvellaApp-1.2.0-full.nupkg'; size = 0 },
    [pscustomobject]@{ key = 'SkilvellaApp-1.3.3-full.nupkg'; size = 100 },
    [pscustomobject]@{ key = 'SkilvellaApp-1.2.0-win-Setup.exe'; size = 0 },
    [pscustomobject]@{ key = 'portable/latest.json'; size = 20 }
)
(Select-LiveObjects -Objects $objects | ForEach-Object { $_.key }) -join ','
"#,
    );
    assert_eq!(
        lines,
        [
            "True",
            "False",
            "False",
            "False",
            "False",
            "SkilvellaApp-1.3.3-full.nupkg,SkilvellaApp-1.2.0-win-Setup.exe,portable/latest.json"
        ]
    );
}

/// コメントを除いた PowerShell のコード（名前をコメントに書くだけで検査を通さないため）。
fn script_code(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tools")
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {name}: {error}"));
    text.lines()
        .map(line_exception::code_before_comment)
        .collect::<Vec<_>>()
        .join("\n")
}

fn position(code: &str, needle: &str, from: usize) -> usize {
    code[from..]
        .find(needle)
        .map(|index| from + index)
        .unwrap_or_else(|| panic!("`{needle}` was not found after offset {from}"))
}

#[test]
fn publish_stops_before_the_first_write_when_the_published_version_is_newer() {
    let publish = script_code("publish-windows-installer-r2.ps1");
    let guard = position(&publish, "Resolve-PublishDirection", 0);
    let first_write = position(&publish, "Publish-R2Object -AccountId", 0);
    assert!(
        guard < first_write,
        "the version check must come before the first R2 write"
    );
    let older = position(&publish, "'older' {", guard);
    let rollback = position(&publish, "'rollback' {", older);
    assert!(
        publish[older..rollback].contains("throw"),
        "the older branch must throw"
    );
}

#[test]
fn prune_ignores_tombstones_and_replaces_old_nupkgs_with_them() {
    let prune = script_code("prune-r2-old-versions.ps1");
    let live = position(&prune, "$live = Select-LiveObjects", 0);
    let keys = position(&prune, "$keys = ", live);
    assert!(
        prune[keys..].lines().next().unwrap().contains("$live"),
        "the existence check must read the live objects"
    );
    let keep = position(&prune, "function Get-KeepVersions", live);
    assert!(
        prune[keep..].lines().nth(2).unwrap().contains("in $live"),
        "the version count must read the live objects"
    );
    let stale = position(&prune, "$stale = [Collections", keep);
    assert!(
        prune[stale..].lines().nth(1).unwrap().contains("in $live"),
        "the stale pick must read the live objects"
    );
    let nupkg = position(&prune, "if ($isNupkg) {", stale);
    let delete = position(&prune, "-Method Delete", nupkg);
    let replace = position(&prune, "Publish-R2Object", nupkg);
    assert!(
        replace < delete && prune[replace..delete].contains("-CacheControl 'no-store'"),
        "old nupkgs must be replaced by a no-store tombstone, not deleted"
    );
}

fn script_files() -> Vec<std::path::PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools");
    let mut paths = Vec::new();
    collect_scripts(&directory, &mut paths);
    paths.sort();
    assert!(!paths.is_empty(), "no PowerShell scripts");
    paths
}

fn collect_scripts(directory: &Path, paths: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
    {
        let path = entry
            .unwrap_or_else(|error| panic!("read script entry: {error}"))
            .path();
        if path.is_dir() {
            collect_scripts(&path, paths);
        } else if path.extension().is_some_and(|extension| extension == "ps1") {
            paths.push(path);
        }
    }
}

fn relative_path(path: &Path) -> String {
    path.strip_prefix(env!("CARGO_MANIFEST_DIR"))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn release_script_errors(file: &str, text: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let mut discovers_nupkg = false;
    let mut rebuilds_checksums = false;
    let mut rebuild_line = 0;
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        match line_exception::exemption(line) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(message) => {
                errors.push(format!("{file}:{line_number}: {message}"));
                continue;
            }
        }
        let code = line_exception::code_before_comment(line);
        if code.contains("-win-full.nupkg") {
            errors.push(format!(
                "{file}:{line_number}: do not require a full nupkg whose name inserts the channel (`-win-full.nupkg`). vpk writes `SkilvellaApp-<version>-full.nupkg`. Discover the single `SkilvellaApp-*-full.nupkg` in tools/pack-windows-installer.ps1"
            ));
        }
        if code.contains("SkilvellaApp-*-full.nupkg") {
            discovers_nupkg = true;
        }
        if !rebuilds_checksums && (code.contains("$expectedSums") || code.contains("$($hashes[")) {
            rebuilds_checksums = true;
            rebuild_line = line_number;
        }
    }
    if file.ends_with("pack-windows-installer.ps1") && !discovers_nupkg {
        errors.push(format!(
            "{file}: find the one `SkilvellaApp-*-full.nupkg` that vpk wrote. Do not build `SkilvellaApp-$version-win-full.nupkg`"
        ));
    }
    if file.ends_with("publish-portable-r2.ps1") && rebuilds_checksums {
        errors.push(format!(
            "{file}:{rebuild_line}: do not rebuild SHA256SUMS.txt from the `$assets` order. Parse each line and compare that hash to the named file, the same way `checksum` in src/update.rs does. Joining hashes in script order failed the 1.1.9 publish"
        ));
    }
    errors
}
