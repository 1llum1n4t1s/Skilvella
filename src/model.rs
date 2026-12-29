use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexSkillPolicy {
    pub automatic: bool,
    pub command: bool,
}

impl CodexSkillPolicy {
    /// フォーム・URLで使う呼び出し方式の名前と値の対応。
    pub const MODES: [(&'static str, bool, bool); 4] = [
        ("search", false, false),
        ("command", false, true),
        ("automatic_only", true, false),
        ("automatic", true, true),
    ];

    pub fn from_mode(mode: &str) -> Option<Self> {
        Self::MODES.iter().find_map(|&(name, automatic, command)| {
            (name == mode).then_some(Self { automatic, command })
        })
    }

    /// `from_mode` の逆引き。
    pub fn mode_name(&self) -> &'static str {
        Self::MODES
            .iter()
            .find_map(|&(name, automatic, command)| {
                (automatic == self.automatic && command == self.command).then_some(name)
            })
            .unwrap_or_default()
    }
}

/// 呼び出し方式ごとの件数。方式の条件を除いた検索条件に一致するスキルを数える。
/// 保存値が壊れたスキルはどれにも数えない。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PolicyCounts {
    pub search: usize,
    pub command: usize,
    pub automatic_only: usize,
    pub automatic: usize,
}

impl PolicyCounts {
    pub(crate) fn add(&mut self, mode: &str) {
        match mode {
            "search" => self.search += 1,
            "command" => self.command += 1,
            "automatic_only" => self.automatic_only += 1,
            "automatic" => self.automatic += 1,
            _ => {}
        }
    }
}

/// 呼び出し入口の同期状態。設定はクライアントごとに別キーへ保存する。
/// 名前は互換のためCodex時代のまま残し、他のクライアントでも同じ形を使う。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CodexSyncSettings {
    pub enabled: bool,
    /// 生成物（SKILL.md群）を置く所有フォルダー。表示用で保存値は読み出し時に再計算する。
    pub path: String,
    /// 探索先へリンクを張るクライアント（Claude Code・GitHub Copilot・Devin）のリンク置き場。表示用。
    #[serde(default)]
    pub link_path: String,
    pub last_error: String,
    pub exported: usize,
}

/// スキル呼び出し入口の同期先クライアント。
///
/// - Codex: `~/.agents/skills/skilvella/` へ実ファイル（入れ子を探索するため一括配置できる）
/// - Claude Code: `~/.claude/skills/` 直下1階層しか探索しないため、生成物を
///   `~/.claude/skilvella/skills/` に置き、`~/.claude/skills/<name>` へリンクを張る
/// - Grok: `~/.grok/skills/skilvella/` へ実ファイル（入れ子を探索する）
/// - Cursor: `~/.cursor/skills/skilvella/` へ実ファイル（入れ子を探索する。リンクを辿らない
///   既知の不具合があるため、リンクは使わない）
/// - GitHub Copilot: CLIは `~/.copilot/skills/<name>/SKILL.md` の1階層だけを探索するため、
///   Claude Codeと同じく生成物を `~/.copilot/skilvella/skills/` に置き、リンクを張る
/// - Devin: 設定フォルダー（Windowsは `%APPDATA%\devin`、他は `~/.config/devin`）の
///   `skills/<name>` へ、Claude Codeと同じくリンクを張る（探索の深さが未確認のため）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillClient {
    Codex,
    Claude,
    Grok,
    Cursor,
    Copilot,
    Devin,
}

impl SkillClient {
    /// 同期・表示の順序。Codexを先頭に置き、既存の表示順を保ったまま新しいクライアントを後ろへ足す。
    pub const ALL: [Self; 6] = [
        Self::Codex,
        Self::Claude,
        Self::Grok,
        Self::Cursor,
        Self::Copilot,
        Self::Devin,
    ];

