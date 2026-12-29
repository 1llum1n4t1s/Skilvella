//! ライブラリの失敗理由を、画面に出す要約と原文に分ける。
//!
//! ライブラリ・MCP・ログの文は変えず、管理画面で出すときだけ辞書の文にする。

use super::i18n::Locale;
use crate::model::SkillClient;

/// 画面に出す要約と、要約だけでは分からない場合の原文。
pub(super) struct ErrorText {
    pub(super) summary: String,
    pub(super) detail: Option<String>,
}

/// 定型の失敗文の先頭 → 利用者向けの原文キー。
const MESSAGES: &[(&str, &str)] = &[
    ("Invalid relative path", FOLDER_NAME),
    ("Invalid Windows relative path", FOLDER_NAME),
    ("Path must stay within its source", FOLDER_NAME),
    ("Path is excluded from the library", FOLDER_NAME),
    ("Windows path aliases are forbidden", FOLDER_NAME),
    ("Parent traversal is forbidden", FOLDER_NAME),
    ("Path escapes source", FOLDER_NAME),
    ("Symbolic links are forbidden", LINK),
    ("Reparse points are forbidden", LINK),
    // 利用者が選んだフォルダーの検査。"Cannot read" より先に照合する。
    (
        "Source directory does not exist",
        "フォルダーが見つかりません。",
    ),
    (
        "Directory must be absolute",
        "フォルダーは絶対パスで入力してください。",
    ),
    (
        "Source must be a directory",
        "指定した場所はフォルダーではありません。",
    ),
    (
        "Cannot read source directory",
        "フォルダーを読み取れません。場所と権限を確認してください。",
    ),
    (
        "Source path must be valid UTF-8",
        "パスに使えない文字が含まれています。",
    ),
    (
        "Source and library data directories must not overlap",
        "Skilvellaのデータフォルダーと重なるフォルダーは追加できません。",
    ),
    (
        "Source directories overlap",
        "管理中の別のフォルダーと親子関係にある場所は指定できません。",
    ),
    // 更新操作の理由。
    (
        "Another update operation is already in progress",
        "別の更新操作が進行中です。",
    ),
    (
        "An update is already in progress",
        "別の更新操作が進行中です。",
    ),
    (
        "Another process is updating this executable",
        "別のプロセスが実行ファイルを更新中です。",
    ),
    (
        "The installed version is already current",
        "お使いの版はすでに最新です。",
    ),
    ("Cannot read", UNREADABLE),
    ("Cannot inspect path", UNREADABLE),
    (
        "File is not UTF-8 text",
        "文字コードがUTF-8ではありません。",
    ),
    ("File exceeds size limit", "ファイルが大きすぎます。"),
    ("Content exceeds 2 MiB", "本文は2 MiBまでです。"),
    ("Conflict: file changed externally", CHANGED),
    ("Conflict: file appeared externally", CHANGED),
    ("SKILL.md must start with YAML frontmatter", FRONTMATTER),
    ("Unclosed YAML frontmatter", FRONTMATTER),
    ("Frontmatter must be a YAML mapping", YAML_SYNTAX),
    ("Expected one YAML document", YAML_SYNTAX),
    (
        "Frontmatter name must be",
        "YAMLヘッダーの name を入力してください。",
    ),
    (
        "Frontmatter description must be",
        "YAMLヘッダーの description を入力してください。",
    ),
    (
        "A skill with the same name already exists",
        "同じフォルダーに同名のスキルがあります。",
    ),
    (
        "A skill already exists in this directory",
        "この場所には既にスキルがあります。",
    ),
    ("Too many tags", "タグが多すぎます。"),
    ("Tag is too long", "タグが長すぎます。"),
    ("Category is too long", "カテゴリが長すぎます。"),
    // 値を埋め込む日本語の失敗文。
    (
        "YAMLヘッダーの入れ子が深すぎます",
        "YAMLヘッダーの入れ子が深すぎます（上限64段）。項目の階層を浅くしてください。",
    ),
    (
        "フォルダー移行を復旧できません。",
        "フォルダー移行を復旧できません。",
    ),
    (
        "移行元と移動先の状態を自動判定できません。",
        "移行元と移動先の状態を自動判定できません。",
    ),
];
const FOLDER_NAME: &str =
    "フォルダー名が不正です。選んだフォルダーの中の相対パスを入力してください。";
const LINK: &str = "リンクを含む場所は使えません。";
const UNREADABLE: &str = "ファイルを読み取れません。場所と権限を確認してください。";
const CHANGED: &str = "ファイルが外部で変更されています。再読み込みしてください。";
/// 下書きを保持する画面では、下書きを失う再読み込みは促さない。
pub(super) fn keep_draft(locale: Locale, mut text: ErrorText) -> ErrorText {
    if text.summary == locale.text(CHANGED) {
        text.summary = locale.text(CHANGED_KEEP_DRAFT).to_owned();
    }
    text
}

