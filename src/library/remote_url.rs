//! 取得元のリモートURLを、外部コマンドを使わずGitの設定ファイルから読む。
//! 読むのは登録フォルダー内の `.gitmodules`・`.git`（ファイルの場合は `gitdir:` の先）・`config` だけで、
//! リンク・登録フォルダー外・大きすぎるファイルは辿らず、読めなければURL無しとする。
use super::reject_links;
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// 各取得元（`.` はフォルダー自体）の表示用URL。読めない取得元は含めない。
pub(super) fn collect(root: &Path, names: &[String]) -> BTreeMap<String, String> {
    let modules = read_limited(&root.join(".gitmodules"))
        .map(|text| sections(&text))
        .unwrap_or_default();
    names
        .iter()
        .filter_map(|name| find(root, &modules, name).map(|url| (name.clone(), url)))
        .collect()
}

/// 保存値を画面へ渡す前の確認。保存形式が壊れていてもhttp(s)以外はリンクにしない。
pub(super) fn displayable(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn find(root: &Path, modules: &[Section], name: &str) -> Option<String> {
    let repository = if name == "." {
        root.to_path_buf()
    } else {
        root.join(name)
    };
    let submodule = (name != ".")
        .then(|| submodule_url(modules, name))
        .flatten();
    submodule.or_else(|| origin_url(root, &repository))
}

fn read_limited(path: &Path) -> Option<String> {
    reject_links(path).ok()?;
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn submodule_url(modules: &[Section], name: &str) -> Option<String> {
    modules
        .iter()
        .filter(|section| section.name == "submodule")
        .filter(|section| {
            value(section, "path").is_some_and(|path| path.trim_end_matches('/') == name)
        })
        .find_map(|section| value(section, "url").and_then(normalize))
}

fn origin_url(root: &Path, repository: &Path) -> Option<String> {
    let marker = repository.join(".git");
    let gitdir = if fs::symlink_metadata(&marker).ok()?.is_dir() {
        marker
    } else {
        let text = read_limited(&marker)?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
        let resolved = lexical(&repository.join(target));
        if !resolved.starts_with(lexical(root)) {
            return None;
        }
        resolved
    };
    let text = read_limited(&gitdir.join("config"))?;
    sections(&text)
        .iter()
        .filter(|section| section.name == "remote" && section.sub.as_deref() == Some("origin"))
        .find_map(|section| value(section, "url").and_then(normalize))
}

/// `..` と `.` を文字列上で畳む（リンクの検査は別に `reject_links` で行う）。
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

struct Section {
    name: String,
    sub: Option<String>,
    entries: Vec<(String, String)>,
}

fn value<'a>(section: &'a Section, key: &str) -> Option<&'a str> {
    section
        .entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Gitの設定ファイル（`[name "sub"]` と `key = value`）の最小限の読み取り。
fn sections(text: &str) -> Vec<Section> {
    let mut list: Vec<Section> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.split(']').next()) {
            let (name, sub) = match header.split_once('"') {
                Some((name, rest)) => (name.trim(), Some(rest.trim_end_matches('"').to_owned())),
                None => (header.trim(), None),
            };
            list.push(Section {
                name: name.to_ascii_lowercase(),
                sub,
                entries: Vec::new(),
            });
        } else if let (Some(section), Some((key, val))) = (list.last_mut(), line.split_once('=')) {
            let val = val.trim().trim_matches('"').to_owned();
            section.entries.push((key.trim().to_owned(), val));
        }
    }
    list
}

/// 表示用のhttp(s) URLへ正規化する。認証情報・末尾の `.git` を除き、
/// http(s)にできないもの（相対パス・ローカルパス・未対応のスキーム）は `None`。
pub(super) fn normalize(raw: &str) -> Option<String> {
    let raw = raw.trim();
    // ssh・git・scp形式のホストはSSH別名や短縮名のことがあるため、`.` を含むものだけを扱う。
    let (scheme, host, path, needs_dot) = if let Some((scheme, rest)) = raw.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        match scheme {
            "https" | "http" => (scheme, host, path, false),
            "ssh" | "git" => ("https", host.split(':').next()?, path, true),
            _ => return None,
        }
    } else {
        // scp形式 `[user@]host:path`。ローカルの相対・絶対パスとWindowsのドライブは除く。
        let (authority, path) = raw.split_once(':')?;
        let host = authority.rsplit('@').next()?;
        if host.len() < 2 || raw.starts_with(['.', '/']) || authority.contains('/') {
            return None;
        }
        ("https", host, path, true)
    };
    if needs_dot && !host.contains('.') {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    let valid_host = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
    let valid_path = !path.is_empty()
        && !path.split('/').any(|part| part == ".." || part == ".")
        && !path
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || "\"'<>\\".contains(c));
    (valid_host && valid_path).then(|| format!("{scheme}://{host}/{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_to_displayable_urls() {
        for (raw, expected) in [
            (
                "git@github.com:owner/repo.git",
                Some("https://github.com/owner/repo"),
            ),
            (
                "https://user:pass@example.com/o/r.git",
                Some("https://example.com/o/r"),
            ),
            (
                "https://example.com:8443/o/r/",
                Some("https://example.com:8443/o/r"),
            ),
            (
                "ssh://git@host.example:22/o/r.git",
                Some("https://host.example/o/r"),
            ),
            ("http://example.com/o/r", Some("http://example.com/o/r")),
            ("git@github-work:owner/repo.git", None),
            ("gh:owner/repo", None),
            ("ssh://git@alias/o/r.git", None),
            ("git://alias/o/r.git", None),
            (
                "https://example.com/o/r.git?tab=x#frag",
                Some("https://example.com/o/r"),
            ),
            (
                "git@example.com:o/r.git#readme",
                Some("https://example.com/o/r"),
            ),
            ("https://example.com/?x=1", None),
            ("../sibling.git", None),
            ("/srv/git/repo.git", None),
            (r"C:\work\repo", None),
            ("file:///srv/repo.git", None),
            ("https://example.com/", None),
            ("https://example.com/a/../b", None),
        ] {
            assert_eq!(normalize(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn reads_sections_and_subsections() {
        let list = sections("[remote \"origin\"]\n\turl = u1\n[Submodule \"x\"]\npath=p\n");
        assert_eq!(list[0].sub.as_deref(), Some("origin"));
        assert_eq!(value(&list[0], "URL"), Some("u1"));
        assert_eq!(
            (list[1].name.as_str(), value(&list[1], "path")),
            ("submodule", Some("p"))
        );
    }
}