    /// フォーム・JSONで使う識別子。
    pub fn key(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::Cursor => "cursor",
            Self::Copilot => "copilot",
            Self::Devin => "devin",
        }
    }

    /// 画面表示名（製品名のため翻訳しない）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Grok => "Grok",
            Self::Cursor => "Cursor",
            Self::Copilot => "GitHub Copilot",
            Self::Devin => "Devin",
        }
    }

    /// 自動選択のみ（コマンドなし）のとき、frontmatterの `user-invocable: false` で
    /// / メニューから隠せるか。Claude Code・Grok・GitHub Copilotだけが対応し、
    /// Codex・Cursor・Devinには隠す手段がない。
    pub fn hides_automatic_only_command(self) -> bool {
        matches!(self, Self::Claude | Self::Grok | Self::Copilot)
    }

    /// 入口名からクライアントで入力する呼び出しコマンドを作る。
    /// Codexはスキルを `$name` で明示し、他のクライアントは `/name` で呼び出す。
    pub fn command(self, name: &str) -> String {
        match self {
            Self::Codex => format!("${name}"),
            Self::Claude | Self::Grok | Self::Cursor | Self::Copilot | Self::Devin => {
                format!("/{name}")
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DirectorySettings {
    pub mode: String,
    pub path: String,
    pub custom_path: String,
    pub detected_path: String,
    pub source_alias: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Source {
    pub alias: String,
    pub display_name: String,
    pub path: String,
    pub skill_count: usize,
    pub error_count: usize,
    pub native_discovery: bool,
    pub native_discovery_unknown: bool,
    /// 最後の走査でフォルダーを開けなかった（移動・削除・切断など）。表示にだけ使い、
    /// 描画のたびにファイルシステムを調べないよう、走査時に保存した値を読む。
    pub unavailable: bool,
}

impl Source {
    pub fn label(&self) -> String {
        Self::format_label(&self.alias, &self.display_name)
    }

    pub(crate) fn format_label(alias: &str, display_name: &str) -> String {
        if display_name == alias {
            alias.to_owned()
        } else {
            format!("{display_name} ({alias})")
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SkillSummary {
    pub id: String,
    pub source: String,
    pub relative_path: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub category: String,
    pub published: bool,
    pub error: Option<String>,
    pub duplicate: bool,
    pub missing: bool,
    pub updated_at: String,
}

impl SkillSummary {
    /// 画面に出す名前。`name` が空なら `relative_path` を使う。
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.relative_path
        } else {
            &self.name
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub created_at: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SkillDetail {
    pub codex_policy: CodexSkillPolicy,
    pub summary: SkillSummary,
    pub needs_rescan: bool,
    pub content: String,
    pub revision: String,
    pub files: Vec<String>,
    /// 読めないフォルダーなどがあり、`files` に含められなかった範囲がある。
    #[serde(skip)]
    pub files_incomplete: bool,
    pub history: Vec<HistoryEntry>,
    /// スキルの原本フォルダー（`SKILL.md` のあるフォルダー）の絶対パス。
    /// 公開判定を通ったMCPの `load_skill` だけが返し、画面・APIの直列化には含めない。
    #[serde(skip)]
    pub base_dir: String,
}

fn trimmed<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(String::deserialize(deserializer)?.trim().to_owned())
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(default)]
pub struct SearchQuery {
    #[serde(deserialize_with = "trimmed")]
    pub q: String,
    pub source: String,
    #[serde(deserialize_with = "trimmed")]
    pub tag: String,
    #[serde(deserialize_with = "trimmed")]
    pub category: String,
    pub status: String,
    /// 呼び出し方式（`CodexSkillPolicy::MODES` の名前）。空なら絞り込まない。
    pub policy: String,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Clone, Debug, Deserialize, Default)]
#[serde(default)]
pub struct RepositorySelection {
    pub repository_source: String,
    pub repository: String,
}

#[derive(Clone, Debug)]
pub struct RepositoryGroup {
    pub source: String,
    pub repository: String,
    pub count: usize,
    pub missing: usize,
    pub available: usize,
    pub unknown: bool,
    /// リポジトリを開けるhttp(s) URL。取得できない取得元ではNone。
    pub url: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SearchResults {
    pub skills: Vec<SkillSummary>,
    pub total: usize,
    pub indexed_at: String,
    /// 画面の選択肢に添える件数。MCPの `search_skills` は構造体をそのまま返すため含めない。
    #[serde(skip)]
    pub policy_counts: PolicyCounts,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ScanReport {
    pub indexed: usize,
    pub errors: usize,
    pub missing: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SkillMetadata {
    pub tags: Vec<String>,
    pub category: String,
    pub published: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SkillFile {
    pub revision: String,
    pub path: String,
    pub text: String,
    pub start_line: usize,
    pub total_lines: usize,
}

/// フォルダー登録で利用者に原因と対処を示す必要がある失敗。
///
/// 管理画面はこの型を取り出して翻訳済みの文言に置き換える。英語の `Display` は
/// ログ・テスト・MCP以外の呼び出し元向けで、既存テストが参照する語（`overlap`）を保つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderError {
    /// 同じフォルダーが既に管理中。`name` は管理中の表示名。
    AlreadyRegistered { name: String },
    /// 管理中のフォルダーと親子関係にある。`name` / `path` は重なる側のフォルダー。
    Overlaps { name: String, path: String },
    /// Skilvellaのデータフォルダーと重なる。
    OverlapsData,
    /// 場所の変更先が、別の有効なフォルダーとして管理中。先にそちらを管理から外す必要がある。
    RelocationTargetManaged { name: String },
}

impl std::fmt::Display for FolderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RelocationTargetManaged { name } => write!(
                f,
                "The new location is already managed as \"{name}\"; remove that folder first"
            ),
            Self::AlreadyRegistered { name } => {
                write!(f, "This folder is already managed as \"{name}\"")
            }
            Self::Overlaps { name, path } => write!(
                f,
                "Source directories overlap with \"{name}\" ({path}); remove one of them first"
            ),
            Self::OverlapsData => {
                f.write_str("Source and library data directories must not overlap")
            }
        }
    }
}

impl std::error::Error for FolderError {}