const CHANGED_KEEP_DRAFT: &str = "ファイルが外部で変更されています。";
const FRONTMATTER: &str = "SKILL.md の先頭に --- で囲んだYAMLヘッダーが必要です。";
const YAML_SYNTAX: &str = "YAMLの書き方を確認してください。";

const YAML_LOCATION: &str = "SKILL.md の{line}行目付近で、YAMLヘッダーを読み取れません。";
/// YAMLの失敗理由に含まれる語 → 直し方。上から順に照合する。
const YAML_REASONS: &[(&[&str], &str)] = &[
    (
        &["項目名が重複"],
        "項目名が重複しています。同じ階層では項目名を1つにしてください。",
    ),
    (
        &["flow sequence", "flow mapping"],
        "かっこの閉じ忘れか、区切りのカンマの不足があります。",
    ),
    (
        &["quoted scalar"],
        "引用符の閉じ忘れか、使えない文字があります。",
    ),
    (
        &["tab"],
        "タブは使えません。半角スペースで字下げしてください。",
    ),
    (
        &["mapping values are not allowed"],
        "値に「: 」を含むときは、値全体を引用符で囲んでください。",
    ),
    (&["indentation", "block"], "字下げを確認してください。"),
];

pub(super) fn describe(locale: Locale, raw: &str) -> ErrorText {
    let summary = if let Some((target, reason)) = raw
        .strip_prefix(FORGET_HEAD)
        .and_then(|rest| rest.split_once("）: "))
    {
        let reason = describe(locale, reason).summary;
        locale.format(FORGET_ABORTED, &[("target", target), ("reason", &reason)])
    } else if let Some(line) = crate::library::yaml_error_line(raw) {
        // 該当行の引用は利用者の本文なので、理由の分類には使わない。
        let reason = raw.split("。該当行: ").next().unwrap_or(raw);
        let advice = YAML_REASONS
            .iter()
            .find(|(words, _)| words.iter().any(|word| reason.contains(word)))
            .map_or(YAML_SYNTAX, |(_, advice)| advice);
        let location = locale.format(YAML_LOCATION, &[("line", &line.to_string())]);
        format!("{location}{}{}", locale.separator(), locale.text(advice))
    } else if let Some((_, key)) = MESSAGES.iter().find(|(head, _)| raw.starts_with(head)) {
        locale.text(key).to_owned()
    } else if let Some((head, _)) = raw.split_once(": ").filter(|(head, _)| is_japanese(head)) {
        // 原因が続く日本語の定型文は、先頭の文だけを訳す。
        locale.text(head).to_owned()
    } else {
        // 辞書にある定型文は訳し、ない技術的な詳細は原文のまま出す。
        return ErrorText {
            summary: locale.text(raw).to_owned(),
            detail: None,
        };
    };
    ErrorText {
        summary,
        detail: Some(raw.to_owned()),
    }
}

const FORGET_HEAD: &str = "削除を中止しました（対象: ";
const FORGET_ABORTED: &str = "削除を中止しました（対象: {target}）: {reason}";

/// 同期状態の欄に保存した失敗文を、表示言語へ置き換える。保存する値は変えない。
///
/// 各行は、同期先の表示名（`{表示名}: `）が付くことがある。定型でない行はそのまま返す。
pub(super) fn sync_error(locale: Locale, raw: &str) -> String {
    raw.split('\n')
        .map(|line| {
            let body = SkillClient::ALL
                .iter()
                .find_map(|client| line.strip_prefix(client.label())?.strip_prefix(": "))
                .unwrap_or(line);
            let prefix = &line[..line.len() - body.len()];
            match sync_message(locale, body) {
                Some(message) => format!("{prefix}{message}"),
                None => line.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 値を埋め込んだ日本語の同期失敗文から値を取り出し、訳文へ当てはめる。
fn sync_message(locale: Locale, body: &str) -> Option<String> {
    if let Some((client, reason)) = body.split_once("の入口リンクを更新できません: ")
    {
        return Some(locale.format(LINK_FAILED, &[("client", client), ("reason", reason)]));
    }
    if let Some((client, rest)) = body.split_once("の探索先 ")
        && let Some((path, names)) = rest.split_once(
            " に同名のスキルがあるため、入口のリンクを作成しませんでした（上書きしません）: ",
        )
    {
        return Some(locale.format(
            LINK_CONFLICT,
            &[("client", client), ("path", path), ("names", names)],
        ));
    }
    INDEX_MESSAGES.iter().find_map(|key| {
        let (head, tail) = key.split_once("{path}")?;
        let (path, cause) = body.strip_prefix(head)?.split_once(tail)?;
        // 原因（`: …`）は技術的な詳細なので、原文のまま続ける。
        Some(locale.format(key, &[("path", path)]) + cause)
    })
}

const LINK_FAILED: &str = "{client}の入口リンクを更新できません: {reason}";
const LINK_CONFLICT: &str = "{client}の探索先 {path} に同名のスキルがあるため、入口のリンクを作成しませんでした（上書きしません）: {names}";
const INDEX_MESSAGES: &[&str] = &[
    "呼び出し入口の索引の一時領域 {path} を安全に清掃できません。利用者の編集または未完の索引一時ファイルを確認して再試行してください",
    "呼び出し入口の索引ファイル {path} を作成できません。未完の索引一時ファイルを確認して再試行してください",
];

pub(super) fn is_japanese(text: &str) -> bool {
    text.chars().any(|c| ('ぁ'..='ヿ').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rust側だけで使うキーは、テンプレートの検査に掛からないためここで確かめる。
    #[test]
    fn error_keys_exist_in_every_catalog() {
        let keys = MESSAGES
            .iter()
            .map(|(_, key)| *key)
            .chain(YAML_REASONS.iter().map(|(_, key)| *key))
            .chain([
                YAML_LOCATION,
                YAML_SYNTAX,
                LINK_FAILED,
                LINK_CONFLICT,
                CHANGED_KEEP_DRAFT,
                FORGET_ABORTED,
            ])
            .chain(INDEX_MESSAGES.iter().copied());
        for key in keys {
            Locale::assert_translated(key);
        }
    }

    /// 削除中止の理由にOSの原因が続いても、要約には定型文だけを訳して出し、原因は詳細に残す。
    #[test]
    fn forget_reason_cause_stays_in_the_detail() {
        let raw = "削除を中止しました（対象: a/b）: ソースを確認できません。接続・権限を確認してください。: os cause";
        let text = describe(Locale::english(), raw);
        assert!(!text.summary.contains("os cause"), "{}", text.summary);
        assert!(!is_japanese(&text.summary), "{}", text.summary);
        assert_eq!(text.detail.as_deref(), Some(raw));
    }

    /// ライブラリの日本語の失敗文は `describe` を通って画面に出るため、辞書か対応表が要る。
    #[test]
    fn library_failure_messages_are_translated() {
        let sources = [
            include_str!("../lib.rs"),
            include_str!("../library.rs"),
            include_str!("../library/undo.rs"),
        ];
        let mut checked = 0;
        for source in sources {
            let source = source.replace("\r\n", "\n");
            let body = source.split("#[cfg(test)]\nmod tests").next().unwrap();
            // 行末の `\` で続く文字列は1行につなぐ。
            let body = body.split("\\\n").map(str::trim_start).collect::<String>();
            for marker in ["bail!(", "ensure!(", "anyhow!(", "context("] {
                for call in body.split(marker).skip(1) {
                    let statement = call.split(';').next().unwrap();
                    let Some(message) = statement
                        .split('"')
                        .skip(1)
                        .step_by(2)
                        .find(|literal| is_japanese(literal))
                    else {
                        continue;
                    };
                    // `{label}` で始まる文と索引の文は同期状態の欄に保存し、`sync_error` が訳す。
                    if message.starts_with('{') || message.starts_with("呼び出し入口の索引")
                    {
                        // 埋め込む値を仮の文字にして、訳文に日本語が残らないことを確かめる。
                        let sample = message
                            .split('{')
                            .enumerate()
                            .map(|(index, part)| match part.split_once('}') {
                                Some((_, rest)) if index > 0 => format!("x{rest}"),
                                _ => part.to_owned(),
                            })
                            .collect::<String>();
                        let line = format!("Claude Code: {sample}");
                        let translated = sync_error(Locale::english(), &line);
                        assert!(!is_japanese(&translated), "{translated}");
                        assert_eq!(sync_error(Locale::japanese(), &line), line);
                        checked += 1;
                        continue;
                    }
                    if MESSAGES.iter().any(|(head, _)| message.starts_with(head))
                        || message.starts_with(YAML_LOCATION_HEAD)
                    {
                        continue;
                    }
                    Locale::assert_translated(message);
                    checked += 1;
                }
            }
        }
        assert!(checked > 30, "{checked}");
    }

    /// 解析の失敗は行番号を読み取って組み立て直す。
    const YAML_LOCATION_HEAD: &str = "YAMLヘッダーのエラー";
}
