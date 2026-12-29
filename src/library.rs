use crate::model::*;
mod fuzzy;
mod remote_url;
mod undo;
pub use undo::{BulkRecord, BulkUndoStore};
mod codex_index {
    use super::{
        CONTENT_LIMIT, Library, RECORD_LIMIT, SEARCH_ONLY_KEY, SOURCE_UNAVAILABLE_PREFIX,
        Subcommand, delete_setting, detect_subcommands, frontmatter_body, frontmatter_yaml, parse,
        plain_path, put, read_text, reject_links, replace_record, revision, safe_join, setting,
        setting_json,
    };
    use crate::model::{CodexSkillPolicy, CodexSyncSettings, SkillClient};
    use anyhow::{Context, Result, bail, ensure};
    use rusqlite::{Connection, OptionalExtension};
    use serde::{Deserialize, Serialize};
    use std::{
        collections::{BTreeMap, BTreeSet, HashMap, HashSet},
        fs,
        io::Write,
        path::{Path, PathBuf},
    };

    #[derive(Clone, Default, Serialize, Deserialize)]
    struct Manifest {
        owner: PathBuf,
        root: PathBuf,
        files: BTreeMap<String, String>,
    }
    #[derive(Serialize, Deserialize)]
    struct Pending {
        previous: Manifest,
        next: Manifest,
        stage: PathBuf,
        retired: PathBuf,
    }
    #[derive(Serialize, Deserialize)]
    struct Staged {
        manifest: Manifest,
        path: PathBuf,
    }
    /// 同期1回の中で、クライアント間で原本の読み取り結果を使い回す表（キーはEntryRowの全列）。
    type EntryCache = HashMap<(String, String, String, String), Option<Entry>>;
    #[derive(Clone)]
    struct Entry {
        name: String,
        description: String,
        /// Claude Code の入口へ引き継ぐfrontmatter行（空、または改行終わりの行の連結）。
        claude_frontmatter: String,
        /// `context: fork` の Claude Code 入口へ原本本文を埋め込む場合だけ持つ。
        embedded: Option<Embedded>,
        /// 原本のコマンド表から見つけた分岐（`context: fork` の原本は空）。
        subcommands: Vec<Subcommand>,
        source: String,
        relative_path: String,
    }
    /// 派生入口を作る親スキルの情報（同期1回の中で、全スキルの主入口を入れた後に使う）。
    struct DerivedParent {
        id: String,
        /// 主入口の名前（派生入口名の接頭辞）。
        name: String,
        /// 本文に示す原本の名前。
        original: String,
        /// 親の `model`・`effort` 行（Claude Code の入口だけへ引き継ぐ）。
        inherited: String,
        subs: Vec<Subcommand>,
    }
    /// 入口へ埋め込む原本本文と、埋め込み版の入口が引き継ぐfrontmatter行（`arguments` を含む）。
    #[derive(Clone)]
    struct Embedded {
        body: String,
        frontmatter: String,
        /// 原本フォルダーの絶対パス（前置き文へ埋め込む）。
        base_dir: String,
    }
    /// 入口生成に必要な索引の列（`ENTRY_ROWS_SQL` の1本のクエリで読む）。
    #[derive(Clone)]
    struct EntryRow {
        source: String,
        relative_path: String,
        revision: String,
        root: String,
    }
    /// 入口生成と管理画面の分岐表示が共有する行クエリ。公開条件と並び順を同一に保つ。
    /// ポリシーの生JSON（未設定はNULL）を同じ行で読み、解析は呼び出し側が行う。
    const ENTRY_ROWS_SQL: &str = "SELECT k.id,p.value,k.source,k.relative_path,k.revision,s.path FROM skills k JOIN sources s ON s.alias=k.source LEFT JOIN settings p ON p.key='codex_policy:'||k.id WHERE s.active=1 AND k.published=1 AND k.missing=0 AND k.error IS NULL ORDER BY k.id";
    /// `ENTRY_ROWS_SQL` の1行を（id, ポリシーの生JSON, 入口の行）にする。
    fn entry_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, Option<String>, EntryRow)> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            EntryRow {
                source: r.get(2)?,
                relative_path: r.get(3)?,
                revision: r.get(4)?,
                root: r.get(5)?,
            },
        ))
    }

    // 個別の入口と検索の入口で、直接接続・集約接続の案内を共通化する。
    const MCP_ACCESS: &str = "MCP tool access: use the connected Skilvella tools directly when available, including their advertised namespace. If Toolport is available, use toolport_search_tools to discover each required capability (query: load_skill, read_skill_file, or search_skills), then invoke the exact returned tool name with toolport_call_tool, passing the tool parameters inside arguments. Do not guess a server prefix or treat a tool missing from the initial tool list as a disconnected MCP. If the Toolport helpers are deferred, discover them in the available tool inventory first. Only report MCP as unavailable after tool discovery or an actual MCP request fails; include that failure. Load one skill at a time; follow load_skill next until null and concatenate all content before acting. Read each needed reference one at a time with read_skill_file, retrieving every byte page of each needed line range before acting and using next_start_line only when more lines are needed; concatenate byte pages directly and insert a newline between line windows; keep start_line and max_lines unchanged for next_text_offset, then set start_line to next_start_line and reset text_offset to 0; pass returned revisions on continuation. To run a script named by a relative path in the skill text, use the absolute path base_dir (returned by load_skill) plus that path; the Skilvella server never executes anything. Never replace MCP retrieval with local skill files.\n";

    /// 本文を埋め込む入口の前置き文（`{id}` は固定idのJSON表記、`{base_dir}` は原本フォルダーの絶対パス）。`$` を含めない。
    const EMBEDDED_PREAMBLE: &str = "Skilvella embedded the published skill with the fixed id {id} below. Do not read it again with load_skill. Its original folder is \"{base_dir}\": run a relative script path in the skill text (for example scripts/tool) as that folder plus the path. Read the other files this skill refers to (relative links, references) with read_skill_file using this id. The Skilvella server never executes anything.";
    /// 本文を埋め込む入口の末尾注記。`MCP_ACCESS` から load_skill の手順を除いた版。`$` を含めない。
    const EMBEDDED_NOTES: &str = "If a final `ARGUMENTS:` line follows, use it as this skill's input.\nMCP tool access: use the connected Skilvella tools directly when available, including their advertised namespace. If Toolport is available, use toolport_search_tools to discover the required capability (query: read_skill_file), then invoke the exact returned tool name with toolport_call_tool, passing the tool parameters inside arguments. Do not guess a server prefix or treat a tool missing from the initial tool list as a disconnected MCP. If the Toolport helpers are deferred, discover them in the available tool inventory first. Only report MCP as unavailable after tool discovery or an actual MCP request fails; include that failure. Read each needed reference one at a time with read_skill_file, retrieving every byte page of each needed line range before acting and using next_start_line only when more lines are needed; concatenate byte pages directly and insert a newline between line windows; keep start_line and max_lines unchanged for next_text_offset, then set start_line to next_start_line and reset text_offset to 0; pass returned revisions on continuation. Never replace MCP retrieval with local skill files.\n";

    // settingsの読書き（setting / setting_json / put）は親モジュールで共用する。
    /// クライアントごとの同期設定キー。Codexは旧版と同じキーを使い、既存設定をそのまま引き継ぐ。
    fn settings_key(client: SkillClient) -> &'static str {
        match client {
            SkillClient::Codex => "codex_sync",
            SkillClient::Claude => "claude_sync",
            SkillClient::Grok => "grok_sync",
            SkillClient::Cursor => "cursor_sync",
            SkillClient::Copilot => "copilot_sync",
            SkillClient::Devin => "devin_sync",
        }
    }
    /// 所有記録（manifest・中断記録・リンクの所有記録）を置くデータフォルダー内の名前。
    /// Codexは旧版と共通、Claude Codeの `claude-index/links.json` も旧版と同じ場所のまま使う。
    fn state_name(client: SkillClient) -> &'static str {
        match client {
            SkillClient::Codex => "codex-index",
            SkillClient::Claude => "claude-index",
            SkillClient::Grok => "grok-index",
            SkillClient::Cursor => "cursor-index",
            SkillClient::Copilot => "copilot-index",
            SkillClient::Devin => "devin-index",
        }
    }
    /// 生成先として受け入れるパスの末尾。記録の改ざん・破損で無関係な場所を
    /// 退避・削除しないよう、復旧・清掃の前にも必ず照合する。
    /// Devinの設定フォルダーはOSで異なる（`%APPDATA%\devin` / `~/.config/devin`）ため、
    /// 共通する `devin` 以下だけを照合する。
    fn root_suffix(client: SkillClient) -> &'static str {
        match client {
            SkillClient::Codex => ".agents/skills/skilvella",
            SkillClient::Claude => ".claude/skilvella/skills",
            SkillClient::Grok => ".grok/skills/skilvella",
            SkillClient::Cursor => ".cursor/skills/skilvella",
            SkillClient::Copilot => ".copilot/skilvella/skills",
            SkillClient::Devin => "devin/skilvella/skills",
        }
    }
    /// リンク置き場として受け入れるパスの末尾（リンク方式のクライアントだけ）。
    /// リンクの所有記録が改ざん・破損していても、無関係な場所のリンクを外さないために照合する。
    fn link_suffix(client: SkillClient) -> Option<&'static str> {
        match client {
            SkillClient::Claude => Some(".claude/skills"),
            SkillClient::Copilot => Some(".copilot/skills"),
            SkillClient::Devin => Some("devin/skills"),
            SkillClient::Codex | SkillClient::Grok | SkillClient::Cursor => None,
        }
    }
    fn valid_root(client: SkillClient, root: &Path) -> bool {
        root.is_absolute() && root.ends_with(root_suffix(client))
    }
    /// 自動選択（モデルによる暗黙の呼び出し）の止め方。クライアントごとに表し方が違う。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum InvocationControl {
        /// Codex: 入口ごとの `agents/openai.yaml` の `allow_implicit_invocation`。
        OpenAiYaml,
        /// Claude Code・Grok・Cursor・GitHub Copilot: frontmatterの `disable-model-invocation: true`。
        DisableModelInvocation,
        /// Devin: frontmatterの `triggers: [user]`（既定は `[user, model]`）。
        UserTriggers,
    }
    fn invocation_control(client: SkillClient) -> InvocationControl {
        match client {
            SkillClient::Codex => InvocationControl::OpenAiYaml,
            SkillClient::Claude
            | SkillClient::Grok
            | SkillClient::Cursor
            | SkillClient::Copilot => InvocationControl::DisableModelInvocation,
            SkillClient::Devin => InvocationControl::UserTriggers,
        }
    }
    fn load_settings(c: &Connection, client: SkillClient) -> Result<CodexSyncSettings> {
        Ok(setting_json(c, settings_key(client))?.unwrap_or_default())
    }
    /// 起動時に記録したDevinの設定フォルダー（未記録なら `None`）。
    ///
    /// 同期中に `%APPDATA%` などの環境変数を直接読まず、`Library::open_for_user`（ホームから
    /// 導出）または `open_for_user_with_devin`（起動時に環境変数から求めた値）が記録した値だけを使う。
    /// テストは隔離したホームから導出した値になり、利用者の実フォルダーに触れない。
    fn devin_config(c: &Connection) -> Result<Option<PathBuf>> {
        let dir: Option<PathBuf> = setting_json(c, super::DEVIN_CONFIG_DIR)?;
        Ok(dir.filter(|dir| dir.is_absolute()))
    }
    /// 起動時に記録した利用者ホーム（未記録なら `None`）。
    ///
    /// `~/.agents/skills` がリンクだと参照先の2階層上はホームではないため、記録したホームを優先し、
    /// 記録がない（旧版が開いたままの）場合だけ探索先から求める。
    fn recorded_home(c: &Connection) -> Result<Option<PathBuf>> {
        let home: Option<PathBuf> = setting_json(c, super::USER_HOME)?;
        if let Some(home) = home.filter(|home| home.is_absolute()) {
            return Ok(Some(home));
        }
        let roots: Vec<PathBuf> = setting_json(c, "native_skill_roots")?.unwrap_or_default();
        match roots.first() {
            None => Ok(None),
            Some(root) => {
                ensure!(
                    root.is_absolute() && root.ends_with(".agents/skills"),
                    "Skill entry export requires the recorded .agents/skills root"
                );
                Ok(Some(
                    root.parent()
                        .and_then(Path::parent)
                        .context("Invalid native skill root")?
                        .to_owned(),
                ))
            }
        }
    }
    /// クライアントの設定フォルダー。それ自体がリンクなら参照先にする（生成先にリンクを含めないため）。
    fn config_dir(home: &Path, name: &str) -> PathBuf {
        let dir = home.join(name);
        if fs::symlink_metadata(&dir).is_ok_and(|meta| super::is_link(&meta)) {
            return super::migration::normalize_path(&dir).unwrap_or(dir);
        }
        dir
    }
    /// 生成物の所有フォルダー。起動時に記録した利用者ホームを全クライアントで共有する
    /// （Codexは記録済みの探索先、Devinは記録済みの設定フォルダー）。
    fn target(c: &Connection, client: SkillClient) -> Result<Option<PathBuf>> {
        let Some(home) = recorded_home(c)? else {
            return Ok(None);
        };
        Ok(match client {
            // Codexだけは探索先の参照先へ出す（生成先にリンクを含めないため）。
            // 参照先の末尾が `.agents/skills` でなければ生成先なしとする。
            SkillClient::Codex => {
                let roots: Vec<PathBuf> =
                    setting_json(c, "native_skill_roots")?.unwrap_or_default();
                roots
                    .first()
                    .filter(|root| root.ends_with(".agents/skills"))
                    .map(|root| root.join("skilvella"))
            }
            // Claude Code・GitHub Copilotは探索先の直下しか見ない（Copilot CLI）ため、生成物は
            // 探索外に置き、リンクだけを探索先へ出す。
            SkillClient::Claude => Some(
                config_dir(&home, ".claude")
                    .join("skilvella")
                    .join("skills"),
            ),
            SkillClient::Grok => Some(config_dir(&home, ".grok").join("skills").join("skilvella")),
            SkillClient::Cursor => Some(
                config_dir(&home, ".cursor")
                    .join("skills")
                    .join("skilvella"),
            ),
            SkillClient::Copilot => Some(
                config_dir(&home, ".copilot")
                    .join("skilvella")
                    .join("skills"),
            ),
            // 記録がない（`Library::open` だけで開いた）場合は未設定として扱い、
            // 無効なDevinに毎回同期エラーを付けない。
            SkillClient::Devin => devin_config(c)?.map(|dir| dir.join("skilvella").join("skills")),
        })
    }
    /// 探索先へ1スキルずつリンクを張るクライアントのリンク置き場。
    /// 生成先 `<設定フォルダー>/skilvella/skills` の2階層上の `skills`
    /// （`~/.claude/skills`・`~/.copilot/skills`・`<devin設定>/skills`）。
    fn link_dir(root: &Path, client: SkillClient) -> Option<PathBuf> {
        link_suffix(client)?;
        root.parent()
            .and_then(Path::parent)
            .map(|config| config.join("skills"))
    }
    /// 各クライアントがこのPCで使われているかの目印（設定フォルダー）。
    /// Codexは `~/.agents`・`~/.codex`・`CODEX_HOME`（記録済みの探索先の親）のどれか。
    fn client_markers(c: &Connection, client: SkillClient) -> Result<Vec<PathBuf>> {
        let Some(home) = recorded_home(c)? else {
            return Ok(Vec::new());
        };
        Ok(match client {
            SkillClient::Codex => {
                let roots: Vec<PathBuf> =
                    setting_json(c, "native_skill_roots")?.unwrap_or_default();
                roots
                    .iter()
                    .filter_map(|root| root.parent().map(Path::to_owned))
                    .collect()
            }
            SkillClient::Claude => vec![home.join(".claude")],
            SkillClient::Grok => vec![home.join(".grok")],
            SkillClient::Cursor => vec![home.join(".cursor")],
            SkillClient::Copilot => vec![home.join(".copilot")],
            SkillClient::Devin => devin_config(c)?.into_iter().collect(),
        })
    }
    impl Library {
        /// このPCで設定フォルダーが見つかったクライアント（表示順は `SkillClient::ALL`）。
        ///
        /// 設定画面で関係のないクライアントを折りたたむための目安で、同期の可否には使わない。
        /// 目印は記録済みのホーム・Devinの設定フォルダーから求めるため、テストは隔離した
        /// ホームにフォルダーを作るだけで差し替えられる。読み取りエラーは未検出として扱う。
        pub fn detected_clients(&self) -> Result<Vec<SkillClient>> {
            let c = self.connection()?;
            let mut detected = Vec::new();
            for client in SkillClient::ALL {
                if client_markers(&c, client)?
                    .iter()
                    .any(|marker| marker.try_exists().unwrap_or(false))
                {
                    detected.push(client);
                }
            }
            Ok(detected)
        }
        /// 全クライアントの生成入口（SKILL.md）を、原本の走査から除外するための目印として集める。
        /// 戻り値は (既知の入口, 所有記録が確認できない, 未確認の出力領域)。
        /// Codexだけでなく、他の全クライアントの生成物が管理フォルダー内に入っても
        /// 原本として登録しないよう、同じ検証を各クライアントの所有記録に適用する。
        pub(super) fn owned_codex_markers(&self) -> (HashSet<PathBuf>, bool, HashSet<PathBuf>) {
            let mut markers = HashSet::new();
            let mut uncertain = false;
            let mut regions = HashSet::new();
            for client in SkillClient::ALL {
                let (owned, unsure, region) = self.owned_client_markers(client);
                markers.extend(owned);
                uncertain |= unsure;
                regions.extend(region);
            }
            (markers, uncertain, regions)
        }
        fn owned_client_markers(
            &self,
            client: SkillClient,
        ) -> (HashSet<PathBuf>, bool, HashSet<PathBuf>) {
            let Some(parent) = self.db.parent() else {
                return (HashSet::new(), true, HashSet::new());
            };
            let state = parent.join(state_name(client));
            let read_record = |name: &str| -> Result<String> {
                let path = state.join(name);
                reject_links(&path)?;
                read_text(&path, RECORD_LIMIT)
            };
            let mut regions = HashSet::new();
            let mut checked_markers = |manifest: &Manifest| -> Result<(HashSet<PathBuf>, bool)> {
                ensure!(
                    manifest.owner == self.db,
                    "Foreign skill entry ownership manifest"
                );
                if manifest.root.as_os_str().is_empty() {
                    return Ok((HashSet::new(), false));
                }
                ensure!(
                    valid_root(client, &manifest.root),
                    "Invalid skill entry ownership manifest root"
                );
                reject_links(&manifest.root)?;
                let root = super::migration::normalize_path(&manifest.root)?;
                regions.insert(root.clone());
                let mut markers = HashSet::new();
                let mut invalid = false;
                for relative in manifest
                    .files
                    .keys()
                    .filter(|p| p.ends_with("/SKILL.md") || *p == "SKILL.md")
                {
                    if !relative.split('/').all(|part| {
                        !part.is_empty()
                            && part != "."
                            && part != ".."
                            && !part.ends_with(['.', ' '])
                            && !part.contains(['\\', ':', '\0'])
                    }) {
                        invalid = true;
                        continue;
                    }
                    let path = root.join(relative);
                    // リンクを辿らず既知のパスを保持し、他の正常な入口も失効させない。
                    markers.insert(path.clone());
                    if reject_links(&path).is_ok()
                        && let Ok(canonical) = super::migration::normalize_path(&path)
                    {
                        markers.insert(canonical);
                    }
                }
                Ok((markers, invalid))
            };
            let valid_location = |path: &Path, manifest: &Manifest, category: &str| {
                if manifest.root.as_os_str().is_empty() {
                    return path.as_os_str().is_empty();
                }
                // 祖父フォルダーが無い（不正なroot）場合は従来どおり不一致として扱う。
                manifest
                    .root
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|p| is_area_entry(&p.join(category), path))
                    && reject_links(path).is_ok()
            };
            let exists = |path: &Path| -> Result<bool> {
                if path.as_os_str().is_empty() {
                    Ok(false)
                } else {
                    Ok(path.try_exists()?)
                }
            };
            let mut markers = HashSet::new();
            let mut uncertain = false;
            let mut previous_retired = false;
            match read_record("pending.json")
                .and_then(|text| Ok(serde_json::from_str::<Pending>(&text)?))
            {
                Ok(pending) => {
                    let mut inspect = || -> Result<(HashSet<PathBuf>, bool, bool)> {
                        let (previous, previous_invalid) = checked_markers(&pending.previous)?;
                        let (next, next_invalid) = checked_markers(&pending.next)?;
                        ensure!(
                            valid_location(&pending.stage, &pending.next, "skilvella-staging")
                                && valid_location(
                                    &pending.retired,
                                    &pending.previous,
                                    "skilvella-retired"
                                ),
                            "Invalid skill entry publication paths"
                        );
                        let retired = exists(&pending.retired)?;
                        let mut owned = if retired { HashSet::new() } else { previous };
                        if !exists(&pending.stage)? && pending.next.root.is_dir() {
                            owned.extend(next);
                        }
                        Ok((owned, retired, previous_invalid || next_invalid))
                    };
                    match inspect() {
                        Ok((owned, retired, invalid)) => {
                            markers.extend(owned);
                            previous_retired = retired;
                            uncertain |= invalid;
                        }
                        Err(_) => uncertain = true,
                    }
                }
                Err(error) => {
                    uncertain |= !error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                }
            }
            // 旧出力が退避済みなら、旧manifestの場所にできた別ファイルを隠さない。
            if !previous_retired {
                match read_record("manifest.json")
                    .and_then(|text| Ok(serde_json::from_str::<Manifest>(&text)?))
                    .and_then(|manifest| checked_markers(&manifest))
                {
                    Ok((owned, invalid)) => {
                        markers.extend(owned);
                        uncertain |= invalid;
                    }
                    Err(error) => {
                        uncertain |= !error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    }
                }
            }
            if uncertain
                && let Ok(c) = self.connection()
                && let Ok(Some(root)) = target(&c, client)
            {
                // native親は記録時に正規化済み。子を再解決してリンク先を巻き込まない。
                regions.insert(root);
            }
            (markers, uncertain, regions)
        }

        pub(super) fn codex_policy_on(c: &Connection, id: &str) -> Result<CodexSkillPolicy> {
            Ok(setting_json(c, &format!("codex_policy:{id}"))?.unwrap_or_default())
        }
        fn ensure_skill_on(c: &Connection, id: &str) -> Result<()> {
            ensure!(
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM skills WHERE id=?1 AND ignored IS NULL)",
                    [id],
                    |r| r.get::<_, bool>(0)
                )?,
                "Skill not found"
            );
            Ok(())
        }
        pub fn codex_policy(&self, id: &str) -> Result<CodexSkillPolicy> {
            let c = self.connection()?;
            Self::ensure_skill_on(&c, id)?;
            Self::codex_policy_on(&c, id)
        }
        pub(crate) fn codex_policies(
            &self,
            ids: &[String],
        ) -> Result<BTreeMap<String, Option<CodexSkillPolicy>>> {
            if ids.is_empty() {
                return Ok(BTreeMap::new());
            }
            let c = self.connection()?;
            ids.iter()
                .map(|id| {
                    let value = setting(&c, &format!("codex_policy:{id}"))?;
                    let policy = match value {
                        None => Some(CodexSkillPolicy::default()),
                        Some(value) => serde_json::from_str(&value).ok(),
                    };
                    Ok((id.clone(), policy))
                })
                .collect()
        }
        /// 管理画面に表示する呼び出しコマンド名（id → 入口名）。
        ///
        /// 入口を生成できる状態（有効なフォルダー・公開・存在・読み取りエラーなし）のスキルだけを返す。
        /// 使い方の設定は含めず判定しないため、画面側で「検索のみ」「自動選択のみ」のときは表示を隠す
        /// （一覧は再読込せずに使い方を切り替えるため、名前は常に渡しておく）。
        /// 索引の名前は原本と同じ `parse` で得ており、リビジョンが一致する限り入口生成時の名前と等しい。
        pub(crate) fn skill_commands(&self, ids: &[String]) -> Result<BTreeMap<String, String>> {
            if ids.is_empty() {
                return Ok(BTreeMap::new());
            }
            let c = self.connection()?;
            let duplicates = duplicate_skill_names(&c)?;
            let mut statement = c.prepare("SELECT k.name FROM skills k JOIN sources s ON s.alias=k.source WHERE k.id=?1 AND s.active=1 AND k.published=1 AND k.missing=0 AND k.error IS NULL")?;
            let mut commands = BTreeMap::new();
            for id in ids {
                let name: Option<String> =
                    statement.query_row([id], |row| row.get(0)).optional()?;
                if let Some(name) = name {
                    let duplicate = duplicates.contains(&name);
                    commands.insert(id.clone(), entry_command_name(id, &name, duplicate));
                }
            }
            Ok(commands)
        }
        /// 管理画面に表示する、分岐スキルの派生入口名（原本のコマンド表の順）。
        ///
        /// 入口を生成できる状態のスキルだけを対象にし、使い方の設定は判定しない
        /// （画面側で「コマンド候補」のときだけ表示する）。検出と予約名の照合は入口生成と同じ関数を使う。
        pub(crate) fn subcommand_commands(&self, id: &str) -> Result<Vec<String>> {
            let c = self.connection()?;
            let duplicates = duplicate_skill_names(&c)?;
            // 同期と同じく、コマンド候補の全スキル（と対象）を親として集め、派生どうしの同名も反映する。
            let mut statement = c.prepare(ENTRY_ROWS_SQL)?;
            let rows = statement
                .query_map([], entry_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // 対象自身に分岐がなければ、他のスキルの原本を読まずに返す。
            let own_empty =
                rows.iter()
                    .find(|(row_id, _, _)| row_id == id)
                    .is_none_or(|(_, _, row)| {
                        Self::codex_entry(row.clone())
                            .ok()
                            .flatten()
                            .is_none_or(|entry| entry.subcommands.is_empty())
                    });
            if own_empty {
                return Ok(Vec::new());
            }
            let mut parents: Vec<(String, Vec<Subcommand>)> = Vec::new();
            let mut own = None;
            for (row_id, policy, row) in rows {
                let policy: CodexSkillPolicy = policy
                    .as_deref()
                    .and_then(|value| serde_json::from_str(value).ok())
                    .unwrap_or_default();
                if row_id != id && !policy.command {
                    continue;
                }
                let Some(entry) = Self::codex_entry(row).ok().flatten() else {
                    continue;
                };
                if entry.subcommands.is_empty() {
                    continue;
                }
                if row_id == id {
                    own = Some(parents.len());
                }
                let name =
                    entry_command_name(&row_id, &entry.name, duplicates.contains(&entry.name));
                parents.push((name, entry.subcommands));
            }
            let Some(own) = own else {
                return Ok(Vec::new());
            };
            let reserved = reserved_command_names(&c)?;
            let refs: Vec<(&str, &[Subcommand])> = parents
                .iter()
                .map(|(name, subs)| (name.as_str(), subs.as_slice()))
                .collect();
            Ok(derived_names(&refs, &reserved)
                .into_iter()
                .filter(|(parent, _, _)| *parent == own)
                .map(|(_, _, name)| name)
                .collect())
        }
        /// 呼び出し入口の同期が有効なクライアント（表示順は `SkillClient::ALL`）。
        pub(crate) fn enabled_clients(&self) -> Result<Vec<SkillClient>> {
            let c = self.connection()?;
            let mut clients = Vec::new();
            for client in SkillClient::ALL {
                if load_settings(&c, client)?.enabled {
                    clients.push(client);
                }
            }
            Ok(clients)
        }
        pub fn set_codex_policy(&self, id: &str, automatic: bool, command: bool) -> Result<()> {
            let _guard = self.write_guard()?;
            self.ensure_no_pending_migration()?;
            let c = self.connection()?;
            Self::ensure_skill_on(&c, id)?;
            put(
                &c,
                &format!("codex_policy:{id}"),
                &serde_json::to_string(&CodexSkillPolicy { automatic, command })?,
            )?;
            let _ = self.sync_codex_locked(&c);
            Ok(())
        }
        /// Codexの同期状態（旧版互換のAPI）。
        pub fn codex_settings(&self) -> Result<CodexSyncSettings> {
            self.client_settings(SkillClient::Codex)
        }
        /// クライアントごとの同期状態。生成先・リンク置き場は保存値でなく現在のホームから求める。
        pub fn client_settings(&self, client: SkillClient) -> Result<CodexSyncSettings> {
            Self::client_settings_on(&self.connection()?, client)
        }
        /// `client_settings` の接続共有版。全クライアント分を読む `sync_summary` が
        /// クライアントごとに接続を開き直さないよう、呼び出し元の接続で読む（読み取りのみ）。
        fn client_settings_on(c: &Connection, client: SkillClient) -> Result<CodexSyncSettings> {
            let mut settings = load_settings(c, client)?;
            let root = target(c, client)?;
            settings.path = root
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            settings.link_path = root
                .as_deref()
                .and_then(|root| link_dir(root, client))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(settings)
        }
        /// 全クライアントの同期状態を、一覧・詳細画面の警告やJSON応答用に1件へまとめる。
        /// `enabled` はいずれかが有効、`last_error` は失敗したクライアント名付きで連結する。
        pub fn sync_summary(&self) -> Result<CodexSyncSettings> {
            let mut summary = CodexSyncSettings::default();
            let mut errors = Vec::new();
            // 公開シグネチャは保ったまま、全クライアントを1本の接続で読む。
            let c = self.connection()?;
            for client in SkillClient::ALL {
                let settings = Self::client_settings_on(&c, client)?;
                summary.enabled |= settings.enabled;
                summary.exported += settings.exported;
                if !settings.last_error.is_empty() {
                    // どの同期先で失敗したか分かるよう、全クライアントを同じ形式
                    // （`{表示名}: {エラー}`）で並べる。特定のクライアントを特別扱いしない。
                    errors.push(format!("{}: {}", client.label(), settings.last_error));
                }
            }
            summary.last_error = errors.join(
                "
",
            );
            Ok(summary)
        }
        /// Codexだけを切り替える旧版互換の操作。他クライアントの設定は変えない。
        pub fn set_codex_enabled(&self, enabled: bool) -> Result<()> {
            self.set_clients_enabled(&[(SkillClient::Codex, enabled)])
        }
        /// 指定したクライアントの有効・無効を保存し、全クライアントを1回同期する。
        /// 同期失敗は各クライアントの `last_error` に残し、設定の保存自体は取り消さない。
        pub fn set_clients_enabled(&self, changes: &[(SkillClient, bool)]) -> Result<()> {
            let _guard = self.write_guard()?;
            self.ensure_no_pending_migration()?;
            let c = self.connection()?;
            let mut active = changes.iter().any(|(_, enabled)| *enabled);
            for client in SkillClient::ALL {
                active |= load_settings(&c, client)?.enabled;
            }
            for (client, enabled) in changes {
                let mut settings = load_settings(&c, *client)?;
                settings.enabled = *enabled;
                put(
                    &c,
                    settings_key(*client),
                    &serde_json::to_string(&settings)?,
                )?;
            }
            // 同期先を1つでも選んだら、後で全部外したときに警告がまた出るようにする。
            if active {
                delete_setting(&c, SEARCH_ONLY_KEY)?;
            }
            let _ = self.sync_codex_locked(&c);
            Ok(())
        }
        /// 「MCP検索だけで使う」を選んでいるか（同期先がない警告を出さない）。
        pub fn search_only(&self) -> Result<bool> {
            // 同期先が有効なら、残っている保存値があっても選んでいない扱いにする。
            Ok(
                setting(&self.connection()?, SEARCH_ONLY_KEY)?.as_deref() == Some("1")
                    && self.enabled_clients()?.is_empty(),
            )
        }
        /// 「MCP検索だけで使う」を保存する。同期先を選んでいる間は選べない。
        pub fn set_search_only(&self, enabled: bool) -> Result<()> {
            let _guard = self.write_guard()?;
            self.ensure_no_pending_migration()?;
            let c = self.connection()?;
            if !enabled {
                return delete_setting(&c, SEARCH_ONLY_KEY);
            }
            for client in SkillClient::ALL {
                ensure!(
                    !load_settings(&c, client)?.enabled,
                    "同期先を選んでいる間は変更できません。"
                );
            }
            put(&c, SEARCH_ONLY_KEY, "1")
        }
        pub fn sync_codex_entries(&self) -> Result<()> {
            let _guard = self.write_guard()?;
            self.ensure_no_pending_migration()?;
            self.sync_codex_locked(&self.connection()?)
        }
        /// 利用者の手動操作（設定画面のボタン）だけが呼ぶ、強制一括上書き。
        /// 全クライアントを1回同期し、リンク方式のクライアントの探索先で入口名と衝突する
        /// 既存のフォルダー・ファイル・別の場所へのリンクを削除してリンクに置き換える。
        /// 置換できた入口の数を返す。置換できなかった名前は各クライアントの `last_error` に残る
        /// （`set_clients_enabled` と同じく、同期の失敗では操作自体を失敗にしない）。
        pub fn force_overwrite_entries(&self) -> Result<usize> {
            let _guard = self.write_guard()?;
            self.ensure_no_pending_migration()?;
            let c = self.connection()?;
            let mut replaced = 0;
            let _ = self.sync_codex_locked_with(&c, true, &mut replaced);
            Ok(replaced)
        }
        /// 全クライアントを順に同期する。1件の失敗で他のクライアントを止めず、最初の失敗を返す。
        fn sync_codex_locked(&self, c: &Connection) -> Result<()> {
            self.sync_codex_locked_with(c, false, &mut 0)
        }
        fn sync_codex_locked_with(
            &self,
            c: &Connection,
            force: bool,
            replaced: &mut usize,
        ) -> Result<()> {
            self.rescan_returned_sources(c)?;
            let mut first_error = None;
            let mut cache = EntryCache::new();
            for client in SkillClient::ALL {
                if let Err(error) = self.sync_client_locked(c, client, &mut cache, force, replaced)
                {
                    first_error.get_or_insert(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        }
        fn sync_client_locked(
            &self,
            c: &Connection,
            client: SkillClient,
            cache: &mut EntryCache,
            force: bool,
            replaced: &mut usize,
        ) -> Result<()> {
            // 保存済みの生文字列を1回だけ読み、ここで解析する（JSON不正は従来どおりErr）。
            // 最後に同じ文字列なら書き込まず、変化のない同期でDBを更新しない。
            let saved = setting(c, settings_key(client))?;
            let mut settings: CodexSyncSettings = saved
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default();
            let exported = self.export_codex(c, client, settings.enabled, cache);
            // リンク方式のクライアントは、生成物の公開結果（成功・復旧後のどちらでも）に
            // 合わせてリンクを揃える。生成に失敗した場合も、現在の所有記録との整合を保つ。
            // 強制削除は、有効で生成に成功したクライアントだけに限る。
            let force = force && settings.enabled && exported.is_ok();
            let linked = self.sync_client_links(c, client, force, replaced);
            match (&exported, &linked) {
                (Ok(count), Ok(())) => {
                    settings.exported = *count;
                    settings.last_error.clear();
                }
                (Ok(count), Err(error)) => {
                    settings.exported = *count;
                    settings.last_error = format!("{error:#}");
                }
                (Err(error), _) => {
                    settings.last_error = format!("{error:#}");
                }
            }
            let next = serde_json::to_string(&settings)?;
            // キー未作成（None）または内容が変わった場合だけ書く。値・last_error・exported・
            // 戻り値は従来と同じで、省くのは同一内容の上書き（不要なDB更新）だけ。
            if saved.as_deref() != Some(next.as_str()) {
                put(c, settings_key(client), &next)?;
            }
            exported.and(linked)
        }
        /// 公開スキルから生成する入口ファイル（相対パス → 本文）と、主入口の数を作る。
        /// 有効なクライアントのときだけ呼ぶ。
        fn entry_files(
            c: &Connection,
            client: SkillClient,
            cache: &mut EntryCache,
        ) -> Result<(BTreeMap<String, String>, usize)> {
            let mut desired = BTreeMap::new();
            let mut count = 0;
            // 接続できないソースを削除済みと判断しない。
            // 全ソースを確認して「開けなかった」印を確定してから、従来どおり最初の失敗で止める
            // （画面が再スキャンなしでも対処先を示せるように、同期の経路でも記録する）。
            let listed = {
                let mut sources = c.prepare("SELECT alias,path FROM sources WHERE active=1")?;
                sources
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut unavailable = None;
            for (alias, source) in listed {
                let source = PathBuf::from(source);
                let opened = reject_links(&source).and_then(|_| {
                    fs::read_dir(&source).map(|_| ()).with_context(|| {
                        format!("Skill source unavailable: {}", super::plain_path(&source))
                    })
                });
                // 同期は印を付けるだけで、消すのは走査だけにする。印があるのに開けた場合は
                // 行がまだ不在のままなので出力せず、次の同期の先頭の走査で戻す。
                match opened {
                    Err(error) => {
                        Self::record_source_availability(c, &alias, true)?;
                        unavailable.get_or_insert(error);
                    }
                    Ok(())
                        if setting(c, &format!("{SOURCE_UNAVAILABLE_PREFIX}{alias}"))?
                            .is_some() =>
                    {
                        unavailable.get_or_insert_with(|| {
                            anyhow::anyhow!(
                                "Skill source unavailable: {}",
                                super::plain_path(&source)
                            )
                        });
                    }
                    Ok(()) => {}
                }
            }
            if let Some(error) = unavailable {
                return Err(error);
            }
            let finder = format!(
                "---\nname: skilvella-search\ndescription: Search the published Skilvella skill library on demand.\n---\nUse the Skilvella MCP search_skills tool to find relevant skills, then load_skill with the returned id. Fetch references only with read_skill_file after loading.\n\n{MCP_ACCESS}"
            );
            desired.insert(
                "skilvella-search/SKILL.md".into(),
                frontmatter_policy(client, finder, false, true),
            );
            if invocation_control(client) == InvocationControl::OpenAiYaml {
                desired.insert(
                    "skilvella-search/agents/openai.yaml".into(),
                    "policy:\n  allow_implicit_invocation: false\n".into(),
                );
            }
            let mut duplicate_names = None;
            let mut parents: Vec<DerivedParent> = Vec::new();
            // 公開スキルごとにポリシーと入口情報を個別に問い合わせていた（N+1）ため、
            // 1本のクエリでポリシーの生JSON（未設定はNULL）と入口生成に必要な列を読む。
            // 絞込み条件・ORDER BY k.id は管理画面の分岐表示と同じ `ENTRY_ROWS_SQL` を共有する。
            // ポリシーの解析は行ごとにループ内で行い、不正JSONのErrが出る位置と順序を保つ。
            let mut skills = c.prepare(ENTRY_ROWS_SQL)?;
            let rows = skills.query_map([], entry_row)?;
            for row in rows {
                let (id, policy, row) = row?;
                // `codex_policy_on` と同じ解釈（未設定は既定値、不正JSONはErr）。
                let policy: CodexSkillPolicy = policy
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or_default();
                if !policy.command && !policy.automatic {
                    continue;
                }
                // 入口を生成するスキル（自動選択のみを含む「検索のみ」以外）だけ原本を読む（従来どおりポリシー判定の後）。
                // 結果はClaude相当（fork時のみembeddedあり）で計算し、同期1回の中で使い回す。
                let key = (
                    row.source.clone(),
                    row.root.clone(),
                    row.relative_path.clone(),
                    row.revision.clone(),
                );
                let cached = match cache.get(&key) {
                    Some(cached) => cached.clone(),
                    None => {
                        let computed = Self::codex_entry(row)?;
                        cache.insert(key, computed.clone());
                        computed
                    }
                };
                let Some(mut entry) = cached else {
                    continue;
                };
                if client != SkillClient::Claude {
                    entry.embedded = None;
                }
                let original = &entry.name;
                let suffix = &id[..id.len().min(8)];
                let duplicates = if let Some(names) = &duplicate_names {
                    names
                } else {
                    duplicate_names.insert(duplicate_skill_names(c)?)
                };
                let duplicates = duplicates.contains(original);
                // 管理画面のコマンド表示（`skill_commands`）と同じ関数で決め、
                // 画面に出す名前と生成物のフォルダー名がずれないようにする。
                let name = entry_command_name(&id, original, duplicates);
                ensure!(
                    !desired.contains_key(&format!("{name}/SKILL.md")),
                    "Skill entry command name collision: {name}"
                );
                if policy.command && !entry.subcommands.is_empty() {
                    parents.push(DerivedParent {
                        id: id.clone(),
                        name: name.clone(),
                        original: original.clone(),
                        inherited: entry
                            .claude_frontmatter
                            .split_inclusive('\n')
                            .filter(|line| {
                                line.starts_with("model: ") || line.starts_with("effort: ")
                            })
                            .collect(),
                        subs: entry.subcommands.clone(),
                    });
                }
                let embedded = entry.embedded.take();
                let text = main_entry_text(client, &id, &name, &entry, embedded, &policy)?;
                desired.insert(format!("{name}/SKILL.md"), text);
                // Codex以外はSKILL.mdのfrontmatter（`frontmatter_policy`）で自動選択を制御する。
                if invocation_control(client) == InvocationControl::OpenAiYaml {
                    desired.insert(
                            format!("{name}/agents/openai.yaml"),
                            format!(
                                "interface:\n  display_name: {}\npolicy:\n  allow_implicit_invocation: {}\n",
                                serde_json::to_string(&if duplicates {
                                    format!("{} ({}/{}, {})", original, entry.source, entry.relative_path, suffix)
                                } else { original.clone() })?,
                                policy.automatic
                            ),
                        );
                }
                count += 1;
            }
            // 派生入口は、全スキルの主入口を入れた後に作る（衝突しても同期全体は止めない）。
            derived_entry_files(c, client, &parents, &mut desired)?;
            Ok((desired, count))
        }
        fn export_codex(
            &self,
            c: &Connection,
            client: SkillClient,
            enabled: bool,
            cache: &mut EntryCache,
        ) -> Result<usize> {
            let root = target(c, client)?;
            if enabled && client == SkillClient::Codex && root.is_none() {
                ensure!(
                    recorded_home(c)?.is_none(),
                    "Codex skill folder link must resolve to a folder ending in .agents/skills"
                );
            }
            ensure!(
                !enabled || root.is_some(),
                "Native skill root is not configured"
            );
            let state = self.client_state(client)?;
            reject_links(&state)?;
            let manifest_path = state.join("manifest.json");
            reject_links(&manifest_path)?;
            // 読み替えは止まった同期を助けるだけの前処理なので、確かめられないときは何もせず、
            // 復旧・清掃・公開の検査に判断を任せる（読み替えの失敗で同期を止めない）。
            let follow = || {
                if let Some(root) = &root {
                    let _ = self.follow_moved_config(&state, client, root);
                }
            };
            follow();
            self.recover_codex(c, &state, client)?;
            self.cleanup_codex(c, &state, client)?;
            // 復旧は中断前の所有記録を書き戻すため、もう一度確かめる。
            follow();
            let mut old: Manifest = if manifest_path.exists() {
                serde_json::from_str(&read_text(&manifest_path, RECORD_LIMIT)?)?
            } else {
                Manifest {
                    owner: self.db.clone(),
                    ..Default::default()
                }
            };
            ensure!(
                old.owner == self.db,
                "Skill entry export belongs to another library"
            );
            if enabled {
                let root = root.as_deref().context("Missing skill entry root")?;
                // 設定フォルダーがリンクで末尾が変わると、公開後に所有記録を扱えなくなる。
                ensure!(
                    valid_root(client, root),
                    "{} config folder link must resolve to a folder ending in {}",
                    client.label(),
                    root_suffix(client).split('/').next().unwrap_or_default()
                );
                ensure_source_boundaries(c, root)?;
                if let Some(links) = link_dir(root, client) {
                    // リンク置き場が管理フォルダーと重なると、入口を原本として再登録してしまう。
                    ensure_outside_sources(c, &links)?;
                }
            }
            // 旧出力の実体が無ければ守る対象がないため、記録を空にする。祖父が読めないとき
            // （ホームごと切断など）は消失と断定せず、従来どおり検査する。
            if !old.root.as_os_str().is_empty()
                && matches!(
                    fs::symlink_metadata(&old.root),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                )
                && old
                    .root
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|parent| fs::read_dir(parent).is_ok())
            {
                old = Manifest {
                    owner: self.db.clone(),
                    ..Default::default()
                };
                save_manifest(&manifest_path, &old)?;
            }
            if !old.root.as_os_str().is_empty() {
                ensure_source_boundaries(c, &old.root)?;
            }
            let (desired, count) = if enabled {
                Self::entry_files(c, client, cache)?
            } else {
                (BTreeMap::new(), 0)
            };
            let hashes = desired
                .iter()
                .map(|(p, text): (&String, &String)| (p.clone(), revision(text)))
                .collect();
            let next = Manifest {
                owner: self.db.clone(),
                root: if enabled {
                    root.unwrap_or_default()
                } else {
                    PathBuf::new()
                },
                files: hashes,
            };
            if !old.root.as_os_str().is_empty() {
                ensure!(
                    valid_root(client, &old.root),
                    "Invalid skill entry ownership manifest root"
                );
                validate_tree(&old.root, &old.root, &old.files)?;
            }
            if old.root == next.root && old.files == next.files && complete(&old)? {
                return Ok(count);
            }
            if !next.files.is_empty() && next.root != old.root {
                reject_links(&next.root)?;
                ensure!(
                    !next.root.try_exists()?,
                    "Skill entry export destination already exists and is not owned by this library"
                );
            }
            // 探索外で全ファイルを検証するまで、現在の索引には触れない。
            let stage = if next.root.as_os_str().is_empty() {
                PathBuf::new()
            } else {
                outside(&next.root, "skilvella-staging")?
            };
            fs::create_dir_all(&state)?;
            if !stage.as_os_str().is_empty() {
                publish_new(
                    &state.join("staged.json"),
                    &record_text(&Staged {
                        manifest: next.clone(),
                        path: stage.clone(),
                    })?,
                )?;
                reject_links(&stage)?;
                fs::create_dir_all(stage.parent().context("Invalid stage")?)?;
                fs::create_dir(&stage)?;
                for (relative, text) in desired {
                    let path = stage.join(relative);
                    reject_links(&path)?;
                    fs::create_dir_all(path.parent().context("Invalid skill entry")?)?;
                    write_new(&path, &text)?;
                }
                validate_tree(&stage, &stage, &next.files)?;
                ensure!(
                    complete(&Manifest {
                        root: stage.clone(),
                        ..next.clone()
                    })?,
                    "Incomplete staged skill entry index"
                );
            }
            let retired = if old.root.as_os_str().is_empty() {
                PathBuf::new()
            } else {
                outside(&old.root, "skilvella-retired")?
            };
            if !retired.as_os_str().is_empty() {
                reject_links(&retired)?;
                fs::create_dir_all(retired.parent().context("Invalid retirement path")?)?;
            }
            let pending = Pending {
                previous: old,
                next,
                stage,
                retired,
            };
            publish_new(&state.join("pending.json"), &record_text(&pending)?)?;
            let publish = (|| -> Result<()> {
                if !pending.previous.root.as_os_str().is_empty()
                    && pending.previous.root.try_exists()?
                {
                    validate_tree(
                        &pending.previous.root,
                        &pending.previous.root,
                        &pending.previous.files,
                    )?;
                    super::migration::rename_no_replace(&pending.previous.root, &pending.retired)?;
                }
                if !pending.stage.as_os_str().is_empty() {
                    reject_links(&pending.next.root)?;
                    fs::create_dir_all(pending.next.root.parent().context("Invalid export path")?)?;
                    super::migration::rename_no_replace(&pending.stage, &pending.next.root)?;
                }
                save_manifest(&manifest_path, &pending.next)?;
                finish_pending(&state)?;
                Ok(())
            })();
            if let Err(error) = publish {
                self.recover_codex(c, &state, client)
                    .context("Cannot restore previous skill entry index")?;
                return Err(error);
            }
            Ok(count)
        }
        /// 原本の `SKILL.md` を読み、索引のリビジョンと一致する場合だけ入口情報を返す。
        /// 不在・frontmatter不正・リビジョン不一致は `None`、それ以外の読取失敗はErr（従来どおり）。
        /// 行は `export_codex` の主クエリで公開条件を満たしたものだけが渡される。
        fn codex_entry(row: EntryRow) -> Result<Option<Entry>> {
            let EntryRow {
                source,
                relative_path,
                revision: expected,
                root,
            } = row;
            let path = safe_join(Path::new(&root), &relative_path)?;
            let content = match read_text(&path, CONTENT_LIMIT) {
                Ok(content) => content,
                Err(error) => {
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() != std::io::ErrorKind::NotFound)
                    {
                        return Err(error).context("Cannot read source skill");
                    }
                    return Ok(None);
                }
            };
            let Ok((name, description)) = parse(&content) else {
                return Ok(None);
            };
            if revision(&content) != expected {
                return Ok(None);
            }
            let inherited = claude_frontmatter(&content, false);
            // 本文の埋め込みはClaude Codeの同期だけで使う。
            // 原本フォルダーのパスを前置き文へそのまま書くため、`$`・バッククォート・引用符・制御文字を
            // 含むパスは埋め込まず従来の案内文へ戻す（Claude Codeの置換や書式を壊さないため）。
            let base_dir = path.parent().map(plain_path).filter(|dir| {
                !dir.is_empty()
                    && !dir
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '$' | '`' | '"'))
            });
            let embedded = if inherited.starts_with("context: \"fork\"\n") {
                base_dir.and_then(|base_dir| {
                    embeddable_body(&content).map(|body| Embedded {
                        body: body.to_owned(),
                        frontmatter: claude_frontmatter(&content, true),
                        base_dir,
                    })
                })
            } else {
                None
            };
            // `context: fork` の親は v1 では派生入口を作らない。
            let subcommands = if inherited.starts_with("context: \"fork\"\n") {
                Vec::new()
            } else {
                path.parent()
                    .map(|dir| detect_subcommands(&content, dir))
                    .unwrap_or_default()
            };
            Ok(Some(Entry {
                name,
                description,
                claude_frontmatter: inherited,
                embedded,
                subcommands,
                source,
                relative_path,
            }))
        }
        /// クライアントごとの所有記録フォルダー（データフォルダー内）。
        fn client_state(&self, client: SkillClient) -> Result<PathBuf> {
            Ok(self
                .db
                .parent()
                .context("Invalid database path")?
                .join(state_name(client)))
        }
        /// 公開後に設定フォルダーを移してリンクに付け替えると、記録の場所はリンク経由で今回の
        /// 生成先を指す。同じ実体と確かめた記録だけを、リンクを通らない場所へ読み替える。
        /// 中身の照合・リンクの拒否は、読み替えた後の復旧・清掃・公開がこれまでどおり行う。
        fn follow_moved_config(
            &self,
            state: &Path,
            client: SkillClient,
            root: &Path,
        ) -> Result<()> {
            fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
                reject_links(path)?;
                if !path.try_exists()? {
                    return Ok(None);
                }
                Ok(Some(serde_json::from_str(&read_text(path, RECORD_LIMIT)?)?))
            }
            // 正規化できない場所は同じ実体とみなさない。
            fn same_place(a: &Path, b: &Path) -> bool {
                use super::migration::normalize_path;
                matches!((normalize_path(a), normalize_path(b)), (Ok(a), Ok(b)) if a == b)
            }
            fn config_of(root: &Path) -> Option<&Path> {
                root.parent().and_then(Path::parent)
            }
            let manifest_path = state.join("manifest.json");
            let pending_path = state.join("pending.json");
            let staged_path = state.join("staged.json");
            // 中断で壊れた所有記録は、中断の記録から復旧できる。
            let mut manifest: Option<Manifest> = read(&manifest_path).unwrap_or(None);
            if manifest
                .as_ref()
                .is_some_and(|manifest| manifest.root == root)
                && !pending_path.try_exists()?
                && !staged_path.try_exists()?
            {
                return Ok(());
            }
            let Some(config) = config_of(root) else {
                return Ok(());
            };
            if !valid_root(client, root) || !config.try_exists()? {
                return Ok(());
            }
            let ours = |manifest: &Manifest| {
                manifest.owner == self.db
                    && manifest.root != root
                    && valid_root(client, &manifest.root)
            };
            let config_moved = |manifest: &Manifest| {
                ours(manifest)
                    && config_of(&manifest.root).is_some_and(|old| same_place(old, config))
            };
            // 生成先と、同じ設定フォルダーにある一時領域を一緒に読み替える。
            let follow = |manifest: &mut Manifest, entry: &mut PathBuf, area: &str| {
                if !config_moved(manifest) {
                    return false;
                }
                if !entry.as_os_str().is_empty() {
                    let known = config_of(&manifest.root)
                        .is_some_and(|old| is_area_entry(&old.join(area), entry));
                    let Some(name) = entry.file_name().filter(|_| known) else {
                        return false;
                    };
                    *entry = config.join(area).join(name);
                }
                manifest.root = root.to_path_buf();
                true
            };
            for path in [&pending_path, &state.join("last-completed.json")] {
                if let Some(mut record) = read::<Pending>(path)? {
                    let next = follow(&mut record.next, &mut record.stage, "skilvella-staging");
                    let previous = follow(
                        &mut record.previous,
                        &mut record.retired,
                        "skilvella-retired",
                    );
                    if next || previous {
                        save_text(path, &record_text(&record)?)?;
                    }
                }
            }
            if let Some(mut record) = read::<Staged>(&staged_path)?
                && follow(&mut record.manifest, &mut record.path, "skilvella-staging")
            {
                save_text(&staged_path, &record_text(&record)?)?;
            }
            // 所有記録は最後に直す。途中で止まっても、次の同期が残りを読み替える。
            if let Some(manifest) = &mut manifest
                && (config_moved(manifest)
                    || (ours(manifest) && root.try_exists()? && same_place(&manifest.root, root)))
            {
                manifest.root = root.to_path_buf();
                save_manifest(&manifest_path, manifest)?;
            }
            Ok(())
        }
        fn cleanup_codex(&self, c: &Connection, state: &Path, client: SkillClient) -> Result<()> {
            let staged = state.join("staged.json");
            reject_links(&staged)?;
            if staged.try_exists()? {
                let record: Staged = serde_json::from_str(&read_text(&staged, RECORD_LIMIT)?)?;
                self.cleanup_codex_tree(
                    c,
                    &record.path,
                    &record.manifest,
                    "skilvella-staging",
                    client,
                )?;
                fs::remove_file(&staged)?;
            }
            let completed = state.join("last-completed.json");
            reject_links(&completed)?;
            if completed.try_exists()? {
                let record: Pending = serde_json::from_str(&read_text(&completed, RECORD_LIMIT)?)?;
                self.cleanup_codex_tree(
                    c,
                    &record.stage,
                    &record.next,
                    "skilvella-staging",
                    client,
                )?;
                self.cleanup_codex_tree(
                    c,
                    &record.retired,
                    &record.previous,
                    "skilvella-retired",
                    client,
                )?;
            }
            Ok(())
        }
        fn cleanup_codex_tree(
            &self,
            c: &Connection,
            path: &Path,
            manifest: &Manifest,
            category: &str,
            client: SkillClient,
        ) -> Result<()> {
            ensure!(
                manifest.owner == self.db,
                "Skill entry cleanup belongs to another library"
            );
            if path.as_os_str().is_empty() {
                return Ok(());
            }
            ensure!(
                valid_root(client, &manifest.root),
                "Invalid skill entry cleanup root"
            );
            let expected = manifest
                .root
                .parent()
                .and_then(Path::parent)
                .context("Invalid skill entry cleanup root")?
                .join(category);
            ensure!(
                is_area_entry(&expected, path),
                "Invalid skill entry cleanup path"
            );
            // 片付け済みの記録は消す対象がないので、後から重なった管理フォルダーの検査をしない。
            if matches!(
                fs::symlink_metadata(path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            ) {
                return Ok(());
            }
            ensure_source_boundaries(c, &manifest.root)?;
            validate_tree(path, path, &manifest.files).with_context(|| format!("呼び出し入口の索引の一時領域 {} を安全に清掃できません。利用者の編集または未完の索引一時ファイルを確認して再試行してください", path.display()))?;
            if path.try_exists()? {
                remove_owned_tree(path, path, &manifest.files)?;
            }
            Ok(())
        }
        fn recover_codex(&self, c: &Connection, state: &Path, client: SkillClient) -> Result<()> {
            let path = state.join("pending.json");
            reject_links(&path)?;
            if !path.try_exists()? {
                return Ok(());
            }
            let pending: Pending = serde_json::from_str(&read_text(&path, RECORD_LIMIT)?)?;
            for manifest in [&pending.previous, &pending.next] {
                ensure!(
                    manifest.owner == self.db,
                    "Skill entry recovery belongs to another library"
                );
                ensure!(
                    manifest.root.as_os_str().is_empty() || valid_root(client, &manifest.root),
                    "Invalid skill entry recovery root"
                );
            }
            for (entry, root, name) in [
                (&pending.stage, &pending.next.root, "skilvella-staging"),
                (
                    &pending.retired,
                    &pending.previous.root,
                    "skilvella-retired",
                ),
            ] {
                ensure!(
                    entry.as_os_str().is_empty() == root.as_os_str().is_empty(),
                    "Invalid skill entry recovery path"
                );
                if !entry.as_os_str().is_empty() {
                    let parent = root
                        .parent()
                        .and_then(Path::parent)
                        .context("Invalid skill entry root")?
                        .join(name);
                    ensure!(
                        is_area_entry(&parent, entry),
                        "Invalid skill entry recovery path"
                    );
                    reject_links(entry)?;
                }
            }
            let unpublish = !pending.next.root.as_os_str().is_empty()
                && pending.next.root.try_exists()?
                && !pending.stage.try_exists()?;
            let unretire =
                !pending.retired.as_os_str().is_empty() && pending.retired.try_exists()?;
            // 何も移動しない復旧は記録を書き戻すだけなので、後から重なった管理フォルダーを検査しない。
            if unpublish || unretire {
                for manifest in [&pending.previous, &pending.next] {
                    if !manifest.root.as_os_str().is_empty() {
                        ensure_source_boundaries(c, &manifest.root)?;
                    }
                }
            }
            if unpublish {
                validate_tree(&pending.next.root, &pending.next.root, &pending.next.files)?;
                super::migration::rename_no_replace(&pending.next.root, &pending.stage)?;
            }
            if unretire {
                validate_tree(&pending.retired, &pending.retired, &pending.previous.files)?;
                reject_links(&pending.previous.root)?;
                super::migration::rename_no_replace(&pending.retired, &pending.previous.root)?;
            }
            save_manifest(&state.join("manifest.json"), &pending.previous)?;
            finish_pending(state)?;
            Ok(())
        }

        /// リンク方式のクライアント（Claude Code・GitHub Copilot・Devin）向けに、生成物の
        /// 各スキルフォルダーへのリンクを探索先（`~/.claude/skills` など）に揃える。
        ///
        /// - 探索先の `<name>/SKILL.md` の1階層しか探索しない（または深さが未確認の）ため、
        ///   生成物は探索外の所有フォルダーへ一括公開し、探索先にはリンクだけを置く。
        /// - Windowsはジャンクション（管理者権限・開発者モード不要）、macOS・Linuxは
        ///   シンボリックリンクを使う。リンクの削除は中身に触れない。
        /// - 作成したリンクはクライアントごとの `<所有記録>/links.json` に記録し、記録と一致する
        ///   リンクだけを外す。利用者のフォルダー・別の場所へのリンクは上書きせず、エラーとして表示する。
        /// - Claude Codeだけは、旧版で手動移行した、Codex入口（`~/.agents/skills/skilvella/<name>`）への
        ///   同名リンクをSkilvellaの生成物しか指さないものとして引き継いで張り替える。
        ///
        /// `force` のときだけ、今回の入口名（`desired`）と衝突した同名の項目を削除してリンクに置き換える
        /// （`force_overwrite_entries` 専用。置換数は `replaced` へ足す）。
        fn sync_client_links(
            &self,
            c: &Connection,
            client: SkillClient,
            force: bool,
            replaced: &mut usize,
        ) -> Result<()> {
            let Some(link_suffix) = link_suffix(client) else {
                return Ok(());
            };
            let label = client.label();
            let state = self.client_state(client)?;
            let record_path = state.join("links.json");
            reject_links(&record_path)?;
            // 読んだ生文字列を保持し、同じ内容なら書き直さない（mtimeを変えない）。
            let saved: Option<String> = if record_path.try_exists()? {
                Some(read_text(&record_path, RECORD_LIMIT)?)
            } else {
                None
            };
            let record: LinkRecord = if let Some(text) = &saved {
                serde_json::from_str(text)?
            } else {
                LinkRecord {
                    owner: self.db.clone(),
                    ..Default::default()
                }
            };
            ensure!(
                record.owner == self.db,
                "{label} link record belongs to another library"
            );
            // 公開済みの生成物（復旧後の状態を含む）から、張るべきリンク名を決める。
            let manifest_path = state.join("manifest.json");
            reject_links(&manifest_path)?;
            let mut store = PathBuf::new();
            let mut desired = BTreeSet::new();
            if manifest_path.try_exists()? {
                let manifest: Manifest =
                    serde_json::from_str(&read_text(&manifest_path, RECORD_LIMIT)?)?;
                ensure!(
                    manifest.owner == self.db,
                    "Skill entry export belongs to another library"
                );
                if !manifest.root.as_os_str().is_empty() {
                    ensure!(
                        valid_root(client, &manifest.root),
                        "Invalid skill entry ownership manifest root"
                    );
                    desired = manifest
                        .files
                        .keys()
                        .filter_map(|path| path.split_once('/').map(|(name, _)| name))
                        .filter(|name| valid_link_name(name))
                        .map(str::to_owned)
                        .collect();
                    store = manifest.root;
                }
            }
            if desired.is_empty() && record.names.is_empty() {
                // 未使用のクライアントでは利用者のフォルダーに触れない。
                return Ok(());
            }
            let dir = if store.as_os_str().is_empty() {
                None
            } else {
                link_dir(&store, client)
            };
            let mut kept = BTreeSet::new();
            let mut failures = Vec::new();
            // 1) 記録済みのリンクのうち、不要になったものと置き場が変わったものを外す。
            let record_valid = record.dir.is_absolute()
                && record.dir.ends_with(link_suffix)
                && valid_root(client, &record.target);
            if record_valid {
                for name in record.names.iter().filter(|name| valid_link_name(name)) {
                    let path = record.dir.join(name);
                    let still_wanted = record.target == store
                        && dir.as_deref() == Some(record.dir.as_path())
                        && desired.contains(name);
                    match link_target(&path) {
                        Ok(Some(actual)) if same_path(&actual, &record.target.join(name)) => {
                            if still_wanted {
                                kept.insert(name.clone());
                            } else if let Err(error) = remove_link(&path) {
                                // 外せなかったリンクは次回も再試行できるよう記録に残す。
                                kept.insert(name.clone());
                                failures.push(format!("{}: {error:#}", path.display()));
                            }
                        }
                        // 利用者が置き換えた・消したものは触らず、所有記録から外す。
                        Ok(_) => {}
                        Err(error) => {
                            kept.insert(name.clone());
                            failures.push(format!("{}: {error:#}", path.display()));
                        }
                    }
                }
            }
            let relocating = record.target != store || dir.as_deref() != Some(record.dir.as_path());
            if relocating && !kept.is_empty() {
                // 旧置き場のリンクを外せなかった場合は、旧記録を保って次回に再試行する。
                // 1つの記録に新旧2つの置き場を混在させない。
                let text = serde_json::to_string(&LinkRecord {
                    names: kept,
                    ..record
                })?;
                if saved.as_deref() != Some(text.as_str()) {
                    save_text(&record_path, &text)?;
                }
                bail!(
                    "{label}の入口リンクを更新できません: {}",
                    failures.join("; ")
                );
            }
            // 2) 必要なリンクを作る。既存の同名項目は所有を確認できたものだけ扱う。
            let mut conflicts = Vec::new();
            if let Some(dir) = &dir {
                reject_links(dir)?;
                fs::create_dir_all(dir)?;
                // 旧版の手動移行リンクの引き継ぎはClaude Codeだけに限る。他のクライアントで
                // Codex入口へのリンクを見つけても利用者のものとして扱い、上書きしない。
                let legacy = if client == SkillClient::Claude {
                    target(c, SkillClient::Codex)?
                } else {
                    None
                };
                let pending: Vec<String> = desired.difference(&kept).cloned().collect();
                // リンク置き場が管理フォルダーと重なるときは、強制削除せず通常の衝突扱いにする。
                let force = force && ensure_outside_sources(c, dir).is_ok();
                for name in &pending {
                    match place_link(dir, name, &store, &desired, legacy.as_deref(), force) {
                        Ok(LinkPlacement::Linked) => {
                            kept.insert(name.clone());
                        }
                        Ok(LinkPlacement::Replaced) => {
                            kept.insert(name.clone());
                            *replaced += 1;
                        }
                        Ok(LinkPlacement::Conflict) => conflicts.push(name.clone()),
                        Err(error) => {
                            failures.push(format!("{}: {error:#}", dir.join(name).display()))
                        }
                    }
                }
            }
            // 3) 衝突・失敗の有無にかかわらず、作成済みのリンクを所有記録へ残す。
            let next = LinkRecord {
                owner: self.db.clone(),
                dir: dir.clone().unwrap_or_default(),
                target: store,
                names: kept,
            };
            if next.names.is_empty() {
                if record_path.try_exists()? {
                    fs::remove_file(&record_path)?;
                }
            } else {
                fs::create_dir_all(&state)?;
                let text = record_text(&next)?;
                if saved.as_deref() != Some(text.as_str()) {
                    save_text(&record_path, &text)?;
                }
            }
            if !conflicts.is_empty() {
                bail!(
                    "{label}の探索先 {} に同名のスキルがあるため、入口のリンクを作成しませんでした（上書きしません）: {}",
                    dir.as_deref().unwrap_or(Path::new("")).display(),
                    conflicts.join(", ")
                );
            }
            ensure!(
                failures.is_empty(),
                "{label}の入口リンクを更新できません: {}",
                failures.join("; ")
            );
            Ok(())
        }
    }

    /// リンク方式のクライアント向けリンクの所有記録（クライアントごとの `links.json`）。
    /// `target` は作成時の生成物フォルダー。形式はClaude Code専用だった旧版と同じ。
    #[derive(Default, Serialize, Deserialize)]
    struct LinkRecord {
        owner: PathBuf,
        dir: PathBuf,
        target: PathBuf,
        names: BTreeSet<String>,
    }

    /// 入口の対象になる（有効・公開・存在・エラーなし）スキルのうち、同じ名前が複数あるもの。
    /// 重複名は入口名に識別子の接頭辞を付けて衝突を避けるため、生成と画面表示で共用する。
    fn duplicate_skill_names(c: &Connection) -> Result<HashSet<String>> {
        let mut statement = c.prepare("SELECT k.name FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.published=1 AND k.missing=0 AND k.error IS NULL GROUP BY k.name HAVING count(*)>1")?;
        Ok(statement
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?)
    }

    /// 主入口（`<名前>/SKILL.md`）の本文を作る。`embedded` は取り出し済みの埋め込み用の原本本文。
    fn main_entry_text(
        client: SkillClient,
        id: &str,
        name: &str,
        entry: &Entry,
        embedded: Option<Embedded>,
        policy: &CodexSkillPolicy,
    ) -> Result<String> {
        let description = entry.description.replace('<', "(").replace('>', ")");
        let description = if description.trim_start().starts_with("[TODO:") {
            format!("Skilvella: {description}")
        } else {
            description
        };
        let description: String = description.chars().take(1024).collect();
        // 原本のfrontmatterの一部は Claude Code の入口だけへ引き継ぐ（他クライアントは不変）。
        let inherited = if client == SkillClient::Claude {
            entry.claude_frontmatter.as_str()
        } else {
            ""
        };
        let name_json = serde_json::to_string(name)?;
        let description_json = serde_json::to_string(&description)?;
        let id_json = serde_json::to_string(id)?;
        // `context: fork` のClaude Code入口だけ原本本文を埋め込む。入口全体が
        // CONTENT_LIMITを超える場合は従来の案内文に戻す（エラーにしない）。
        let embedded = embedded
            .map(|e| {
                let mut body = e.body;
                if !body.ends_with('\n') {
                    body.push('\n');
                }
                let text = format!(
                    "---\nname: {name_json}\ndescription: {description_json}\n{}---\n{}\n\n{body}\n{EMBEDDED_NOTES}",
                    e.frontmatter,
                    EMBEDDED_PREAMBLE
                        .replace("{id}", &id_json)
                        .replace("{base_dir}", &e.base_dir)
                );
                frontmatter_policy(client, text, policy.automatic, policy.command)
            })
            .filter(|text| text.len() as u64 <= CONTENT_LIMIT);
        Ok(match embedded {
            Some(text) => text,
            None => {
                let text = format!(
                    "---\nname: {}\ndescription: {}\n{inherited}---\nUse Skilvella MCP load_skill with the fixed id {} before following this skill. Read references only through read_skill_file with this id. To run a script named by a relative path in the skill text, use the absolute path base_dir returned by load_skill plus that path. If this invocation came with arguments (Claude Code appends them as a final `ARGUMENTS:` line), use them as the loaded skill's arguments: fill its argument placeholders, or treat them as its input if it has none.\n\n{MCP_ACCESS}",
                    name_json, description_json, id_json
                );
                frontmatter_policy(client, text, policy.automatic, policy.command)
            }
        })
    }
    /// 分岐スキルの派生入口（`<名前>/SKILL.md` と、Codexでは `agents/openai.yaml`）を `desired` へ足す。
    /// 全スキルの主入口を入れた後に呼ぶ。
    fn derived_entry_files(
        c: &Connection,
        client: SkillClient,
        parents: &[DerivedParent],
        desired: &mut BTreeMap<String, String>,
    ) -> Result<()> {
        if parents.is_empty() {
            return Ok(());
        }
        let mut reserved = reserved_command_names(c)?;
        reserved.extend(
            desired
                .keys()
                .filter_map(|key| key.split_once('/').map(|(name, _)| name.to_owned())),
        );
        let refs: Vec<(&str, &[Subcommand])> = parents
            .iter()
            .map(|p| (p.name.as_str(), p.subs.as_slice()))
            .collect();
        for (parent, index, name) in derived_names(&refs, &reserved) {
            let parent = &parents[parent];
            let sub = &parent.subs[index];
            let plain = !parent.original.is_empty()
                && parent.original.chars().count() <= 64
                && !parent
                    .original
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '$' | '`' | '"' | '\\' | '<' | '>'));
            let shown = if plain {
                &parent.original
            } else {
                &parent.name
            };
            let label = format!("{shown} {} sub-command", sub.name);
            let suffix = format!(" ({label})");
            let head: String = sub
                .description
                .replace('<', "(")
                .replace('>', ")")
                .chars()
                .take(1024usize.saturating_sub(suffix.chars().count()))
                .collect();
            let description = if head.trim().is_empty() {
                label.clone()
            } else {
                format!("{head}{suffix}")
            };
            let claude_lines = if client == SkillClient::Claude {
                let hint = if sub.hint.is_empty() {
                    String::new()
                } else {
                    format!("argument-hint: {}\n", serde_json::to_string(&sub.hint)?)
                };
                format!("{}{hint}", parent.inherited)
            } else {
                String::new()
            };
            let text = format!(
                "---\nname: {}\ndescription: {}\n{claude_lines}---\nThis is a shortcut for the `{}` sub-command of the published skill \"{shown}\". Use Skilvella MCP load_skill with the fixed id {} before following this skill, then follow the loaded skill as if it had been invoked with `{}` as its first argument, followed by any arguments of this invocation (Claude Code appends them as a final `ARGUMENTS:` line). Read references only through read_skill_file with this id. To run a script named by a relative path in the skill text, use the absolute path base_dir returned by load_skill plus that path.\n\n{MCP_ACCESS}",
                serde_json::to_string(&name)?,
                serde_json::to_string(&description)?,
                sub.name,
                serde_json::to_string(&parent.id)?,
                sub.name
            );
            desired.insert(
                format!("{name}/SKILL.md"),
                frontmatter_policy(client, text, false, true),
            );
            if invocation_control(client) == InvocationControl::OpenAiYaml {
                desired.insert(
                    format!("{name}/agents/openai.yaml"),
                    format!(
                        "interface:\n  display_name: {}\npolicy:\n  allow_implicit_invocation: false\n",
                        serde_json::to_string(&format!("{shown} {}", sub.name))?
                    ),
                );
            }
        }
        Ok(())
    }

    /// 呼び出し入口のコマンド名（生成する `<name>/SKILL.md` のフォルダー名）を決める純粋関数。
    ///
    /// - クライアントが受け付けない名前（英小文字・数字・`-` 以外、64文字超など）は `skill-<id先頭8文字>`
    /// - 同名の公開スキルがある場合と、検索用入口 `skilvella-search` と同名の場合は `-<id先頭8文字>` を付ける
    ///
    /// 入口生成（`export_codex`）と管理画面の表示の両方がこの関数を使い、名前の規則を1か所に保つ。
    fn entry_command_name(id: &str, original: &str, duplicate: bool) -> String {
        let valid_name = !original.is_empty()
            && original.len() <= 64
            && !original.contains("--")
            && !original.starts_with('-')
            && !original.ends_with('-')
            && original
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let suffix = &id[..id.len().min(8)];
        let mut name = if valid_name {
            original.to_owned()
        } else {
            format!("skill-{suffix}")
        };
        if name == "skilvella-search" || duplicate {
            name.truncate(55);
            name = format!("{}-{suffix}", name.trim_end_matches('-'));
        }
        name
    }

    /// 派生入口が使えない名前（検索用入口・対象スキルの生の名前と主入口名）。
    fn reserved_command_names(c: &Connection) -> Result<HashSet<String>> {
        let duplicates = duplicate_skill_names(c)?;
        let mut statement = c.prepare("SELECT k.id,k.name FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.published=1 AND k.missing=0 AND k.error IS NULL")?;
        let rows = statement
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut reserved = HashSet::from(["skilvella-search".to_owned()]);
        for (id, name) in rows {
            reserved.insert(entry_command_name(&id, &name, duplicates.contains(&name)));
            reserved.insert(name);
        }
        Ok(reserved)
    }

    /// 派生入口名（親の入口名-分岐名）を決める純粋関数。
    /// 64字超・`--` を含む名前、予約名と同名のもの、派生どうしの同名（すべて）は飛ばす。
    /// 戻り値は (親の添字, 分岐の添字, 名前)。
    fn derived_names(
        parents: &[(&str, &[Subcommand])],
        reserved: &HashSet<String>,
    ) -> Vec<(usize, usize, String)> {
        let mut candidates = Vec::new();
        for (parent, (name, subs)) in parents.iter().enumerate() {
            for (index, sub) in subs.iter().enumerate() {
                let derived = format!("{name}-{}", sub.name);
                if derived.len() <= 64 && !derived.contains("--") {
                    candidates.push((parent, index, derived));
                }
            }
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (_, _, name) in &candidates {
            *counts.entry(name.clone()).or_default() += 1;
        }
        candidates
            .into_iter()
            .filter(|(_, _, name)| counts[name] == 1 && !reserved.contains(name))
            .collect()
    }

    /// `place_link` の結果。
    enum LinkPlacement {
        /// 作成した、または既に正しいリンクがあった（旧Codexリンクの張り替え・pin方式の引き継ぎを含む）。
        Linked,
        /// 強制上書きで、衝突した同名の項目を消してリンクにした。
        Replaced,
        /// 利用者の項目があり、上書きしなかった。
        Conflict,
    }
    /// 探索先 `dir` の `name` に、生成物 `store/<name>` へのリンクを置く。
    /// 分岐は上から、未存在なら作成 → 同じリンク先 → 旧Codexリンクの張り替え（`legacy` があるとき）→
    /// 旧 pin 方式の実フォルダーの引き継ぎ → `force` の強制上書き → 衝突。
    /// `adopt_pinned_entry` は副作用（フォルダー削除）があるため、前の分岐に当たらなかったときだけ評価する。
    fn place_link(
        dir: &Path,
        name: &str,
        store: &Path,
        desired: &BTreeSet<String>,
        legacy: Option<&Path>,
        force: bool,
    ) -> Result<LinkPlacement> {
        let path = dir.join(name);
        let expected = store.join(name);
        match link_target(&path)? {
            None if !super::migration::exists(&path)? => {
                reclaim_adoption_leftovers(dir, name, store, desired);
                create_link(&expected, &path)?;
                Ok(LinkPlacement::Linked)
            }
            Some(actual) if same_path(&actual, &expected) => Ok(LinkPlacement::Linked),
            Some(actual) if legacy.is_some_and(|codex| same_path(&actual, &codex.join(name))) => {
                remove_link(&path)?;
                create_link(&expected, &path)?;
                Ok(LinkPlacement::Linked)
            }
            // 旧版の pin 方式の実フォルダー（定型の SKILL.md だけ）は派生入口へ引き継ぐ。
            None if adopt_pinned_entry(&path, name, store, desired)? => {
                create_link(&expected, &path)?;
                Ok(LinkPlacement::Linked)
            }
            // 強制上書き: 衝突した同名の項目だけを消してリンクにする。
            _ if force => {
                remove_conflicting_entry(dir, name)?;
                create_link(&expected, &path)?;
                Ok(LinkPlacement::Replaced)
            }
            _ => Ok(LinkPlacement::Conflict),
        }
    }
    /// 引き継ぎの退避名（`.<入口名>.adopt-<UUID>`）のまま中断した残りを回収する。
    /// 空か、引き継ぎと同じ条件の SKILL.md だけのものに限り、失敗は次の機会に任せる。
    fn reclaim_adoption_leftovers(
        dir: &Path,
        name: &str,
        store: &Path,
        desired: &BTreeSet<String>,
    ) {
        let prefix = format!(".{name}.adopt-");
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let leftover = entry.file_name().to_str().is_some_and(|file| {
                file.strip_prefix(&prefix).is_some_and(|id| {
                    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
                })
            });
            let path = entry.path();
            if !leftover || reject_links(&path).is_err() || !path.is_dir() {
                continue;
            }
            if fs::read_dir(&path).is_ok_and(|mut items| items.next().is_none())
                || matches!(pinned_shortcut(&path, name, store, desired), Ok(Some(_)))
                    && fs::remove_file(path.join("SKILL.md")).is_ok()
            {
                let _ = fs::remove_dir(&path);
            }
        }
    }
    /// フォルダー `path` の中身が、入口 `name` へ引き継げる旧 pin 方式の定型の SKILL.md
    /// 1件だけなら、その本文を返す。
    fn pinned_shortcut(
        path: &Path,
        name: &str,
        store: &Path,
        desired: &BTreeSet<String>,
    ) -> Result<Option<String>> {
        use saphyr::LoadableYamlNode;
        let mut names = Vec::new();
        for item in fs::read_dir(path)? {
            names.push(item?.file_name());
        }
        if names.len() != 1 || names[0] != "SKILL.md" {
            return Ok(None);
        }
        let skill = path.join("SKILL.md");
        let meta = fs::symlink_metadata(&skill)?;
        if !meta.file_type().is_file() || meta.len() > 4096 {
            return Ok(None);
        }
        let Ok(text) = read_text(&skill, 4096) else {
            return Ok(None);
        };
        let Ok(yaml) = frontmatter_yaml(&text) else {
            return Ok(None);
        };
        let Ok(docs) = saphyr::Yaml::load_from_str(&yaml) else {
            return Ok(None);
        };
        let [doc] = docs.as_slice() else {
            return Ok(None);
        };
        let Some(mapping) = doc.as_mapping() else {
            return Ok(None);
        };
        let allowed = ["name", "description", "argument-hint", "user-invocable"];
        let present = allowed
            .iter()
            .filter(|key| doc.as_mapping_get(key).is_some())
            .count();
        if mapping.len() != present
            || doc.as_mapping_get("name").and_then(|v| v.as_str()) != Some(name)
        {
            return Ok(None);
        }
        let Some(body) = frontmatter_body(&text) else {
            return Ok(None);
        };
        let body = body.replace("\r\n", "\n");
        let body = body.trim();
        // 本文の「/<親> <分岐>」から親・分岐を取り、本文全体が定型文と一致するか確かめる。
        let Some((parent, sub)) = body
            .split('`')
            .nth(1)
            .and_then(|span| span.strip_prefix('/'))
            .and_then(|span| span.split_once(' '))
        else {
            return Ok(None);
        };
        let expected = format!(
            "<!-- impeccable-pinned-skill -->\n\nThis is a pinned shortcut for `/{parent} {sub}`.\n\nInvoke /{parent} {sub}, passing along any arguments provided here, and follow its instructions."
        );
        if body != expected || format!("{parent}-{sub}") != name || !desired.contains(parent) {
            return Ok(None);
        }
        // 今回生成した派生入口が、同じ分岐の入口であることを確かめる。
        let Ok(generated) = read_text(&store.join(name).join("SKILL.md"), CONTENT_LIMIT) else {
            return Ok(None);
        };
        if !generated.contains(&format!(
            "for the `{sub}` sub-command of the published skill"
        )) {
            return Ok(None);
        }
        Ok(Some(text))
    }
    /// 旧版の pin 方式（`/<親> <分岐>` を呼ぶだけの実フォルダー）を、派生入口のリンクへ引き継げるか調べて、
    /// 引き継げるなら SKILL.md とフォルダー（非再帰）を消す。条件外は何も変えず `false`。
    fn adopt_pinned_entry(
        path: &Path,
        name: &str,
        store: &Path,
        desired: &BTreeSet<String>,
    ) -> Result<bool> {
        if !fs::symlink_metadata(path)?.file_type().is_dir() {
            return Ok(false);
        }
        let Some(text) = pinned_shortcut(path, name, store, desired)? else {
            return Ok(false);
        };
        // 同じフォルダー内の一意名へ退避してから消し、途中で失敗したら元の名前と中身へ戻す。
        let moved = path.with_file_name(format!(".{name}.adopt-{}", uuid::Uuid::new_v4()));
        fs::rename(path, &moved)?;
        let removed = fs::remove_file(moved.join("SKILL.md")).and_then(|_| {
            fs::remove_dir(&moved).inspect_err(|_| {
                let _ = fs::write(moved.join("SKILL.md"), &text);
            })
        });
        if let Err(error) = removed {
            if moved.try_exists().unwrap_or(true) {
                if !moved.join("SKILL.md").exists() {
                    let _ = fs::write(moved.join("SKILL.md"), &text);
                }
                fs::rename(&moved, path).with_context(|| {
                    format!(
                        "Cannot restore the pinned skill folder; its contents remain at {} ({error})",
                        moved.display()
                    )
                })?;
            }
            return Err(error.into());
        }
        Ok(true)
    }

    /// Codexの `agents/openai.yaml` の代わりに、frontmatterで使い方を制御する。
    /// - 自動選択とコマンドの両方: 何も加えず、各クライアントの既定に任せる。
    /// - コマンドのみ（手動の `/name` 呼び出しは残る）: Claude Code・Grok・Cursor・GitHub Copilotは
    ///   `disable-model-invocation: true`、Devinは `triggers: [user]` を加える。
    /// - 自動選択のみ: `SkillClient::hides_automatic_only_command` のクライアントは
    ///   `user-invocable: false` で / メニューから隠す。隠す手段がないクライアントは何も加えない。
    fn frontmatter_policy(
        client: SkillClient,
        text: String,
        automatic: bool,
        command: bool,
    ) -> String {
        let line = match (automatic, command) {
            (true, true) | (false, false) => return text,
            (true, false) if client.hides_automatic_only_command() => "user-invocable: false\n",
            (true, false) => return text,
            (false, true) => match invocation_control(client) {
                InvocationControl::OpenAiYaml => return text,
                InvocationControl::DisableModelInvocation => "disable-model-invocation: true\n",
                InvocationControl::UserTriggers => "triggers: [user]\n",
            },
        };
        // 生成文は必ず `---\n...\n---\n` で始まるため、閉じ区切りの直前へ1行加える。
        match text[3..].find("\n---\n") {
            Some(index) => {
                let at = 3 + index + 1;
                format!("{}{line}{}", &text[..at], &text[at..])
            }
            None => text,
        }
    }

    /// 空でなく制御文字を含まない文字列だけを受け入れる。
    fn plain_text(value: Option<&str>) -> Option<&str> {
        value.filter(|v| {
            !v.is_empty()
                && !v
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}'))
        })
    }

    /// 埋め込む本文（frontmatterの後ろ、改変なし）。空白だけ、または本文が
    /// Claude Code の実行構文（`!` で始まるインライン・フェンス）や `CLAUDE_SKILL_DIR` を含む場合は `None`。
    fn embeddable_body(content: &str) -> Option<&str> {
        let body = super::frontmatter_body(content)?;
        let exec_inline = body.match_indices("!`").any(|(at, _)| {
            !body[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        // Claude Code のブロック構文は行頭に限らない（引用・箇条書き・行の途中）。保守的に、
        // 3個以上の ` または ~ の連続の後ろに、空白（改行を含む）を挟んで `!` が続く箇所を除外する。
        let exec_fence = ['`', '~'].into_iter().any(|fence| {
            let mut rest = body;
            while let Some(at) = rest.find(fence) {
                let run = rest[at..].chars().take_while(|&c| c == fence).count();
                rest = &rest[at + run..];
                if run >= 3 && rest.trim_start().starts_with('!') {
                    return true;
                }
            }
            false
        });
        (!body.trim().is_empty()
            && !body.contains("CLAUDE_SKILL_DIR")
            && !exec_inline
            && !exec_fence)
            .then_some(body)
    }

    /// 原本のfrontmatterのうち、Claude Code の入口へ引き継ぐ許可リストの項目だけを
    /// `key: <JSON>\n` の行で返す。値は解析結果を型確認して書き直し、原本の行は写さない。
    /// `agent` と `background` は `context: fork` のときだけ出す。型不正・入れ子の値はそのキーだけ捨てる。
    /// `arguments` は `with_arguments`（本文を埋め込む入口）のときだけ出す。
    /// 解析できない原本は空文字を返す（入口の生成は止めない）。
    fn claude_frontmatter(content: &str, with_arguments: bool) -> String {
        use saphyr::LoadableYamlNode;
        let Ok(yaml) = super::frontmatter_yaml(content) else {
            return String::new();
        };
        let Ok(docs) = saphyr::Yaml::load_from_str(&yaml) else {
            return String::new();
        };
        let [doc] = docs.as_slice() else {
            return String::new();
        };
        let get = |key: &str| doc.as_mapping_get(key);
        let text = |key: &str| plain_text(get(key).and_then(|v| v.as_str()));
        let fork = get("context").and_then(|v| v.as_str()) == Some("fork");
        let quote = |value: Option<&str>| value.and_then(|v| serde_json::to_string(v).ok());
        let paths = get("paths").and_then(|v| match v.as_sequence() {
            Some(items) if !items.is_empty() => items
                .iter()
                .map(|item| plain_text(item.as_str()))
                .collect::<Option<Vec<_>>>()
                .and_then(|items| serde_json::to_string(&items).ok()),
            Some(_) => None,
            None => quote(plain_text(v.as_str())),
        });
        let effort =
            text("effort").filter(|v| matches!(*v, "low" | "medium" | "high" | "xhigh" | "max"));
        let background = get("background").and_then(|v| v.as_bool());
        // `arguments` は本文を埋め込む入口だけ。空白区切りの文字列か、文字列の配列。
        let arguments =
            get("arguments")
                .filter(|_| with_arguments)
                .and_then(|v| match v.as_sequence() {
                    Some(items) if !items.is_empty() => items
                        .iter()
                        .map(|item| plain_text(item.as_str()).filter(|s| !s.trim().is_empty()))
                        .collect::<Option<Vec<_>>>()
                        .and_then(|items| serde_json::to_string(&items).ok()),
                    Some(_) => None,
                    None => quote(plain_text(v.as_str()).filter(|s| !s.trim().is_empty())),
                });
        // 出力順は固定。値はすべて検証済みの文字列・真偽値・文字列配列のJSON表記。
        let values = [
            ("context", fork.then(|| "\"fork\"".to_owned())),
            ("agent", quote(text("agent").filter(|_| fork))),
            (
                "background",
                background.filter(|_| fork).map(|v| v.to_string()),
            ),
            ("model", quote(text("model"))),
            ("effort", quote(effort)),
            ("argument-hint", quote(text("argument-hint"))),
            ("arguments", arguments),
            ("paths", paths),
        ];
        values
            .into_iter()
            .filter_map(|(key, value)| value.map(|v| format!("{key}: {v}\n")))
            .collect()
    }

    /// リンク名として安全な1階層の名前だけを受け入れる（記録の改ざん対策）。
    fn valid_link_name(name: &str) -> bool {
        !name.is_empty()
            && name != "."
            && name != ".."
            && !name.ends_with(['.', ' '])
            && !name.contains(['/', '\\', ':', '\0'])
    }

    /// 生成物の一時領域（`skilvella-staging` / `skilvella-retired`）の項目かを判定する純粋関数。
    ///
    /// `area` は「生成先rootの祖父フォルダー/カテゴリ名」。直下にありUUID名であることだけを見る。
    /// 祖父フォルダーが取れない場合のエラー文面・空パスの扱い・リンク検査は呼び出し元ごとに
    /// 異なるため、ここには含めず各呼び出し元に残す（所有記録の検査を弱めないため）。
    fn is_area_entry(area: &Path, path: &Path) -> bool {
        path.parent() == Some(area)
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| uuid::Uuid::parse_str(name).is_ok())
    }

    /// リンク（Windowsのジャンクションを含む）なら絶対パスのリンク先を返す。
    /// 実フォルダー・ファイル・不在は `None`。
    fn link_target(path: &Path) -> Result<Option<PathBuf>> {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // Rust標準はジャンクションも名前代理のリパースポイントとしてリンク扱いにする。
        if !meta.file_type().is_symlink() {
            return Ok(None);
        }
        let target = fs::read_link(path)?;
        Ok(Some(if target.is_absolute() {
            target
        } else {
            path.parent().unwrap_or(Path::new("")).join(target)
        }))
    }

    /// `\\?\`・`\??\` の有無と区切り文字、Windows・macOSの大文字小文字差を無視して比べる。
    fn same_path(left: &Path, right: &Path) -> bool {
        fn plain(path: &Path) -> String {
            let text = path.to_string_lossy();
            let text = if cfg!(windows) {
                text.replace('/', "\\")
            } else {
                text.into_owned()
            };
            let text = text
                .strip_prefix(r"\\?\UNC\")
                .map(|rest| format!(r"\\{rest}"))
                .or_else(|| text.strip_prefix(r"\\?\").map(str::to_owned))
                .or_else(|| text.strip_prefix(r"\??\").map(str::to_owned))
                .unwrap_or(text.clone());
            text.trim_end_matches(['/', '\\']).to_owned()
        }
        let (left, right) = (plain(left), plain(right));
        if cfg!(any(windows, target_os = "macos")) {
            left.eq_ignore_ascii_case(&right)
        } else {
            left == right
        }
    }

    /// フォルダーへのリンクを作る。既存項目があれば失敗し、上書きしない。
    pub fn create_link(target: &Path, link: &Path) -> Result<()> {
        ensure!(target.is_absolute(), "Link target must be absolute");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
                .with_context(|| format!("Cannot create link {}", link.display()))?;
        }
        #[cfg(windows)]
        {
            create_junction(target, link)
                .with_context(|| format!("Cannot create junction {}", link.display()))?;
        }
        Ok(())
    }

    /// 強制上書きで、探索先 `dir` 直下の同名の項目 `name` を削除する。
    /// リンク（ジャンクション・シンボリックリンク）はリンクだけを外し、中身には触れない。
    /// リンクでない実フォルダーだけを再帰削除し、通常ファイルはファイルとして削除する。
    /// 削除の直前に種別を調べ直す。`name` は1階層の安全な名前に限る。
    fn remove_conflicting_entry(dir: &Path, name: &str) -> Result<()> {
        ensure!(valid_link_name(name), "Invalid link name");
        let path = dir.join(name);
        ensure!(
            path.parent() == Some(dir),
            "Entry is outside the link directory"
        );
        let file_type = fs::symlink_metadata(&path)?.file_type();
        if file_type.is_symlink() {
            remove_link(&path)
        } else if file_type.is_dir() {
            fs::remove_dir_all(&path)?;
            Ok(())
        } else {
            fs::remove_file(&path)?;
            Ok(())
        }
    }

    /// リンク自体だけを外す。リンク先の生成物には触れない。
    fn remove_link(path: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            // ジャンクション・ディレクトリリンクはremove_dir、ファイルリンクはremove_fileで外す。
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
            if fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
                fs::remove_dir(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        #[cfg(not(windows))]
        fs::remove_file(path)?;
        Ok(())
    }

    /// 空フォルダーを作り、マウントポイントのリパースデータを設定してジャンクションにする。
    /// シンボリックリンクと違い、管理者権限・開発者モードを必要としない。
    #[cfg(windows)]
    fn create_junction(target: &Path, link: &Path) -> Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::{
            Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE},
            Storage::FileSystem::{
                CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
                OPEN_EXISTING,
            },
            System::IO::DeviceIoControl,
        };
        const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
        let text = target.to_string_lossy();
        // 置換名はNT形式（\??\C:\...）、表示名は通常のWin32形式にする。
        let (substitute, print) = if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            (format!(r"\??\UNC\{rest}"), format!(r"\\{rest}"))
        } else if let Some(rest) = text.strip_prefix(r"\\?\") {
            (format!(r"\??\{rest}"), rest.to_owned())
        } else {
            (format!(r"\??\{text}"), text.clone().into_owned())
        };
        let substitute: Vec<u16> = substitute.encode_utf16().collect();
        let print: Vec<u16> = print.encode_utf16().collect();
        let path_bytes = (substitute.len() + 1 + print.len() + 1) * 2;
        // MountPointReparseBuffer: 4つのu16（名前の位置と長さ）＋名前本体。
        let data_length = u16::try_from(8 + path_bytes).context("Junction target is too long")?;
        let mut buffer = Vec::with_capacity(8 + usize::from(data_length));
        buffer.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buffer.extend_from_slice(&data_length.to_le_bytes());
        buffer.extend_from_slice(&0u16.to_le_bytes());
        buffer.extend_from_slice(&0u16.to_le_bytes());
        buffer.extend_from_slice(&((substitute.len() * 2) as u16).to_le_bytes());
        buffer.extend_from_slice(&(((substitute.len() + 1) * 2) as u16).to_le_bytes());
        buffer.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
        for unit in substitute
            .iter()
            .chain([&0])
            .chain(print.iter())
            .chain([&0])
        {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }
        fs::create_dir(link)?;
        let wide: Vec<u16> = link.as_os_str().encode_wide().chain(Some(0)).collect();
        let result = (|| -> Result<()> {
            // SAFETY: 終端付きのパスと、長さを明示したバッファだけを渡す。
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    std::ptr::null_mut(),
                )
            };
            ensure!(
                handle != INVALID_HANDLE_VALUE,
                "{}",
                std::io::Error::last_os_error()
            );
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    handle,
                    FSCTL_SET_REPARSE_POINT,
                    buffer.as_ptr().cast(),
                    buffer.len() as u32,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            let error = std::io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            ensure!(ok != 0, "{error}");
            Ok(())
        })();
        if result.is_err() {
            // 途中で失敗した空フォルダーを残さない。
            let _ = fs::remove_dir(link);
        }
        result
    }

    /// リンク置き場など、生成物以外に書き込む場所が管理フォルダーと重ならないことを確かめる。
    fn ensure_outside_sources(c: &Connection, path: &Path) -> Result<()> {
        let path = super::migration::normalize_path(path)?;
        let mut sources = c.prepare("SELECT path FROM sources WHERE active=1")?;
        for source in sources.query_map([], |r| r.get::<_, String>(0))? {
            let source = PathBuf::from(source?);
            ensure!(source.is_absolute(), "Invalid managed source path");
            ensure!(
                !super::migration::overlaps(&source, &path),
                "Client skill links overlap a managed source: {}",
                source.display()
            );
        }
        Ok(())
    }
    fn save_text(path: &Path, text: &str) -> Result<()> {
        reject_links(path)?;
        if path.try_exists()? {
            replace_record(path, text)
        } else {
            publish_new(path, text)
        }
    }
    fn ensure_source_boundaries(c: &Connection, root: &Path) -> Result<()> {
        let agents = root
            .parent()
            .and_then(Path::parent)
            .context("Invalid skill entry root")?;
        let targets = [
            root.to_owned(),
            agents.join("skilvella-staging"),
            agents.join("skilvella-retired"),
        ];
        let mut normalized: [Option<PathBuf>; 3] = Default::default();
        let mut sources = c.prepare("SELECT path FROM sources WHERE active=1")?;
        for source in sources.query_map([], |r| r.get::<_, String>(0))? {
            // 登録時に正規化済みのパスを使い、無関係な切断volumeを再解決しない。
            let source = PathBuf::from(source?);
            ensure!(source.is_absolute(), "Invalid managed source path");
            for (index, target) in targets.iter().enumerate() {
                // 正規化はソースが重なりの比較に進んだときだけ、対象ごとに1回行って使い回す。
                if normalized[index].is_none() {
                    normalized[index] = Some(super::migration::normalize_path(target)?);
                }
                let Some(target) = normalized[index].as_deref() else {
                    continue;
                };
                ensure!(
                    !super::migration::overlaps(&source, target),
                    "Skill entry export overlaps a managed source: {}",
                    source.display()
                );
            }
        }
        Ok(())
    }
    fn outside(root: &Path, category: &str) -> Result<PathBuf> {
        Ok(root
            .parent()
            .and_then(Path::parent)
            .context("Invalid skill entry root")?
            .join(category)
            .join(uuid::Uuid::new_v4().to_string()))
    }
    fn record_text(record: &impl Serialize) -> Result<String> {
        let text = serde_json::to_string(record)?;
        ensure!(
            text.len() as u64 <= RECORD_LIMIT,
            "Skill entry ownership record exceeds the size limit"
        );
        Ok(text)
    }
    fn save_manifest(path: &Path, manifest: &Manifest) -> Result<()> {
        // 直列化の失敗をリンク検査より先に返す従来の順序を保つため、先に文字列化する。
        save_text(path, &record_text(manifest)?)
    }
    fn finish_pending(state: &Path) -> Result<()> {
        let path = state.join("pending.json");
        let text = read_text(&path, RECORD_LIMIT)?;
        let destination = state.join("last-completed.json");
        reject_links(&destination)?;
        if destination.try_exists()? {
            replace_record(&destination, &text)?;
        } else {
            publish_new(&destination, &text)?;
        }
        fs::remove_file(path)?;
        Ok(())
    }
    fn publish_new(path: &Path, text: &str) -> Result<()> {
        // 呼び出しはすべて操作ロック内なので、残っている一時ファイルは中断した書込みの残骸で、
        // 捨てて作り直す。リンクや通常ファイル以外は触らず、下の作成で失敗させる。
        let temporary = path.with_extension("next");
        reject_links(&temporary)?;
        if fs::symlink_metadata(&temporary).is_ok_and(|meta| meta.is_file()) {
            fs::remove_file(&temporary)?;
        }
        write_new(&temporary, text)?;
        super::migration::rename_no_replace(&temporary, path).inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
    }
    /// 記録にフォルダー `relative` 配下のファイルがあるか。
    fn has_descendant(files: &BTreeMap<String, String>, relative: &str) -> bool {
        let prefix = format!("{relative}/");
        files
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(path, _)| path.starts_with(&prefix))
    }
    fn remove_owned_tree(root: &Path, path: &Path, files: &BTreeMap<String, String>) -> Result<()> {
        reject_links(path)?;
        for entry in fs::read_dir(path)? {
            let path = entry?.path();
            reject_links(&path)?;
            let relative = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                ensure!(
                    has_descendant(files, &relative),
                    "Unknown directory in retired skill entry index"
                );
                remove_owned_tree(root, &path, files)?;
            } else {
                let hash = files
                    .get(&relative)
                    .context("Unknown file in retired skill entry index")?;
                ensure!(
                    revision(&read_text(&path, CONTENT_LIMIT)?) == *hash,
                    "Retired skill entry index was edited by the user"
                );
                fs::remove_file(&path)?;
            }
        }
        fs::remove_dir(path)?;
        Ok(())
    }
    fn complete(manifest: &Manifest) -> Result<bool> {
        for relative in manifest.files.keys() {
            if !manifest.root.join(relative).try_exists()? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn validate_tree(root: &Path, path: &Path, files: &BTreeMap<String, String>) -> Result<()> {
        reject_links(path)?;
        if !path.try_exists()? {
            return Ok(());
        }
        ensure!(path.is_dir(), "Skill entry export directory was replaced");
        validate_entries(root, path, files)
    }
    /// `path` までの祖先は検査済みとし、以降は各項目自身がリンクでないことだけを確かめる
    /// （定期同期でファイルごとに祖先全体を調べ直さない）。
    fn validate_entries(root: &Path, path: &Path, files: &BTreeMap<String, String>) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            super::reject_link(&path)?;
            let relative = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            if entry.file_type()?.is_dir() {
                ensure!(
                    has_descendant(files, &relative),
                    "Unknown directory in skill entry export: {relative}"
                );
                validate_entries(root, &path, files)?;
            } else {
                ensure!(
                    entry.file_type()?.is_file(),
                    "Special file in skill entry export"
                );
                let expected = files.get(&relative).with_context(|| {
                    format!("Unknown file in skill entry export: {}", path.display())
                })?;
                ensure!(
                    revision(&super::read_checked_text(&path, CONTENT_LIMIT)?) == *expected,
                    "Skill entry export was edited by the user: {relative}"
                );
            }
        }
        Ok(())
    }
    fn write_new(path: &Path, text: &str) -> Result<()> {
        reject_links(path)?;
        let message = || {
            format!(
                "呼び出し入口の索引ファイル {} を作成できません。未完の索引一時ファイルを確認して再試行してください",
                path.display()
            )
        };
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .with_context(message)?;
        let written = file
            .write_all(text.as_bytes())
            .and_then(|_| file.sync_all());
        if written.is_err() {
            // 自分が作った書きかけは残さない（残ると次の書込みが止まる）。
            drop(file);
            let _ = fs::remove_file(path);
        }
        written.with_context(message)
    }
}
/// フォルダーへのリンク（Windowsはジャンクション）を作る。テストで旧版の手動リンクを再現するために公開する。
#[doc(hidden)]
pub use codex_index::create_link as create_directory_link;
mod migration {
    use super::{
        Library, delete_setting, put, rebuild_fts, refresh_valid_deferred, reject_links,
        setting_json,
    };
    use crate::model::ScanReport;
    use anyhow::{Context, Result, bail, ensure};
    use rusqlite::{Connection, params};
    use serde::{Deserialize, Serialize};
    use std::{
        fs,
        path::{Component, Path, PathBuf},
    };

    const PENDING: &str = "pending_migration";
    const NATIVE_ROOTS: &str = "native_skill_roots";

    #[derive(Serialize, Deserialize)]
    struct PendingMigration {
        alias: String,
        from: PathBuf,
        to: PathBuf,
        identity: DirectoryIdentity,
    }

    #[derive(Serialize, Deserialize, PartialEq, Eq)]
    struct DirectoryIdentity {
        volume: u64,
        file: u64,
    }

    impl Library {
        pub(super) fn record_native_roots(
            &self,
            home: &Path,
            codex_home: Option<&Path>,
        ) -> Result<()> {
            let c = self.connection()?;
            // 探索先は今回のhome/CODEX_HOMEだけを保持し、過去のvolumeを予約し続けない。
            let mut roots = Vec::new();
            let mut known = vec![home.join(".agents/skills"), home.join(".codex/skills")];
            if let Some(codex) = codex_home {
                known.push(codex.join("skills"));
            }
            for root in known {
                ensure!(root.is_absolute(), "Native skill root must be absolute");
                // 一時的なvolume不在でも既知の探索パスを保持し、管理画面を開く。
                let root = normalize_path(&root).unwrap_or(root);
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            put(&c, NATIVE_ROOTS, &serde_json::to_string(&roots)?)?;
            // 利用者ホーム自体も保持する（探索先がリンクだと、探索先からは求められない）。
            let home = normalize_path(home).unwrap_or_else(|_| home.to_owned());
            put(&c, super::USER_HOME, &serde_json::to_string(&home)?)?;
            Ok(())
        }

        pub(super) fn is_native_root(c: &Connection, path: &Path) -> Result<bool> {
            let path = normalize_path(path)?;
            let components: Vec<_> = path
                .components()
                .filter_map(|part| match part {
                    Component::Normal(value) => value.to_str(),
                    _ => None,
                })
                .collect();
            let standard = components.windows(2).any(|parts| {
                (path_component_eq(parts[0], ".agents") || path_component_eq(parts[0], ".codex"))
                    && path_component_eq(parts[1], "skills")
            });
            if standard {
                return Ok(true);
            }
            for root in native_roots(c)? {
                if path_is_within(&path, &normalize_path(&root)?) {
                    return Ok(true);
                }
            }
            Ok(false)
        }

        pub(super) fn ensure_no_pending_migration(&self) -> Result<()> {
            ensure!(
                read_pending(&self.connection()?)?.is_none(),
                "未完了のフォルダー移行があります。アプリを再起動して復旧してください"
            );
            Ok(())
        }

        fn check_migration_bounds(
            &self,
            c: &Connection,
            alias: &str,
            from: &Path,
            to: &Path,
        ) -> Result<()> {
            let data = self.data_parent()?;
            ensure!(
                !overlaps(to, data),
                "移動先とアプリのデータフォルダーが重なっています"
            );
            ensure!(!overlaps(to, from), "移動元と移動先が重なっています");
            ensure!(
                !Self::is_native_root(c, to)?,
                "エージェントが自動探索するフォルダー内へは移行できません"
            );
            let mut statement = c.prepare("SELECT path FROM sources WHERE alias<>?1")?;
            for row in statement.query_map([alias], |r| r.get::<_, String>(0))? {
                ensure!(
                    !overlaps(to, &normalize_path(Path::new(&row?))?),
                    "移動先と別の登録フォルダーが重なっています"
                );
            }
            Ok(())
        }

        fn finish_migration(&self, pending: &PendingMigration) -> Result<ScanReport> {
            verify_identity(&pending.to, &pending.identity)?;
            let mut c = self.connection()?;
            let tx = c.transaction()?;
            ensure!(
                tx.execute(
                    "UPDATE sources SET path=?2 WHERE alias=?1 AND active=1 AND path=?3",
                    params![
                        pending.alias,
                        pending
                            .to
                            .to_str()
                            .context("移動先はUTF-8である必要があります")?,
                        pending
                            .from
                            .to_str()
                            .context("移動元はUTF-8である必要があります")?
                    ]
                )? == 1,
                "移行元の登録状態が変更されています"
            );
            let mut settings = Self::directory_on(&tx)?;
            if settings.source_alias == pending.alias {
                settings.mode = "custom".into();
                settings.path = pending.to.to_string_lossy().into_owned();
                settings.custom_path = settings.path.clone();
                Self::save_directory(&tx, &settings)?;
            }
            let report = self.scan_on(&tx)?;
            let ids: Vec<String> = {
                let mut statement = tx.prepare(
                    "SELECT id FROM skills WHERE source=?1 AND missing=0 AND error IS NULL",
                )?;
                statement
                    .query_map([&pending.alias], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let mut touched: std::collections::HashSet<String> = Default::default();
            for id in ids {
                touched.extend(refresh_valid_deferred(&tx, &id, &self.locate(&tx, &id)?.1)?);
                tx.execute("UPDATE skills SET published=1 WHERE id=?1", [&id])?;
            }
            for source in touched {
                Self::resolve_duplicates(&tx, &source)?;
            }
            rebuild_fts(&tx)?;
            verify_identity(&pending.to, &pending.identity)?;
            clear_pending(&tx)?;
            tx.commit()?;
            Ok(report)
        }

        pub(super) fn recover_pending_migration(&self) -> Result<()> {
            let c = self.connection()?;
            let Some(pending) = read_pending(&c)? else {
                return Ok(());
            };
            reject_links(&pending.from)?;
            reject_links(&pending.to)?;
            ensure!(
                pending.from.is_absolute() && pending.to.is_absolute(),
                "移行復旧情報のパスが不正です"
            );
            self.check_migration_bounds(&c, &pending.alias, &pending.from, &pending.to)?;
            match (exists(&pending.from)?, exists(&pending.to)?) {
                (true, false) => {
                    verify_identity(&pending.from, &pending.identity)?;
                    ensure!(pending.from.is_dir(), "移行元がフォルダーではありません");
                    sync_rename_parents(&pending.from, &pending.to)?;
                    clear_pending(&c)?;
                }
                (false, true) => {
                    verify_identity(&pending.to, &pending.identity)?;
                    ensure!(pending.to.is_dir(), "移動先がフォルダーではありません");
                    check_tree(&pending.to)?;
                    sync_rename_parents(&pending.from, &pending.to)?;
                    self.finish_migration(&pending).with_context(|| {
                        format!(
                            "フォルダー移行を復旧できません。移行元: {} / 移動先: {}",
                            pending.from.display(),
                            pending.to.display()
                        )
                    })?;
                }
                _ => bail!(
                    "移行元と移動先の状態を自動判定できません。両方存在するか両方不在です。移行元: {} / 移動先: {}",
                    pending.from.display(),
                    pending.to.display()
                ),
            }
            Ok(())
        }
    }

    fn native_roots(c: &Connection) -> Result<Vec<PathBuf>> {
        // 未記録なら空、JSON不正ならErr（従来どおり）。
        Ok(setting_json(c, NATIVE_ROOTS)?.unwrap_or_default())
    }

    fn path_component_eq(left: &str, right: &str) -> bool {
        left.eq_ignore_ascii_case(right)
    }

    pub(super) fn overlaps(left: &Path, right: &Path) -> bool {
        path_is_within(left, right) || path_is_within(right, left)
    }

    pub(super) fn path_is_within(path: &Path, root: &Path) -> bool {
        let mut path = path.components();
        root.components().all(|part| {
            path.next().is_some_and(|candidate| {
                if cfg!(any(windows, target_os = "macos")) {
                    candidate
                        .as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&part.as_os_str().to_string_lossy())
                } else {
                    candidate == part
                }
            })
        })
    }

    pub(super) fn normalize_path(path: &Path) -> Result<PathBuf> {
        ensure!(path.is_absolute(), "フォルダーパスには絶対パスが必要です");
        let mut ancestor = path;
        let mut suffix = Vec::new();
        loop {
            match ancestor.canonicalize() {
                Ok(mut canonical) => {
                    for part in suffix.into_iter().rev() {
                        canonical.push(part);
                    }
                    return Ok(canonical);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    suffix.push(
                        ancestor
                            .file_name()
                            .context("フォルダーの親を解決できません")?
                            .to_os_string(),
                    );
                    ancestor = ancestor
                        .parent()
                        .context("フォルダーの親を解決できません")?;
                }
                Err(error) => return Err(error).context("フォルダーの正規パスを解決できません"),
            }
        }
    }

    fn sync_directory(path: &Path) -> Result<()> {
        #[cfg(unix)]
        fs::File::open(path)?.sync_all()?;
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    fn sync_rename_parents(from: &Path, to: &Path) -> Result<()> {
        let old_parent = from.parent().context("移動元の親が必要です")?;
        let new_parent = to.parent().context("移動先の親が必要です")?;
        sync_directory(old_parent)?;
        if old_parent != new_parent {
            sync_directory(new_parent)?;
        }
        Ok(())
    }

    fn check_tree(root: &Path) -> Result<()> {
        reject_links(root)?;
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            reject_links(&path)?;
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.is_dir()
                && path
                    .file_name()
                    .is_some_and(|name| path_component_eq(&name.to_string_lossy(), "skills"))
                && root.file_name().is_some_and(|name| {
                    path_component_eq(&name.to_string_lossy(), ".agents")
                        || path_component_eq(&name.to_string_lossy(), ".codex")
                })
            {
                bail!(
                    "移行元の内部にエージェントが自動探索するスキルフォルダーがあるため移行できません"
                );
            }
            if path
                .file_name()
                .is_some_and(|name| path_component_eq(&name.to_string_lossy(), ".git"))
            {
                ensure!(
                    metadata.is_dir(),
                    "git worktreeなど.git参照ファイルのあるフォルダーは移行できません"
                );
                check_git_directory(&path)?;
            }
            ensure!(
                metadata.is_dir() || metadata.is_file(),
                "特殊ファイルのあるフォルダーは移行できません"
            );
            if metadata.is_dir() {
                check_tree(&path)?;
            }
        }
        Ok(())
    }

    fn check_git_directory(git: &Path) -> Result<()> {
        // 外部のオブジェクトやworktreeへの参照はルート移動だけでは保全できない。
        for pointer in [
            "objects/info/alternates",
            "worktrees",
            "commondir",
            "config.worktree",
        ] {
            ensure!(
                !exists(&git.join(pointer))?,
                "Gitの外部共有・worktree参照があるフォルダーは移行できません"
            );
        }
        let config = git.join("config");
        reject_links(&config)?;
        if exists(&config)? {
            let text = super::read_text(&config, super::FILE_LIMIT)?;
            ensure!(
                !text.lines().any(|line| {
                    line.trim_start()
                        .split(['=', ' ', '\t'])
                        .next()
                        .is_some_and(|key| key.eq_ignore_ascii_case("worktree"))
                }),
                "Gitのworktree設定があるフォルダーは移行できません"
            );
        }
        Ok(())
    }

    /// リンクを辿らずに項目の有無を返す（壊れたリンクも「存在する」）。不在以外のI/O失敗はErr。
    /// 移行復旧とClaude Code用リンクの作成判定で共用する（`try_exists` はリンクを辿るため別物）。
    pub(super) fn exists(path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn directory_identity(path: &Path) -> Result<DirectoryIdentity> {
        reject_links(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = fs::metadata(path)?;
            ensure!(metadata.is_dir(), "移行対象がフォルダーではありません");
            Ok(DirectoryIdentity {
                volume: metadata.dev(),
                file: metadata.ino(),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
            };
            let directory = fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)?;
            ensure!(
                directory.metadata()?.is_dir(),
                "移行対象がフォルダーではありません"
            );
            let mut information = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
            if unsafe {
                GetFileInformationByHandle(directory.as_raw_handle() as _, information.as_mut_ptr())
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let information = unsafe { information.assume_init() };
            Ok(DirectoryIdentity {
                volume: u64::from(information.dwVolumeSerialNumber),
                file: (u64::from(information.nFileIndexHigh) << 32)
                    | u64::from(information.nFileIndexLow),
            })
        }
    }

    fn verify_identity(path: &Path, expected: &DirectoryIdentity) -> Result<()> {
        ensure!(
            &directory_identity(path)? == expected,
            "移行対象のフォルダーが置き換わっています。自動復旧を停止し、復旧情報を保持しました"
        );
        Ok(())
    }

    fn read_pending(c: &Connection) -> Result<Option<PendingMigration>> {
        setting_json(c, PENDING)
    }

    fn clear_pending(c: &Connection) -> Result<()> {
        delete_setting(c, PENDING)
    }

    pub(super) fn rename_no_replace(from: &Path, to: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            let from: Vec<_> = from.as_os_str().encode_wide().chain(Some(0)).collect();
            let to: Vec<_> = to.as_os_str().encode_wide().chain(Some(0)).collect();
            // 既存先の置換と別ボリュームへのコピーを許可せず、保存完了を待つ。
            if unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        #[cfg(unix)]
        {
            use std::{ffi::CString, os::unix::ffi::OsStrExt};
            let from = CString::new(from.as_os_str().as_bytes())?;
            let to = CString::new(to.as_os_str().as_bytes())?;
            #[cfg(target_os = "linux")]
            let result = unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    from.as_ptr(),
                    libc::AT_FDCWD,
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            #[cfg(target_os = "macos")]
            let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            compile_error!(
                "Atomic migration requires a no-replace rename implementation for this OS"
            );
            if result != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(())
    }
}

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use saphyr::LoadableYamlNode;
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

const CONTENT_LIMIT: u64 = 2 * 1024 * 1024;
const FILE_LIMIT: u64 = 1024 * 1024;
/// 所有記録（manifest・pending・staged・last-completed・links）の上限。
/// 入口の件数に比例して本文の上限を超えるため分ける。書込み側も同じ値で拒否する。
const RECORD_LIMIT: u64 = 64 * 1024 * 1024;
const SOURCE_DISPLAY_NAME_PREFIX: &str = "source_display_name:";
/// フォルダー自体を開けなかったソースの印（`source_unavailable:<alias>`）。走査と入口同期が付け、
/// 走査（と管理から外す操作）だけが消す。操作ロック内でだけ書き、画面の描画では読むだけにする（描画のたびに
/// 切断中のドライブを調べて固まるのを避ける）。
const SOURCE_UNAVAILABLE_PREFIX: &str = "source_unavailable:";
/// 「MCP検索だけで使う」の設定キー（値は `1`）。
const SEARCH_ONLY_KEY: &str = "search_only";

struct WriteGuard<'a> {
    _file: fs::File,
    _mutex: MutexGuard<'a, ()>,
}

fn lock_writer_file(path: &Path) -> Result<fs::File> {
    reject_links(path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "Writer lock must be a regular file"
    );
    file.lock()
        .context("Cannot acquire library operation lock")?;
    Ok(file)
}

/// 起動時に記録する利用者ホームの設定キー（値はJSONの絶対パス）。
const USER_HOME: &str = "user_home";
/// フォルダーが最後に管理を外れた順番の設定キー（`source_last_active:<alias>`、値は単調に増える整数）。
const SOURCE_LAST_ACTIVE_PREFIX: &str = "source_last_active:";
/// 起動時に記録するDevinの設定フォルダーの設定キー（値はJSONの絶対パス）。
const DEVIN_CONFIG_DIR: &str = "devin_config_dir";

/// ホームから導出するDevinの設定フォルダーの既定値。
///
/// Devin CLIの探索先はWindowsが `%APPDATA%\devin\skills`、macOS・Linuxが
/// `~/.config/devin/skills`。ここでは環境変数を読まず、Windowsは既定の
/// `%USERPROFILE%\AppData\Roaming` を仮定する（実際の `%APPDATA%` は起動時に
/// `Library::open_for_user_with_devin` で渡す）。`XDG_CONFIG_HOME` はDevin CLIが
/// 尊重するか未確認のため使わない。
pub fn default_devin_config_dir(home: &Path) -> PathBuf {
    if cfg!(windows) {
        home.join("AppData").join("Roaming").join("devin")
    } else {
        home.join(".config").join("devin")
    }
}

#[derive(Clone)]
pub struct Library {
    /// 同期が戻ったフォルダーを走査したとき、監視を張り直させる通知。
    pub(crate) rescan: std::sync::Arc<tokio::sync::Notify>,
    db: PathBuf,
    writer: Arc<Mutex<()>>,
}

impl Library {
    /// データフォルダー（SQLiteファイルの置き場）。Library本体とは別に保存する
    /// 小さな設定ファイル（アプリの自動更新設定など）の置き場所として使う。
    pub fn data_dir(&self) -> &Path {
        self.db.parent().unwrap_or(&self.db)
    }
    /// データフォルダー。データベースの場所が不正なら失敗する（`data_dir` と違い代替しない）。
    fn data_parent(&self) -> Result<&Path> {
        self.db.parent().context("Invalid database location")
    }
    /// 候補が見つからないときの既定の管理フォルダー（データフォルダーの隣の `<名前>-skills`）。
    fn fallback_directory(&self) -> Result<PathBuf> {
        let data = self.data_parent()?;
        Ok(data.with_file_name(format!(
            "{}-skills",
            data.file_name()
                .context("Invalid database location")?
                .to_string_lossy()
        )))
    }
    pub fn open(data_dir: &Path) -> Result<Self> {
        Self::open_inner(data_dir, None)
    }
    /// 利用者のホームを記録して開く。Devinの設定フォルダーはホームから既定値を導出する
    /// （`default_devin_config_dir`）。環境変数を読まないため、テストは隔離したホームだけで完結する。
    pub fn open_for_user(data_dir: &Path, home: &Path, codex_home: Option<&Path>) -> Result<Self> {
        Self::open_for_user_with_devin(data_dir, home, codex_home, &default_devin_config_dir(home))
    }
    /// `open_for_user` に、起動時に環境変数（Windowsの `%APPDATA%`）から求めた
    /// Devinの設定フォルダーを加えて開く。同期処理は記録済みの値だけを使う。
    pub fn open_for_user_with_devin(
        data_dir: &Path,
        home: &Path,
        codex_home: Option<&Path>,
        devin_config: &Path,
    ) -> Result<Self> {
        Self::open_inner(data_dir, Some((home, codex_home, devin_config)))
    }
    /// 起動ごとに今回のDevinの設定フォルダーだけを保持する（`native_skill_roots` と同じ扱い）。
    fn record_devin_config(&self, dir: &Path) -> Result<()> {
        ensure!(dir.is_absolute(), "Devin config folder must be absolute");
        // 一時的なvolume不在でも既知のパスを保持し、管理画面を開く。
        let dir = migration::normalize_path(dir).unwrap_or_else(|_| dir.to_owned());
        put(
            &self.connection()?,
            DEVIN_CONFIG_DIR,
            &serde_json::to_string(&dir)?,
        )
    }
    fn open_inner(
        data_dir: &Path,
        native_context: Option<(&Path, Option<&Path>, &Path)>,
    ) -> Result<Self> {
        reject_links(data_dir)?;
        let mut directory = fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(data_dir)?;
        let db = data_dir.canonicalize()?.join("library.sqlite3");
        // 別Library・別プロセスの移行が終わるまで起動時復旧も待機する。
        let _operation = lock_writer_file(&db.with_file_name("library.write.lock"))?;
        reject_links(&db)?;
        // SQLite が初めて開く前から履歴と索引のファイルを非公開で作成する。
        if !db.exists() {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&db) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        let library = Self {
            db,
            writer: Arc::new(Mutex::new(())),
            rescan: Default::default(),
        };
        library.connection()?.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS sources(alias TEXT PRIMARY KEY,path TEXT NOT NULL,active INTEGER NOT NULL DEFAULT 1);
            CREATE TABLE IF NOT EXISTS skills(id TEXT PRIMARY KEY,source TEXT NOT NULL,relative_path TEXT NOT NULL,name TEXT NOT NULL DEFAULT '',description TEXT NOT NULL DEFAULT '',content TEXT NOT NULL DEFAULT '',revision TEXT NOT NULL DEFAULT '',tags TEXT NOT NULL DEFAULT '[]',category TEXT NOT NULL DEFAULT '',published INTEGER NOT NULL DEFAULT 0,error TEXT,missing INTEGER NOT NULL DEFAULT 0,updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,ignored TEXT);
            CREATE TABLE IF NOT EXISTS history(id INTEGER PRIMARY KEY,skill_id TEXT NOT NULL,content TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,reason TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            CREATE VIRTUAL TABLE IF NOT EXISTS skill_fts USING fts5(id UNINDEXED,name,description,content,tags,category,tokenize='trigram');")?;
        library.add_ignored_column()?;
        if let Some((home, codex_home, devin_config)) = native_context {
            library.record_native_roots(home, codex_home)?;
            library.record_devin_config(devin_config)?;
        }
        library.recover_pending_migration()?;
        library.refresh_repository_cache(&library.connection()?)?;
        Ok(library)
    }
    /// 旧スキーマのDBへ `ignored` 列を足し、既にある同名の重複を一度だけ整理する。
    fn add_ignored_column(&self) -> Result<()> {
        let c = self.connection()?;
        let has: bool = c.query_row(
            "SELECT count(*)>0 FROM pragma_table_info('skills') WHERE name='ignored'",
            [],
            |r| r.get(0),
        )?;
        if has {
            return Ok(());
        }
        let tx = c.unchecked_transaction()?;
        tx.execute("ALTER TABLE skills ADD COLUMN ignored TEXT", [])?;
        let sources: Vec<String> = tx
            .prepare("SELECT DISTINCT source FROM skills")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for source in sources {
            Self::resolve_duplicates(&tx, &source)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// 同じ取得元で frontmatter の name が同じ有効な行が複数あるとき、階層の浅い1件だけを残す。
    ///
    /// 順序は (相対パスの部品数, 小文字化した相対パス, 相対パス, ID)。公開状態は使わない。
    /// 不採用の行は削除せず `missing=1, ignored='duplicate'` にし、ID・公開状態・タグ・履歴を保つ。
    /// 採用側が消えれば次の呼び出しで昇格する。エラー行と本当に不在の行（`ignored` なしの
    /// `missing=1`）は判定に参加しない。
    ///
    /// 部分走査で読めなかった範囲の行は、`name` を残したままエラーだけが付く（読めたファイルの
    /// エラー行は `name` が空になる）。この行を持つ名前のグループは前回の採用状態を凍結する。
    /// 候補に含め、前回採用されていた行がある間は、その行を採用のまま保ち、他を不採用にする
    /// （読めない浅い側のせいで深い側を昇格させない）。次の走査でエラーが外れれば通常の順序に戻る。
    fn resolve_duplicates(c: &Connection, source: &str) -> Result<()> {
        // (id, 相対パス, 前回不採用, 読めなかった範囲の行)
        type Candidate = (String, String, bool, bool);
        let mut groups: HashMap<String, Vec<Candidate>> = HashMap::new();
        let mut statement = c.prepare_cached("SELECT id,relative_path,name,ignored IS NOT NULL,error IS NOT NULL FROM skills WHERE source=?1 AND name<>'' AND (missing=0 OR ignored IS NOT NULL)")?;
        for row in statement.query_map([source], |r| {
            Ok((
                r.get::<_, String>(2)?,
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(3)?,
                r.get::<_, bool>(4)?,
            ))
        })? {
            let (name, id, relative, ignored, error) = row?;
            groups
                .entry(name)
                .or_default()
                .push((id, relative, ignored, error));
        }
        drop(statement);
        let key = |c: &&Candidate| {
            (
                c.1.split('/').count(),
                c.1.to_lowercase(),
                c.1.clone(),
                c.0.clone(),
            )
        };
        for rows in groups.into_values() {
            let winner = rows
                .iter()
                .filter(|r| r.3 && !r.2)
                .min_by_key(key)
                .or_else(|| rows.iter().filter(|r| !r.3).min_by_key(key))
                .map(|r| r.0.clone());
            let Some(winner) = winner else { continue };
            for (id, ..) in &rows {
                if *id == winner {
                    c.prepare_cached("UPDATE skills SET missing=0,ignored=NULL WHERE id=?1 AND (missing<>0 OR ignored IS NOT NULL)")?
                        .execute([id])?;
                } else {
                    c.prepare_cached("UPDATE skills SET missing=1,ignored='duplicate' WHERE id=?1 AND ignored IS NULL")?
                        .execute([id])?;
                }
            }
        }
        Ok(())
    }
    fn write_guard(&self) -> Result<WriteGuard<'_>> {
        let mutex = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("Writer lock poisoned"))?;
        let file = lock_writer_file(&self.db.with_file_name("library.write.lock"))?;
        Ok(WriteGuard {
            _file: file,
            _mutex: mutex,
        })
    }
    fn connection(&self) -> Result<Connection> {
        reject_links(&self.db)?;
        let c = Connection::open(&self.db)?;
        c.busy_timeout(Duration::from_secs(10))?;
        Ok(c)
    }
    fn directory_on(c: &Connection) -> Result<DirectorySettings> {
        // 未設定なら既定値、JSON不正ならErr（従来どおり）。
        Ok(setting_json(c, "directory")?.unwrap_or_default())
    }
    fn save_directory(c: &Connection, settings: &DirectorySettings) -> Result<()> {
        put(c, "directory", &serde_json::to_string(settings)?)
    }
    fn directory_owns_source(c: &Connection, alias: &str) -> Result<bool> {
        Ok(setting(c, &format!("directory_owned:{alias}"))?.is_some_and(|value| value == "1"))
    }
    fn set_source_ownership(c: &Connection, alias: &str, owned: bool) -> Result<()> {
        put(
            c,
            &format!("directory_owned:{alias}"),
            if owned { "1" } else { "0" },
        )
    }
    fn deactivate_directory_source(c: &Connection, alias: &str) -> Result<()> {
        if Self::directory_owns_source(c, alias)? {
            Self::deactivate_source(c, alias)?;
        }
        Ok(())
    }
    /// フォルダーを管理から外し、外した順番を記録する。
    fn deactivate_source(c: &Connection, alias: &str) -> Result<()> {
        let changed = c.execute(
            "UPDATE sources SET active=0 WHERE alias=?1 AND active=1",
            [alias],
        )?;
        if changed > 0 {
            let last: i64 = c.query_row(
                "SELECT coalesce(max(CAST(value AS INTEGER)),0) FROM settings WHERE substr(key,1,length(?1))=?1",
                [SOURCE_LAST_ACTIVE_PREFIX],
                |r| r.get(0),
            )?;
            put(
                c,
                &format!("{SOURCE_LAST_ACTIVE_PREFIX}{alias}"),
                &(last + 1).to_string(),
            )?;
        }
        Ok(())
    }
    /// 同じフォルダーを指す解除済みの行が複数あるとき、最も新しく管理していた行を選ぶ。
    /// 順番の記録がある行を優先し、どれにもなければ先頭（識別子順）を選ぶ。
    fn latest_source(c: &Connection, aliases: &[&str]) -> Result<Option<String>> {
        let mut latest: Option<(&str, Option<i64>)> = None;
        for alias in aliases {
            let order = setting(c, &format!("{SOURCE_LAST_ACTIVE_PREFIX}{alias}"))?
                .and_then(|value| value.parse::<i64>().ok());
            if latest.is_none_or(|(_, best)| order > best) {
                latest = Some((alias, order));
            }
        }
        Ok(latest.map(|(alias, _)| alias.to_owned()))
    }
    pub fn directory_settings(&self) -> Result<DirectorySettings> {
        Self::directory_on(&self.connection()?)
    }
    pub fn initialize_directory(&self, home: &Path, codex_home: Option<&Path>) -> Result<()> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        self.record_native_roots(home, codex_home)?;
        let mut candidates = vec![home.join(".agents/skills")];
        if let Some(path) = codex_home {
            candidates.push(path.join("skills"));
        }
        candidates.push(home.join(".codex/skills"));
        let fallback = self.fallback_directory()?;
        let (candidate, inconclusive) = self.detect_directory_candidate(candidates);
        let has_candidate = candidate.is_some();
        let detected = candidate.unwrap_or(fallback);
        let mut c = self.connection()?;
        let tx = c.transaction()?;
        let mut settings = Self::directory_on(&tx)?;
        let persisted_auto = settings.mode == "auto";
        let persisted = !settings.mode.is_empty();
        settings.detected_path = if inconclusive {
            String::new()
        } else {
            detected.to_string_lossy().into_owned()
        };
        if settings.mode.is_empty() {
            // 既存登録があるライブラリへ、推測したルートを追加しない。
            if let Some(source) = Self::source_rows_on(&tx)?.into_iter().next() {
                settings.mode = "custom".into();
                settings.custom_path = source.path.clone();
                settings.path = source.path;
                settings.source_alias = source.alias;
            } else if tx.query_row("SELECT EXISTS(SELECT 1 FROM sources)", [], |r| {
                r.get::<_, bool>(0)
            })? {
                // 旧版で解除済みの登録を、新規ライブラリとして復活させない。
                settings.mode = "disabled".into();
            } else {
                settings.mode = "auto".into();
            }
        }
        if inconclusive && settings.mode == "auto" {
            Self::save_directory(&tx, &settings)?;
            self.scan_on(&tx)?;
            rebuild_fts(&tx)?;
            tx.commit()?;
            return Ok(());
        }
        // 保存済みルートが一時的に不在でも、管理画面から設定を変更できるよう起動する。
        // 索引と公開判定には通常の走査失敗・消失処理を使い、履歴は保持する。
        if !settings.source_alias.is_empty()
            && (settings.mode != "auto" || !has_candidate)
            && (reject_links(Path::new(&settings.path)).is_err()
                || fs::read_dir(&settings.path).is_err())
        {
            Self::save_directory(&tx, &settings)?;
            self.scan_on(&tx)?;
            rebuild_fts(&tx)?;
            tx.commit()?;
            return Ok(());
        }
        if settings.mode == "auto" {
            reject_links(&detected)?;
            fs::create_dir_all(&detected)?;
        }
        let mode = settings.mode.clone();
        let path = settings.custom_path.clone();
        let previous_settings = settings.clone();
        // 保存済みの手動指定で起動を続けられる失敗。DBの失敗と、走査が自分の書込みを
        // 検出し続けるデータフォルダーとの重なりは除く。
        let recoverable = |error: &anyhow::Error| {
            !error.is::<rusqlite::Error>()
                && !matches!(error.downcast_ref(), Some(FolderError::OverlapsData))
        };
        tx.execute_batch("SAVEPOINT directory_selection")?;
        match self.set_directory_on(&tx, settings, &mode, &path) {
            Ok(_) => tx.execute_batch("RELEASE directory_selection")?,
            Err(error) if persisted_auto || (persisted && recoverable(&error)) => {
                // 起動時の再選択が手動ソースと重なる場合も、既存設定で管理画面を開く。
                tx.execute_batch("ROLLBACK TO directory_selection; RELEASE directory_selection")?;
                Self::save_directory(&tx, &previous_settings)?;
                self.scan_on(&tx)?;
                eprintln!(
                    "{}",
                    crate::locale::format(
                        "既定フォルダーを利用できないため、以前の設定を維持しました: {error}",
                        &[("error", &error.to_string())]
                    )
                );
            }
            Err(error) => return Err(error),
        }
        // 起動時は索引を全体から作り直す。
        rebuild_fts(&tx)?;
        tx.commit()?;
        Ok(())
    }
    /// 既定の探索先から、原本のあるフォルダーを先頭から1つ選ぶ。戻り値の2番目は、
    /// 判定を確定できなかった（読み取り失敗など）ことを表す。
    fn detect_directory_candidate(&self, candidates: Vec<PathBuf>) -> (Option<PathBuf>, bool) {
        let (owned_codex, mut inconclusive, _) = self.owned_codex_markers();
        let excluded = owned_codex.iter().map(|p| path_key(p)).collect();
        let mut candidate = None;
        for p in candidates {
            if inconclusive {
                break;
            }
            if !p.is_dir() || reject_links(&p).is_err() || fs::read_dir(&p).is_err() {
                continue;
            }
            let Ok(root) = p.canonicalize() else {
                continue;
            };
            let mut present = false;
            for marker in owned_codex
                .iter()
                .filter(|owned| migration::path_is_within(owned, &root))
            {
                if reject_links(marker).is_err() {
                    inconclusive = true;
                    break;
                }
                match fs::symlink_metadata(marker) {
                    Ok(meta) => present |= meta.is_file(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {
                        inconclusive = true;
                        break;
                    }
                }
            }
            if inconclusive {
                break;
            }
            if !present {
                candidate = Some(p);
                break;
            }
            // 生成で作られた探索先は、入口以外に原本がある場合だけ候補にする。
            let mut found = Vec::new();
            let mut blocked = Vec::new();
            let result = discover(
                &root,
                &mut found,
                &mut blocked,
                &excluded,
                &Default::default(),
                true,
            );
            if !found.is_empty() {
                candidate = Some(p);
                break;
            }
            if result.is_err() {
                inconclusive = true;
                break;
            }
        }
        (candidate, inconclusive)
    }
    pub fn set_directory(&self, mode: &str, path: &str) -> Result<ScanReport> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let mut c = self.connection()?;
        let tx = c.transaction()?;
        let settings = Self::directory_on(&tx)?;
        let report = self.set_directory_on(&tx, settings, mode, path)?;
        tx.commit()?;
        Ok(report)
    }
    fn set_directory_on(
        &self,
        c: &Connection,
        mut settings: DirectorySettings,
        mode: &str,
        path: &str,
    ) -> Result<ScanReport> {
        ensure!(
            matches!(mode, "auto" | "custom" | "disabled"),
            "Invalid directory mode"
        );
        if mode == "disabled" {
            Self::deactivate_directory_source(c, &settings.source_alias)?;
            settings.mode = mode.into();
            settings.path.clear();
            settings.source_alias.clear();
            Self::save_directory(c, &settings)?;
            return self.scan_on(c);
        }
        let selected = if mode == "auto" {
            settings.detected_path.as_str()
        } else {
            path
        };
        let selected = Path::new(selected);
        ensure!(selected.is_absolute(), "Directory must be absolute");
        reject_links(selected)?;
        let fallback = self.fallback_directory()?;
        if mode == "auto" && selected == fallback && !selected.exists() {
            fs::create_dir_all(selected)?;
        }
        let root = selected
            .canonicalize()
            .context("Source directory does not exist")?;
        ensure!(root.is_dir(), "Source must be a directory");
        fs::read_dir(&root).context("Cannot read source directory")?;
        let root_text = root.to_str().context("Source path must be valid UTF-8")?;
        let data = self.data_parent()?;
        if root.starts_with(data) || data.starts_with(&root) {
            return Err(FolderError::OverlapsData.into());
        }
        let mut statement = c.prepare("SELECT alias,path,active FROM sources ORDER BY alias")?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let owns_current = Self::directory_owns_source(c, &settings.source_alias)?;
        let mut same = Vec::new();
        for (old_alias, old_path, active) in &rows {
            let old_root = Path::new(old_path)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(old_path));
            if old_root == root {
                same.push((old_alias.as_str(), *active));
            } else if *active && (*old_alias != settings.source_alias || !owns_current) {
                ensure!(
                    !root.starts_with(&old_root) && !old_root.starts_with(&root),
                    "Source directories overlap"
                );
            }
        }
        // 別名で再登録した手動ソースを優先し、同じルートを二重に有効化しない。
        // 有効な行がなければ現在の既定フォルダーの行、それもなければ最も新しく管理していた行。
        let preferred = same
            .iter()
            .find(|(_, active)| *active)
            .or_else(|| same.iter().find(|(a, _)| *a == settings.source_alias));
        let alias = match preferred {
            Some((alias, _)) => Some((*alias).to_owned()),
            None => Self::latest_source(c, &same.iter().map(|(a, _)| *a).collect::<Vec<_>>())?,
        };
        let new_alias = alias.is_none();
        let alias = alias.unwrap_or_else(|| {
            let mut alias = "default".to_owned();
            let mut n = 2;
            while rows.iter().any(|r| r.0 == alias) {
                alias = format!("default-{n}");
                n += 1;
            }
            alias
        });
        Self::deactivate_directory_source(c, &settings.source_alias)?;
        // 旧行の一致はリンクを辿った正規化で判定するため、旧位置が移動後のリンクとして残る場合も
        // 同じ識別子を再利用する。その場合も保存パスは現在の参照先へ更新し、走査が旧位置のリンクで
        // 失敗し続けないようにする（`register_source` の再登録と同じ更新対象）。
        c.execute("INSERT INTO sources(alias,path,active) VALUES(?1,?2,1) ON CONFLICT(alias) DO UPDATE SET active=1,path=excluded.path", params![alias,root_text])?;
        if new_alias {
            Self::set_source_ownership(c, &alias, true)?;
        }
        settings.mode = mode.into();
        settings.path = root_text.into();
        settings.source_alias = alias;
        if mode == "custom" {
            settings.custom_path = root_text.into();
        }
        Self::save_directory(c, &settings)?;
        self.scan_on(c)
    }
    pub fn sources(&self) -> Result<Vec<Source>> {
        let c = self.connection()?;
        Self::sources_on(&c)
    }
    /// 専用フォルダー判定（native項目）を含めない一覧。aliasやpathだけを使う内部呼出し向け。
    pub(crate) fn source_rows(&self) -> Result<Vec<Source>> {
        let c = self.connection()?;
        Self::source_rows_on(&c)
    }
    fn sources_on(c: &Connection) -> Result<Vec<Source>> {
        let mut sources = Self::source_rows_on(c)?;
        for source in &mut sources {
            match Self::is_native_root(c, Path::new(&source.path)) {
                Ok(native) => source.native_discovery = native,
                Err(_) => {
                    // オフラインvolumeなどの判定不能を、専用フォルダーの保証にしない。
                    source.native_discovery = true;
                    source.native_discovery_unknown = true;
                }
            }
        }
        Ok(sources)
    }
    fn source_rows_on(c: &Connection) -> Result<Vec<Source>> {
        // 表示名も同じ一覧クエリで取り、取得元ごとにsettingsを読み直さない。
        let mut statement = c.prepare(
            "SELECT s.alias,s.path,coalesce(k.skill_count,0),coalesce(k.error_count,0),
                    coalesce(d.value,s.alias),u.value IS NOT NULL
             FROM sources s
             LEFT JOIN (
                 SELECT source,sum(CASE WHEN missing=0 THEN 1 ELSE 0 END) AS skill_count,
                        sum(CASE WHEN error IS NOT NULL OR missing=1 THEN 1 ELSE 0 END) AS error_count
                 FROM skills WHERE ignored IS NULL GROUP BY source
             ) k ON k.source=s.alias
             LEFT JOIN settings d ON d.key=(?1 || s.alias)
             LEFT JOIN settings u ON u.key=(?2 || s.alias)
             WHERE s.active=1 ORDER BY s.alias",
        )?;
        let sources = statement
            .query_map(
                [SOURCE_DISPLAY_NAME_PREFIX, SOURCE_UNAVAILABLE_PREFIX],
                |r| {
                    Ok(Source {
                        alias: r.get(0)?,
                        display_name: r.get(4)?,
                        path: r.get(1)?,
                        skill_count: r.get::<_, i64>(2)? as usize,
                        error_count: r.get::<_, i64>(3)? as usize,
                        native_discovery: false,
                        native_discovery_unknown: false,
                        unavailable: r.get(5)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(sources)
    }
    /// 読み取れないフォルダーの印を、値が変わるときだけ書く（変化のない同期・走査でDBを更新しない）。
    /// 走査が開けたかどうかを記録する。入口同期は開けなかったときに印を付けるだけで、消さない。
    /// 戻り値は、付いていた印を外したかどうか。
    fn record_source_availability(c: &Connection, alias: &str, unavailable: bool) -> Result<bool> {
        let key = format!("{SOURCE_UNAVAILABLE_PREFIX}{alias}");
        let marked = setting(c, &key)?.is_some();
        match (unavailable, marked) {
            (true, false) => put(c, &key, "1")?,
            (false, true) => {
                delete_setting(c, &key)?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
    fn source_display_name_on(c: &Connection, alias: &str) -> Result<String> {
        Ok(setting(c, &format!("{SOURCE_DISPLAY_NAME_PREFIX}{alias}"))?
            .unwrap_or_else(|| alias.to_owned()))
    }

    pub fn source_label(&self, alias: &str) -> Result<String> {
        let c = self.connection()?;
        let display_name = Self::source_display_name_on(&c, alias)?;
        Ok(Source::format_label(alias, &display_name))
    }

    pub fn set_source_display_name(&self, alias: &str, name: &str) -> Result<()> {
        let name = name.trim();
        ensure!(
            !name.chars().any(char::is_control) && name.chars().count() <= 100,
            "表示名は制御文字を含まない100文字以内で入力してください。"
        );
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let mut c = self.connection()?;
        let tx = c.transaction()?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sources WHERE alias=?1 AND active=1)",
                [alias],
                |r| r.get::<_, bool>(0),
            )?,
            "Source not found"
        );
        let key = format!("{SOURCE_DISPLAY_NAME_PREFIX}{alias}");
        if name.is_empty() || name == alias {
            delete_setting(&tx, &key)?;
        } else {
            put(&tx, &key, name)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// 識別子を明示してフォルダーを登録する（旧来のAPI。テスト・互換用）。
    ///
    /// 識別子は既存の行（解除済みを含む）と同じフォルダーを指す場合だけ再利用できる。
    /// 解除済みの行も履歴とスキルIDを保持するため、別フォルダーへ付け替えない。
    pub fn add_source(&self, alias: &str, path: &Path) -> Result<ScanReport> {
        ensure!(valid_source_alias(alias), "Invalid source alias");
        self.register_source(Some(alias), path)
            .map(|(_, report)| report)
    }

    /// 利用者が選んだフォルダーを登録し、割り当てた識別子と走査結果を返す。
    ///
    /// 識別子は利用者に入力させず、フォルダー名から自動で作る。以前に管理から外した
    /// 同じフォルダーがあれば、その識別子を再利用して履歴・設定・スキルIDを引き継ぐ。
    /// 別PCや再インストール後に、解除済みの登録や既定フォルダー（`default`）と
    /// 名前が衝突して登録できない問題を避けるための入口。
    pub fn add_folder(&self, path: &Path) -> Result<(String, ScanReport)> {
        self.register_source(None, path)
    }

    /// 登録・場所の変更が共通で行う、フォルダー自体の検査（絶対パス・リンク拒否・存在・
    /// ディレクトリ・UTF-8・データフォルダーとの重なり）。正規化したパスとその文字列を返す。
    /// 別の管理中フォルダーとの重複・親子関係は、行の読み込みと同じ接続で各操作が検査する。
    fn checked_source_root(&self, path: &Path) -> Result<(PathBuf, String)> {
        ensure!(path.is_absolute(), "Directory must be absolute");
        reject_links(path)?;
        let root = path
            .canonicalize()
            .context("Source directory does not exist")?;
        ensure!(root.is_dir(), "Source must be a directory");
        let root_text = root
            .to_str()
            .context("Source path must be valid UTF-8")?
            .to_owned();
        let data = self.data_parent()?;
        if root.starts_with(data) || data.starts_with(&root) {
            return Err(FolderError::OverlapsData.into());
        }
        Ok((root, root_text))
    }

    fn register_source(
        &self,
        requested: Option<&str>,
        path: &Path,
    ) -> Result<(String, ScanReport)> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let (root, root_text) = self.checked_source_root(path)?;
        let mut c = self.connection()?;
        let tx = c.transaction()?;
        let rows = {
            let mut stmt = tx.prepare("SELECT alias,path,active FROM sources ORDER BY alias")?;
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let root_key = path_key(&root);
        let mut inactive_same = Vec::new();
        for (old_alias, old_path, active) in &rows {
            let old_root = canonical_stored(old_path);
            let conflict = source_conflict(&root, &root_key, &old_root);
            let same = matches!(conflict, Some(SourceConflict::Same));
            let explicit = requested.is_some_and(|alias| alias == old_alias);
            if explicit {
                ensure!(same, "Alias already belongs to another directory");
            }
            if same {
                if *active && !explicit {
                    return Err(FolderError::AlreadyRegistered {
                        name: Self::source_display_name_on(&tx, old_alias)?,
                    }
                    .into());
                }
                // 解除済みの同じフォルダーは、明示指定がなければ識別子を引き継ぐ。
                // 明示指定と同じ登録の再追加は、従来どおり再走査だけを行う。
                if !*active {
                    inactive_same.push(old_alias.as_str());
                }
            } else if *active && conflict.is_some() {
                return Err(FolderError::Overlaps {
                    name: Self::source_display_name_on(&tx, old_alias)?,
                    path: old_root.to_string_lossy().into_owned(),
                }
                .into());
            }
        }
        let reuse = match requested {
            None => Self::latest_source(&tx, &inactive_same)?,
            Some(_) => None,
        };
        let created = reuse.is_none() && requested.is_none();
        let alias = match (requested, reuse) {
            (Some(alias), _) => alias.to_owned(),
            (None, Some(alias)) => alias,
            (None, None) => {
                let base = folder_alias_base(&root);
                let taken = |candidate: &str| rows.iter().any(|row| row.0 == candidate);
                let mut alias = base.clone();
                let mut n = 2;
                while taken(&alias) {
                    alias = format!("{base}-{n}");
                    n += 1;
                }
                alias
            }
        };
        tx.execute(
            "INSERT INTO sources(alias,path,active) VALUES(?1,?2,1)
             ON CONFLICT(alias) DO UPDATE SET active=1,path=excluded.path",
            params![alias, root_text],
        )?;
        Self::set_source_ownership(&tx, &alias, false)?;
        if created {
            // 自動採番した識別子の代わりに、フォルダー名をそのまま表示名にする。
            let name = root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| root_text.clone());
            let name: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
            if !name.is_empty() && name != alias {
                put(&tx, &format!("{SOURCE_DISPLAY_NAME_PREFIX}{alias}"), &name)?;
            }
        }
        let report = self.scan_on(&tx)?;
        tx.commit()?;
        Ok((alias, report))
    }
    /// 管理中のフォルダーの登録の場所だけを、新しい場所へ付け替える。ファイルは移動しない。
    ///
    /// 利用者がフォルダーを別の場所へ移した後に、識別子を保ったまま登録を追従させる。
    /// 識別子・公開状態・使い方・履歴・表示名はそのまま引き継ぎ、相対パスが同じスキルは
    /// 同じIDのまま再走査で見つかる。検査は登録と同じ（`checked_source_root`）に加え、
    /// 変更先が別の有効なフォルダーと同じ・親子関係なら拒否する（先に管理から外す）。
    /// 既定フォルダーなら、既定フォルダーの設定も手動指定の新しい場所へ揃える。
    pub fn relocate_source(&self, alias: &str, path: &Path) -> Result<ScanReport> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let (root, root_text) = self.checked_source_root(path)?;
        let mut c = self.connection()?;
        let tx = c.transaction()?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sources WHERE alias=?1 AND active=1)",
                [alias],
                |r| r.get::<_, bool>(0),
            )?,
            "Source not found"
        );
        let rows = {
            let mut stmt =
                tx.prepare("SELECT alias,path FROM sources WHERE active=1 AND alias<>?1")?;
            stmt.query_map([alias], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let root_key = path_key(&root);
        // 登録と同じ判定（`source_conflict`）を、自分自身の旧行を除いた有効な行へ適用する。
        for (other, stored) in rows {
            let other_root = canonical_stored(&stored);
            let Some(conflict) = source_conflict(&root, &root_key, &other_root) else {
                continue;
            };
            let name = Self::source_display_name_on(&tx, &other)?;
            return Err(match conflict {
                SourceConflict::Same => FolderError::RelocationTargetManaged { name },
                SourceConflict::Overlap => FolderError::Overlaps {
                    name,
                    path: other_root.to_string_lossy().into_owned(),
                },
            }
            .into());
        }
        tx.execute(
            "UPDATE sources SET path=?2 WHERE alias=?1 AND active=1",
            params![alias, root_text],
        )?;
        let mut settings = Self::directory_on(&tx)?;
        if settings.source_alias == alias {
            // 既定フォルダーの設定が古い場所を指したままにならないよう、手動指定として揃える。
            settings.mode = "custom".into();
            settings.path = root_text.clone();
            settings.custom_path = root_text;
            Self::save_directory(&tx, &settings)?;
        }
        let report = self.scan_on(&tx)?;
        tx.commit()?;
        Ok(report)
    }
    pub fn remove_source(&self, alias: &str) -> Result<()> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let mut c = self.connection()?;
        let tx = c.transaction()?;
        Self::deactivate_source(&tx, alias)?;
        delete_setting(&tx, &format!("{SOURCE_UNAVAILABLE_PREFIX}{alias}"))?;
        let mut settings = Self::directory_on(&tx)?;
        if settings.source_alias == alias {
            settings.mode = "disabled".into();
            settings.path.clear();
            settings.source_alias.clear();
            Self::save_directory(&tx, &settings)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// 手動の再スキャン。索引は全体を作り直す。
    pub fn scan(&self) -> Result<ScanReport> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        let report = self.scan_rows(&tx)?;
        rebuild_fts(&tx)?;
        tx.commit()?;
        Ok(report)
    }
    /// ファイル監視の走査。索引は変わった行だけを更新する。
    pub(crate) fn scan_changes(&self) -> Result<ScanReport> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        self.scan_locked(&self.connection()?)
    }
    /// 不在の印が付いたフォルダーが開けるようになっていれば、入口を出力する前に走査して
    /// 行と印を戻し、監視を張り直させる。
    fn rescan_returned_sources(&self, c: &Connection) -> Result<()> {
        let marked: Vec<String> = c
            .prepare_cached("SELECT s.path FROM sources s JOIN settings u ON u.key=(?1 || s.alias) WHERE s.active=1")?
            .query_map([SOURCE_UNAVAILABLE_PREFIX], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let returned = marked.iter().any(|path| {
            let path = Path::new(path);
            reject_links(path).is_ok() && fs::read_dir(path).is_ok()
        });
        if returned {
            self.scan_locked(c)?;
            self.rescan.notify_one();
        }
        Ok(())
    }
    fn scan_locked(&self, c: &Connection) -> Result<ScanReport> {
        let tx = c.unchecked_transaction()?;
        let report = self.scan_on(&tx)?;
        tx.commit()?;
        Ok(report)
    }
    fn scan_on(&self, tx: &Connection) -> Result<ScanReport> {
        let before = index_snapshot(tx)?;
        let report = self.scan_rows(tx)?;
        update_fts(tx, &before)?;
        Ok(report)
    }
    /// 走査して行を更新する。検索索引は呼び出し側が更新する。
    fn scan_rows(&self, tx: &Connection) -> Result<ScanReport> {
        self.refresh_repository_cache(tx)?;
        let sources = Self::source_rows_on(tx)?;
        let (owned_codex, uncertain, regions) = self.owned_codex_markers();
        let excluded = owned_codex.iter().map(|p| path_key(p)).collect();
        let regions = if uncertain {
            regions
        } else {
            Default::default()
        };
        let mut report = ScanReport::default();
        for source in sources {
            let root = PathBuf::from(&source.path);
            let mut found = Vec::new();
            let mut blocked = Vec::new();
            let mut walk = || {
                found.clear();
                blocked.clear();
                let result = reject_links(&root).and_then(|_| {
                    discover(&root, &mut found, &mut blocked, &excluded, &regions, false)
                });
                (result, blocked.clone())
            };
            let opens = || reject_links(&root).is_ok() && fs::read_dir(&root).is_ok();
            let (mut result, mut seen) = walk();
            // 走査が失敗したときだけ、フォルダー自体を開けないのか（移動・消失・切断）を確かめる。
            // 部分的な読み取り失敗（子フォルダーの権限など）は対象外にし、入口同期の停止条件
            // （`export_codex` の `read_dir`）と同じ基準で判定する。
            let mut unavailable = result.is_err() && !opens();
            // 開けるなら走査の途中で戻った可能性があるため、読めない範囲が前回と同じになるまで
            // 最大2回読み直す（権限不足が続くだけなら1回で終わる）。
            for _ in 0..2 {
                if result.is_ok() || unavailable {
                    break;
                }
                let (next, now) = walk();
                let settled = now == seen;
                (result, seen) = (next, now);
                unavailable = result.is_err() && !opens();
                if settled {
                    break;
                }
            }
            // 走査を始められなかった場合（ルートがリンクなど）は全体を読めない範囲にする。
            if result.is_err() && blocked.is_empty() {
                blocked.push(root.clone());
            }
            for region in &regions {
                if migration::overlaps(&root, region) {
                    let path = if migration::path_is_within(region, &root) {
                        region
                    } else {
                        &root
                    };
                    if !blocked.iter().any(|p| path_key(p) == path_key(path)) {
                        blocked.push(path.clone());
                    }
                }
            }
            // 部分読取失敗でも、既知の生成入口の旧索引を原本として残さない。
            // ループ内の固定SQLは prepare_cached で接続ごとに1回だけ準備する（実行順・トランザクションは不変）。
            for marker in &owned_codex {
                if let Ok(relative) = relative_key(&root, marker) {
                    tx.prepare_cached(&format!(
                        "UPDATE skills SET missing=1,ignored=NULL WHERE source=?1 AND relative_path=?2 COLLATE {}",
                        path_collation()
                    ))?
                    .execute(params![source.alias, relative])?;
                }
            }
            // 部分的な読取失敗では未走査の行を消失扱いにせず、読めた兄弟を反映する。
            let gone = !root.is_dir();
            unavailable |= gone;
            if (result.is_ok() && blocked.is_empty()) || gone {
                tx.execute(
                    "UPDATE skills SET missing=1,ignored=NULL WHERE source=?1",
                    [&source.alias],
                )?;
            }
            // 前回読めなかった範囲の行（名前を残したままエラーだけが付いた行）のエラーを外す。
            // 今回も読めない範囲にある行は、下で同じエラーを付け直す。
            tx.prepare_cached(
                "UPDATE skills SET error=NULL WHERE source=?1 AND name<>'' AND error IS NOT NULL",
            )?
            .execute([&source.alias])?;
            let mut upserted: HashSet<String> = HashSet::new();
            // 一部だけ読めなかった場合に凍結する範囲（相対パス。空はフォルダー全体）。
            let mut frozen = None;
            if !blocked.is_empty() {
                frozen = Some(
                    blocked
                        .iter()
                        .filter_map(|path| relative_key(&root, path).ok())
                        .collect::<Vec<_>>(),
                );
                report.errors += blocked.len();
                Self::mark_unreadable(tx, &source.alias, &root, blocked, &regions)?;
            }
            let (by_spelling, live) = Self::spelling_rows(tx, &source.alias, &root, &found)?;
            for path in found {
                let relative = match relative_key(&root, &path) {
                    Ok(relative) => relative,
                    Err(_) => {
                        report.errors += 1;
                        continue;
                    }
                };
                // IDは最初に登録したときの綴りのハッシュで、綴りだけが変わっても行の識別子として保たれる。
                let computed = skill_id(&source.alias, &relative);
                let id = by_spelling
                    .get(&relative.to_ascii_lowercase())
                    .and_then(|rows| choose_existing_id(rows, &live, &computed, &relative))
                    .unwrap_or(computed);
                let mut scanned = Self::read_scanned(&relative, &path);
                if scanned.3.is_some() {
                    // 本文を読む間に切れてすぐ戻った行を、エラーのまま残さない。
                    unavailable = unavailable || !opens();
                    if !unavailable {
                        scanned = Self::read_scanned(&relative, &path);
                    }
                }
                let (content, name, description, error) = scanned;
                if error.is_some() {
                    report.errors += 1;
                    // 本文を読む間に切れた場合も、行がエラーのまま印なしで残らないようにする。
                    unavailable = unavailable || !opens();
                }
                report.indexed += 1;
                // 発見したスキルごとに実行されるため、固定SQLは prepare_cached で再利用する。
                // 新規行だけ、読み取りエラーがなければ公開状態で登録する（published は ?8 が NULL のとき1）。
                // 既存行は ON CONFLICT の更新対象に published を含めず、利用者が選んだ公開状態を保つ。
                // 不在・読み取りエラー・不正なfrontmatterの行は、公開しない（MCP検索側も同じ条件で除外する）。
                tx.prepare_cached("INSERT INTO skills(id,source,relative_path,name,description,content,revision,error,missing,published) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,0,CASE WHEN ?8 IS NULL THEN 1 ELSE 0 END) ON CONFLICT(id) DO UPDATE SET relative_path=excluded.relative_path,name=excluded.name,description=excluded.description,content=excluded.content,revision=excluded.revision,error=excluded.error,missing=0,ignored=NULL,updated_at=CASE WHEN skills.revision<>excluded.revision THEN CURRENT_TIMESTAMP ELSE skills.updated_at END")?
                    .execute(params![id, source.alias, relative, name, description, content, revision(&content), error])?;
                upserted.insert(id);
            }
            // 部分走査でも、読めない範囲の外で見つからなかった行は消えているので不在にする
            // （残すと、消えた浅い側が同名の深い側を隠し続ける）。範囲内は前回のまま凍結する。
            if let Some(frozen) = frozen {
                Self::mark_vanished(tx, &source.alias, &frozen, &upserted)?;
            }
            // 同名の兄弟は階層の浅い1件だけを採用する（既存の行も候補に含めるため部分走査でも安全）。
            Self::resolve_duplicates(tx, &source.alias)?;
            // 走査中に一度でも開けなければ印を残す。戻っていれば次の同期の先頭の走査が外す。
            if Self::record_source_availability(tx, &source.alias, unavailable)? {
                // 戻ったフォルダーの監視を張り直させる。印が外れたときだけなので繰り返さない。
                self.rescan.notify_one();
            }
        }
        report.missing = tx.query_row("SELECT count(*) FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.missing=1 AND k.ignored IS NULL",[],|r|r.get::<_,i64>(0))? as usize;
        tx.execute("INSERT INTO settings(key,value) VALUES('indexed_at',CURRENT_TIMESTAMP) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[])?;
        Ok(report)
    }
    /// 読めない範囲 `frozen` の外にあって、今回見つからなかった行を不在にする。
    fn mark_vanished(
        tx: &Connection,
        alias: &str,
        frozen: &[String],
        found: &HashSet<String>,
    ) -> Result<()> {
        // SQLの照合（`path_collation`）と同じく、ASCIIの英字だけ大文字小文字を同一視する。
        let fold = |text: &str| {
            if path_collation() == "NOCASE" {
                text.to_ascii_lowercase()
            } else {
                text.to_owned()
            }
        };
        let frozen: Vec<String> = frozen.iter().map(|key| fold(key)).collect();
        let rows: Vec<(String, String)> = tx
            .prepare_cached(
                "SELECT id,relative_path FROM skills WHERE source=?1 AND (missing=0 OR ignored IS NOT NULL)",
            )?
            .query_map([alias], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, relative) in rows {
            let relative = fold(&relative);
            let inside = frozen.iter().any(|key| {
                key.is_empty()
                    || relative
                        .strip_prefix(key.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
            if !inside && !found.contains(&id) {
                tx.prepare_cached("UPDATE skills SET missing=1,ignored=NULL WHERE id=?1")?
                    .execute([id])?;
            }
        }
        Ok(())
    }
    /// 読めなかった範囲の行に、原因を示すエラーを付ける。
    fn mark_unreadable(
        tx: &Connection,
        alias: &str,
        root: &Path,
        blocked: Vec<PathBuf>,
        regions: &HashSet<PathBuf>,
    ) -> Result<()> {
        for path in blocked {
            let ownership_blocked = regions
                .iter()
                .any(|region| migration::overlaps(&path, region));
            // 相対キーにできない範囲を空キーにすると全行に一致するため飛ばす。
            let Ok(key) = relative_key(root, &path) else {
                continue;
            };
            let prefix = format!("{key}/");
            let message = if ownership_blocked {
                "Skill entry index ownership is unverified; check index records and rescan"
            } else {
                "Scan unavailable; check source permissions and rescan"
            };
            let collation = path_collation();
            tx.prepare_cached(&format!("UPDATE skills SET error=?4 WHERE source=?1 AND (?2='' OR relative_path=?2 COLLATE {collation} OR substr(relative_path,1,length(?3))=?3 COLLATE {collation})"))?
                .execute(params![alias, key, prefix, message])?;
        }
        Ok(())
    }
    /// 大文字小文字を区別しないファイルシステムでは、フォルダー名の大文字小文字だけの変更で
    /// 実パスは同じままなのに綴りの違うIDが作られ、非公開の行が消えて公開の新規行が増える。
    /// 同じソースの既存行を綴りの小文字化で引けるようにし、綴りだけ違う行はIDを再利用する。
    /// 戻り値は（小文字化した綴り → 既存行, 今回実在する相対パス）。区別するFSでは両方とも空。
    #[allow(clippy::type_complexity)]
    fn spelling_rows(
        tx: &Connection,
        alias: &str,
        root: &Path,
        found: &[PathBuf],
    ) -> Result<(
        HashMap<String, Vec<(String, String, bool)>>,
        HashSet<String>,
    )> {
        let mut by_spelling: HashMap<String, Vec<(String, String, bool)>> = HashMap::new();
        let mut live: HashSet<String> = HashSet::new();
        if path_collation() == "NOCASE" {
            live = found
                .iter()
                .filter_map(|path| relative_key(root, path).ok())
                .collect();
            let mut statement =
                tx.prepare_cached("SELECT id,relative_path,published FROM skills WHERE source=?1")?;
            for row in statement.query_map([alias], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })? {
                let (id, relative, published) = row?;
                by_spelling
                    .entry(relative.to_ascii_lowercase())
                    .or_default()
                    .push((id, relative, published));
            }
        }
        Ok((by_spelling, live))
    }
    /// 発見したSKILL.mdを読み、（本文, 名前, 説明, エラー）にする。
    /// `safe_join` が拒否する名前（Windowsの末尾 `.`・空白など）は、後から読めず非公開にも
    /// 戻せなくなるため、公開せず未公開のエラー行として登録する。
    fn read_scanned(relative: &str, path: &Path) -> (String, String, String, Option<String>) {
        match validate_relative(relative).and_then(|_| read_text(path, CONTENT_LIMIT)) {
            Ok(content) => match parse(&content) {
                Ok((name, description)) => (content, name, description, None),
                Err(e) => (content, String::new(), String::new(), Some(e.to_string())),
            },
            Err(e) => (
                String::new(),
                String::new(),
                String::new(),
                Some(e.to_string()),
            ),
        }
    }
    fn repository_cache_key(source: &Source) -> String {
        format!("repositories:{}:{}", source.alias, revision(&source.path))
    }

    fn repository_urls_key(source: &Source) -> String {
        format!(
            "repository_urls:{}:{}",
            source.alias,
            revision(&source.path)
        )
    }

    // 直下のマーカーをスキル件数と独立に検出する。この関数は.gitの内容やリンク先を読まない。
    // リモートURLの読み取りは保存時だけ `remote_url` が行い、登録フォルダー内のGit設定ファイルに限る。
    fn detect_repositories(root: &Path) -> Result<Vec<String>> {
        reject_links(root)?;
        let marker = |path: &Path| -> Result<bool> {
            match fs::symlink_metadata(path.join(".git")) {
                Ok(metadata) => {
                    ensure!(
                        !is_link(&metadata) && (metadata.is_dir() || metadata.is_file()),
                        "Cannot determine repository: unsafe .git marker in {}",
                        path.display()
                    );
                    Ok(true)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error)
                    .with_context(|| format!("Cannot inspect repository {}", path.display())),
            }
        };
        let mut repositories = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path())?;
            if !is_link(&metadata) && metadata.is_dir() && marker(&entry.path())? {
                repositories.push(
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Repository name is not UTF-8"))?,
                );
            }
        }
        if repositories.is_empty() && marker(root)? {
            repositories.push(".".into());
        }
        Ok(repositories)
    }

    fn repository_roots(c: &Connection, source: &Source) -> Result<Vec<String>> {
        Self::repository_roots_checked(c, source).map(|(roots, _)| roots)
    }

    /// 取得元の一覧と、今回の検出に成功したか（失敗時は保存済みの一覧）。
    fn repository_roots_checked(c: &Connection, source: &Source) -> Result<(Vec<String>, bool)> {
        let saved: Option<Vec<String>> = setting_json(c, &Self::repository_cache_key(source))?;
        let detected = Self::detect_repositories(Path::new(&source.path));
        let detected_ok = detected.is_ok();
        let detected_children = detected
            .as_ref()
            .is_ok_and(|roots| roots.iter().any(|root| root != "."));
        let mut roots = match (detected, saved) {
            (Ok(mut roots), Some(saved)) => {
                for root in saved {
                    let has_skills: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM skills WHERE source=?1 AND (?2='.' OR substr(relative_path,1,length(?3))=?3))",
                            params![source.alias, root, format!("{root}/")], |row| row.get(0))?;
                    if has_skills {
                        roots.push(root);
                    }
                }
                roots
            }
            (Ok(roots), None) => roots,
            (Err(_), Some(saved)) => saved,
            (Err(error), None) => {
                return Err(error).context(
                    "取得元を確認できません。ソースの接続・権限を確認して再スキャンしてください。",
                );
            }
        };
        if detected_children {
            roots.retain(|root| root != ".");
        }
        roots.sort_by(|a, b| (a == ".").cmp(&(b == ".")).then(a.cmp(b)));
        roots.dedup();
        Ok((roots, detected_ok))
    }

    // 起動・走査の既存操作ロック内だけで保存し、GETは書き込まない。
    fn refresh_repository_cache(&self, c: &Connection) -> Result<()> {
        for source in Self::source_rows_on(c)? {
            if let Ok((roots, detected_ok)) = Self::repository_roots_checked(c, &source) {
                put(
                    c,
                    &Self::repository_cache_key(&source),
                    &serde_json::to_string(&roots)?,
                )?;
                // 切断中は前回のURLを保持し、検出できたときだけ読み直す。
                if detected_ok {
                    let urls = remote_url::collect(Path::new(&source.path), &roots);
                    put(
                        c,
                        &Self::repository_urls_key(&source),
                        &serde_json::to_string(&urls)?,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn repository_groups(&self) -> Result<Vec<RepositoryGroup>> {
        self.repository_groups_with_error_count()
            .map(|(groups, _)| groups)
    }

    pub(crate) fn repository_groups_with_error_count(
        &self,
    ) -> Result<(Vec<RepositoryGroup>, usize)> {
        let c = self.connection()?;
        Self::repository_groups_on(&c, false)
    }

    /// 保存済みの取得元一覧で組み立てる（フォルダーを調べ直さない）。左列だけに使う画面向け。
    /// 保存がない取得元だけは検出する。
    pub(crate) fn saved_repository_groups(&self) -> Result<Vec<RepositoryGroup>> {
        let c = self.connection()?;
        Self::repository_groups_on(&c, true).map(|(groups, _)| groups)
    }

    /// 組み立て済みの取得元一覧から、スキルの所属を決める。判定できなければ `None`。
    pub(crate) fn repository_selection_in(
        groups: &[RepositoryGroup],
        skill: &SkillSummary,
    ) -> Option<RepositorySelection> {
        let own = || groups.iter().filter(|group| group.source == skill.source);
        if own().next().is_none() || own().any(|group| group.unknown) {
            return None;
        }
        let repository = Self::repository_for(
            &skill.relative_path,
            own().map(|group| group.repository.as_str()),
        );
        Some(RepositorySelection {
            repository_source: skill.source.clone(),
            repository: repository.to_owned(),
        })
    }

    fn repository_for<'a>(relative: &str, repositories: impl Iterator<Item = &'a str>) -> &'a str {
        repositories
            .filter(|root| {
                !root.is_empty()
                    && (*root == "."
                        || relative
                            .strip_prefix(*root)
                            .is_some_and(|rest| rest.starts_with('/')))
            })
            .max_by_key(|root| *root != ".")
            .unwrap_or_default()
    }

    /// 保存済みの取得元URL（取得元の相対パス → 表示用URL）。保存が無い・壊れている場合は空。
    fn repository_urls_on(
        c: &Connection,
        source: &Source,
    ) -> std::collections::BTreeMap<String, String> {
        setting_json::<std::collections::BTreeMap<String, String>>(
            c,
            &Self::repository_urls_key(source),
        )
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, url)| remote_url::displayable(url))
        .collect()
    }

    /// 取得元のリポジトリを開けるURL。保存済みの値だけを読み、ファイルは走査しない。
    pub fn repository_url(&self, source: &str, repository: &str) -> Option<String> {
        let c = self.connection().ok()?;
        let source = Self::source_rows_on(&c)
            .ok()?
            .into_iter()
            .find(|row| row.alias == source)?;
        Self::repository_urls_on(&c, &source).remove(repository)
    }

    fn repository_groups_on(
        c: &Connection,
        use_saved: bool,
    ) -> Result<(Vec<RepositoryGroup>, usize)> {
        let mut groups: std::collections::BTreeMap<(String, String), RepositoryGroup> =
            Default::default();
        let mut roots = std::collections::BTreeMap::new();
        for source in Self::source_rows_on(c)? {
            let saved = use_saved
                .then(|| setting_json(c, &Self::repository_cache_key(&source)))
                .and_then(|saved| saved.ok().flatten());
            let repositories = match saved {
                Some(saved) => Ok(saved),
                None => Self::repository_roots(c, &source),
            };
            match repositories {
                Ok(repositories) => {
                    let mut urls = Self::repository_urls_on(c, &source);
                    for repository in &repositories {
                        groups.insert(
                            (source.alias.clone(), repository.clone()),
                            RepositoryGroup {
                                source: source.alias.clone(),
                                repository: repository.clone(),
                                count: 0,
                                missing: 0,
                                available: 0,
                                unknown: false,
                                url: urls.remove(repository),
                            },
                        );
                    }
                    roots.insert(source.alias, Some(repositories));
                }
                Err(_) => {
                    groups.insert(
                        (source.alias.clone(), String::new()),
                        RepositoryGroup {
                            source: source.alias.clone(),
                            repository: String::new(),
                            count: 0,
                            missing: 0,
                            available: 0,
                            unknown: true,
                            url: None,
                        },
                    );
                    roots.insert(source.alias, None);
                }
            }
        }
        let mut error_count = 0;
        let mut statement = c.prepare("SELECT k.source,k.relative_path,k.missing,k.error IS NULL FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.ignored IS NULL")?;
        for row in statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })? {
            let (source, relative, missing, valid) = row?;
            error_count += usize::from(!valid);
            let repository = Self::repository_for(
                &relative,
                roots
                    .get(&source)
                    .and_then(|roots| roots.as_ref())
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            )
            .to_owned();
            let group = groups
                .entry((source.clone(), repository.clone()))
                .or_insert(RepositoryGroup {
                    source,
                    repository,
                    count: 0,
                    missing: 0,
                    available: 0,
                    unknown: false,
                    url: None,
                });
            group.count += 1;
            group.missing += usize::from(missing);
            group.available += usize::from(!missing && valid);
        }
        Ok((groups.into_values().collect(), error_count))
    }

    pub fn search_repository(
        &self,
        query: SearchQuery,
        selection: RepositorySelection,
    ) -> Result<SearchResults> {
        self.search_inner(query, false, Some(selection), None, false)
    }

    pub(crate) fn search_repository_with_groups(
        &self,
        query: SearchQuery,
        selection: RepositorySelection,
        groups: &[RepositoryGroup],
    ) -> Result<SearchResults> {
        self.search_inner(query, false, Some(selection), Some(groups), false)
    }

    pub fn search(&self, query: SearchQuery, published_only: bool) -> Result<SearchResults> {
        self.search_inner(query, published_only, None, None, false)
    }

    fn search_inner(
        &self,
        query: SearchQuery,
        published_only: bool,
        selection: Option<RepositorySelection>,
        shared_groups: Option<&[RepositoryGroup]>,
        collect_all: bool,
    ) -> Result<SearchResults> {
        let owned_groups;
        let groups: &[RepositoryGroup] = if let Some(groups) = shared_groups {
            groups
        } else if selection.is_some() {
            owned_groups = self.repository_groups()?;
            &owned_groups
        } else {
            &[]
        };
        if let Some(selection) = &selection {
            ensure!(
                !groups
                    .iter()
                    .any(|group| group.source == selection.repository_source && group.unknown),
                "取得元を確認できません。ソースの接続・権限を確認して再スキャンしてください。"
            );
        }
        // 知らない方式は、全件扱いにせず失敗させる（不在の一括削除などの対象を広げない）。
        ensure!(
            query.policy.is_empty() || CodexSkillPolicy::from_mode(&query.policy).is_some(),
            "呼び出し方式を選択してください。"
        );
        // MCPの検索は件数を使わないため、方式の条件がないときは設定を読まない。
        let count_policies = !published_only || !query.policy.is_empty();
        let mut policy_counts = PolicyCounts::default();
        let c = self.connection()?;
        let words: Vec<String> = query.q.split_whitespace().map(str::to_lowercase).collect();
        // 索引は本文の読み込みを絞るためだけに使う。名前などは曖昧一致するため、行は絞らない。
        // 索引側も同じ Rust lowercase で正規化し、Unicode 展開の差による候補漏れを防ぐ。
        // 3文字未満の語は索引で引けないため、その語があるときは全行の本文を読む。
        let expression = if words.iter().any(|w| w.chars().count() < 3) {
            String::new()
        } else {
            words
                .iter()
                .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" OR ")
        };
        let sql = "WITH duplicates AS (
            SELECT d.name,count(*) AS n FROM skills d JOIN sources ds ON ds.alias=d.source
            WHERE ds.active=1 AND d.missing=0 AND d.error IS NULL AND d.name<>'' GROUP BY d.name
        ) SELECT k.id,k.source,k.relative_path,k.name,k.description,k.tags,k.category,k.published,k.error,k.missing,k.updated_at,coalesce(d.n,0)>1,
            CASE WHEN ?1=0 THEN ''
                WHEN ?6='' OR k.id IN(SELECT id FROM skill_fts WHERE skill_fts MATCH ?6) THEN k.content
                ELSE '' END
        FROM skills k JOIN sources s ON s.alias=k.source LEFT JOIN duplicates d ON d.name=k.name
        WHERE s.active=1 AND k.ignored IS NULL
            AND (?2=0 OR (k.published=1 AND k.missing=0 AND k.error IS NULL))
            AND (?3='' OR k.source=?3)
            AND (?4='' OR EXISTS(SELECT 1 FROM json_each(k.tags) WHERE value=?4 COLLATE NOCASE))
            AND (?5='' OR trim(k.category,char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288))=?5)
            AND CASE ?7 WHEN 'present' THEN k.missing=0 WHEN 'published' THEN k.published=1 WHEN 'unpublished' THEN k.published=0
                WHEN 'error' THEN k.error IS NOT NULL WHEN 'errors' THEN k.error IS NOT NULL
                WHEN 'missing' THEN k.missing=1 WHEN 'duplicate' THEN coalesce(d.n,0)>1 WHEN 'duplicates' THEN coalesce(d.n,0)>1 ELSE 1 END";
        let mut st = c.prepare(sql)?;
        let mut matches = Vec::new();
        for row in st.query_map(
            params![
                !words.is_empty(),
                published_only,
                query.source,
                query.tag.trim(),
                query.category.trim(),
                expression,
                query.status
            ],
            |r| Ok((summary_row(r)?, r.get::<_, String>(12)?)),
        )? {
            let (s, content) = row?;
            if let Some(selection) = &selection {
                let repository = Self::repository_for(
                    &s.relative_path,
                    groups
                        .iter()
                        .filter(|group| group.source == s.source)
                        .map(|group| group.repository.as_str()),
                );
                if s.source != selection.repository_source || repository != selection.repository {
                    continue;
                }
            }
            let score = if words.is_empty() {
                (Reverse(0), 0)
            } else {
                // 完全な部分一致を優先し、当たらない語は曖昧一致で確かめる。
                // 不在の一覧は一括削除（取り消せない）の対象になるため、似ているだけの行は含めない。
                match search_score(&s, &content, &words, query.status != "missing") {
                    Some(score) => score,
                    None => continue,
                }
            };
            if count_policies {
                // 未設定は「検索のみ」。壊れた値はどの方式にも入れない。
                let mode = match setting(&c, &format!("codex_policy:{}", s.id))? {
                    None => CodexSkillPolicy::default().mode_name(),
                    Some(value) => serde_json::from_str::<CodexSkillPolicy>(&value)
                        .map_or("", |policy| policy.mode_name()),
                };
                policy_counts.add(mode);
                if !query.policy.is_empty() && mode != query.policy {
                    continue;
                }
            }
            matches.push((score, s));
        }
        let total = matches.len();
        let (offset, limit) = if collect_all {
            (0, total)
        } else if query.limit == 0 {
            (query.offset, 50)
        } else {
            (query.offset, query.limit.min(100))
        };
        let compare = |a: &(SearchRank, SkillSummary), b: &(SearchRank, SkillSummary)| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.name.cmp(&b.1.name))
                .then_with(|| a.1.id.cmp(&b.1.id))
        };
        if offset >= total {
            matches.clear();
        } else {
            let keep = offset.saturating_add(limit).min(total);
            if keep < total {
                matches.select_nth_unstable_by(keep, compare);
                matches.truncate(keep);
            }
            matches.sort_by(compare);
        }
        let skills = matches
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(_, s)| s)
            .collect();
        let indexed_at = setting(&c, "indexed_at").ok().flatten().unwrap_or_default();
        Ok(SearchResults {
            skills,
            total,
            indexed_at,
            policy_counts,
        })
    }
    /// 有効なソースに行があることだけをDBで確かめる（実パスは検査しない）。
    fn ensure_listed(c: &Connection, id: &str) -> Result<()> {
        c.prepare_cached("SELECT 1 FROM skills k JOIN sources s ON s.alias=k.source WHERE k.id=?1 AND s.active=1 AND k.ignored IS NULL")
            .and_then(|mut st| st.query_row([id], |_| Ok(())))
            .context("Skill not found")
    }
    /// MCP入力の `id` を実IDへ解決する。実IDが一致すればそのまま使い、なければ公開中の
    /// スキル名（完全一致）が1件のときだけそのIDを返す。複数一致は候補を示して拒否する。
    /// 解決後の読み取りは通常のIDと同じ公開・パス検査を通る。
    pub fn resolve_published_key(&self, key: &str) -> Result<String> {
        Self::resolve_published_key_on(&self.connection()?, key)
    }
    fn resolve_published_key_on(c: &Connection, key: &str) -> Result<String> {
        if c.query_row(
            "SELECT EXISTS(SELECT 1 FROM skills WHERE id=?1 AND ignored IS NULL)",
            [key],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(key.to_owned());
        }
        let mut st = c.prepare("SELECT k.id,k.source,k.relative_path FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.published=1 AND k.missing=0 AND k.error IS NULL AND k.name=?1 AND k.name<>'' ORDER BY k.source,k.relative_path")?;
        let rows: Vec<(String, String, String)> = st
            .query_map([key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        match rows.as_slice() {
            [] => bail!(
                "Skill not found: no published skill has id or name '{key}'. Call search_skills and pass the returned id"
            ),
            [(id, _, _)] => Ok(id.clone()),
            many => bail!(
                "Ambiguous skill name '{key}': pass one of these ids as id: {}",
                many.iter()
                    .take(10)
                    .map(|(id, source, path)| format!("{id} ({source}/{path})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    fn locate(&self, c: &Connection, id: &str) -> Result<(PathBuf, PathBuf)> {
        // 一括操作・不在削除のループから呼ばれるため prepare_cached で再利用する。
        // 準備の失敗も従来の query_row と同じく "Skill not found" の文脈で返す。
        let (root, relative): (String, String) = c
            .prepare_cached("SELECT s.path,k.relative_path FROM skills k JOIN sources s ON s.alias=k.source WHERE k.id=?1 AND s.active=1 AND k.ignored IS NULL")
            .and_then(|mut st| st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))))
            .context("Skill not found")?;
        let root = PathBuf::from(root);
        let path = safe_join(&root, &relative)?;
        Ok((root, path))
    }
    pub fn detail(&self, id: &str, published_only: bool) -> Result<SkillDetail> {
        self.detail_inner(id, published_only, true, true, true)
    }

    /// MCPの `load_skill` 用。IDの解決と読み取りを1本の接続で行う。
    pub(crate) fn mcp_load(&self, key: &str) -> Result<SkillDetail> {
        let c = self.connection()?;
        let id = Self::resolve_published_key_on(&c, key)?;
        self.detail_on(&c, &id, true, true, false, false)
    }

    fn detail_inner(
        &self,
        id: &str,
        published_only: bool,
        include_files: bool,
        include_history: bool,
        include_duplicate: bool,
    ) -> Result<SkillDetail> {
        self.detail_on(
            &self.connection()?,
            id,
            published_only,
            include_files,
            include_history,
            include_duplicate,
        )
    }

    // 公開・実ファイルの検査を共通化し、取得先が使わない一覧や履歴は読まない。
    fn detail_on(
        &self,
        c: &Connection,
        id: &str,
        published_only: bool,
        include_files: bool,
        include_history: bool,
        include_duplicate: bool,
    ) -> Result<SkillDetail> {
        // 同名スキルの件数（相関サブクエリ）は管理画面の詳細（`detail`）だけが使う。
        // MCPの `load_skill`・`read_file` の前後検査は `summary.duplicate` を返さないため、
        // ?2 が偽なら評価せず 0（false）にして、毎回の全表走査を省く。列位置は summary_row と共通。
        let mut st=c.prepare("SELECT id,source,relative_path,name,description,tags,category,published,error,missing,updated_at,CASE WHEN ?2 THEN (SELECT count(*)>1 FROM skills d JOIN sources ds ON ds.alias=d.source WHERE ds.active=1 AND d.missing=0 AND d.error IS NULL AND d.name=k.name AND k.name<>'') ELSE 0 END FROM skills k WHERE id=?1")?;
        let mut summary = st
            .query_row(params![id, include_duplicate], summary_row)
            .context("Skill not found")?;
        let index_unavailable = summary.missing || summary.error.is_some();
        ensure!(
            !published_only || (summary.published && !summary.missing && summary.error.is_none()),
            "Skill is not published or available"
        );
        let (_, path) = self.locate(c, id)?;
        let (content, missing) = match read_text(&path, CONTENT_LIMIT) {
            Ok(content) => (content, false),
            Err(error)
                if !published_only
                    && error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                summary.missing = true;
                (
                    c.query_row("SELECT content FROM skills WHERE id=?1", [id], |row| {
                        row.get(0)
                    })?,
                    true,
                )
            }
            Err(error) => return Err(error),
        };
        let parsed = parse(&content);
        let needs_rescan = !missing && parsed.is_ok() && index_unavailable;
        if !missing {
            summary.missing = false;
        }
        if published_only {
            let (name, description) = parsed?;
            summary.name = name;
            summary.description = description;
        } else {
            match parsed {
                Ok((n, d)) => {
                    summary.name = n;
                    summary.description = d;
                    summary.error = None
                }
                Err(e) => summary.error = Some(e.to_string()),
            }
        }
        let mut files = Vec::new();
        let mut files_incomplete = false;
        if include_files && path.parent().is_some_and(Path::is_dir) {
            let dir = path.parent().context("Missing skill directory")?;
            let boundaries = Self::nested_skill_roots(c, id, dir)?;
            auxiliary(
                dir,
                fs::read_dir(dir)?,
                &mut files,
                &boundaries,
                &mut files_incomplete,
            );
        }
        files.sort();
        let history = if include_history {
            let mut hs = c.prepare(
                "SELECT id,created_at,reason FROM history WHERE skill_id=?1 ORDER BY id DESC",
            )?;
            hs.query_map([id], |r| {
                Ok(HistoryEntry {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    reason: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?
        } else {
            Vec::new()
        };
        let base_dir = path.parent().map(plain_path).unwrap_or_default();
        Ok(SkillDetail {
            base_dir,
            codex_policy: Self::codex_policy_on(c, id)?,
            summary,
            needs_rescan,
            revision: if missing {
                "missing".into()
            } else {
                revision(&content)
            },
            content,
            files,
            files_incomplete,
            history,
        })
    }
    pub fn save_content(&self, id: &str, expected_revision: &str, content: &str) -> Result<()> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        self.save_locked(id, expected_revision, content, "edit")
    }
    fn save_locked(&self, id: &str, expected: &str, content: &str, reason: &str) -> Result<()> {
        // 画面の入力欄は改行をCRLFで送るため、上限はLFにした長さで先に確かめる。
        let normalized = content.replace("\r\n", "\n");
        ensure!(
            normalized.len() as u64 <= CONTENT_LIMIT,
            "Content exceeds 2 MiB"
        );
        let (name, description) = parse(&normalized)?;
        let c = self.connection()?;
        let (root, path) = self.locate(&c, id)?;
        let missing = expected == "missing";
        let old = if missing {
            ensure!(
                !path.exists(),
                "Conflict: file appeared externally; reload before saving"
            );
            ensure!(
                root.is_dir() && path.parent().is_some_and(Path::is_dir),
                "Source or skill directory is unavailable; restore the directory before recreating SKILL.md"
            );
            c.query_row("SELECT content FROM skills WHERE id=?1", [id], |row| {
                row.get::<_, String>(0)
            })?
        } else {
            let old = read_text(&path, CONTENT_LIMIT)?;
            ensure!(
                revision(&old) == expected,
                "Conflict: file changed externally; reload before saving"
            );
            old
        };
        // 復元は保存時のバイト列のまま戻し、編集は原本の改行（CRLFだけならCRLF、他はLF）へ合わせる。
        let content = if reason == "restore" {
            content.to_owned()
        } else if !missing
            && (old.replace("\r\n", "\n") == normalized
                || lf_only(&old) == lf_only(&normalized) && parse(&old).is_ok())
        {
            // 単独のCRでヘッダーを読めない原本は、改行をそろえる保存で直るため変更として扱う。
            return Ok(());
        } else if old.contains("\r\n") && old.matches("\r\n").count() == old.matches('\n').count() {
            normalized.replace('\n', "\r\n")
        } else {
            normalized
        };
        let content = content.as_str();
        if !missing && old == content {
            return Ok(());
        }
        ensure!(
            content.len() as u64 <= CONTENT_LIMIT,
            "Content exceeds 2 MiB"
        );
        // Commit a recoverable copy before changing the authoritative file.
        c.execute(
            "INSERT INTO history(skill_id,content,reason) VALUES(?1,?2,?3)",
            params![id, old, reason],
        )?;
        if missing {
            reject_links(&path)?;
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options
                .open(&path)
                .context("Conflict: cannot recreate the missing file")?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
        } else {
            atomic_write(&path, content, Some(expected))?;
        }
        let tx = c.unchecked_transaction()?;
        tx.execute("UPDATE skills SET name=?2,description=?3,content=?4,revision=?5,error=NULL,missing=0,updated_at=CURRENT_TIMESTAMP WHERE id=?1",params![id,name,description,content,revision(content)])?;
        // 名前の変更で同名の兄弟との採用関係が変わるため、同じ取得元を整理し直す。
        let source: String =
            tx.query_row("SELECT source FROM skills WHERE id=?1", [id], |r| r.get(0))?;
        Self::resolve_duplicates(&tx, &source)?;
        refresh_fts(&tx, id)?;
        tx.commit()?;
        Ok(())
    }
    pub fn set_metadata(&self, id: &str, metadata: SkillMetadata) -> Result<()> {
        self.update_metadata(
            id,
            Some(&metadata.tags),
            Some(&metadata.category),
            Some(metadata.published),
        )
    }
    /// 管理情報のうち、指定した項目だけを書き換える。`None` の項目は書込みロック内の現在値を保つ。
    ///
    /// 公開の指定がなければ、公開の再検証をしない。
    pub fn update_metadata(
        &self,
        id: &str,
        tags: Option<&[String]>,
        category: Option<&str>,
        published: Option<bool>,
    ) -> Result<()> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let c = self.connection()?;
        if published == Some(true) {
            self.locate(&c, id)?;
        } else {
            // 非公開化は実パスを検査せず、行の存在だけをDBで確かめる（読めない名前の行も戻せる）。
            Self::ensure_listed(&c, id)?;
        }
        let tags = tags.map(normalize_tags).transpose()?;
        let category = category.map(str::trim);
        ensure!(
            category.is_none_or(|category| category.len() <= 200),
            "Category is too long"
        );
        let tx = c.unchecked_transaction()?;
        if published == Some(true) {
            refresh_valid(&tx, id, &self.locate(&tx, id)?.1)?;
        }
        tx.execute(
            "UPDATE skills SET tags=COALESCE(?2,tags),category=COALESCE(?3,category),published=COALESCE(?4,published) WHERE id=?1",
            params![
                id,
                tags.map(|tags| serde_json::to_string(&tags)).transpose()?,
                category,
                published
            ],
        )?;
        refresh_fts(&tx, id)?;
        tx.commit()?;
        Ok(())
    }
    /// 一覧のラジオボタンから、1件の公開状態だけを切り替える。
    ///
    /// タグ・カテゴリは変更しない（管理情報フォームと違い、他の項目を上書きしない）。
    /// 公開時は `set_metadata` と同じくファイルを再検証し、不在・読み取り不能・不正な
    /// frontmatterなら公開しない。再検証で本文が更新されるため、その場合だけ対象行の
    /// 検索索引を置き換える。
    pub fn set_published(&self, id: &str, published: bool) -> Result<()> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        if published {
            let (_, path) = self.locate(&tx, id)?;
            refresh_valid(&tx, id, &path)?;
        } else {
            // 非公開化は実パスの検査を必須にしない（読めない名前の行も非公開へ戻せる）。
            Self::ensure_listed(&tx, id)?;
        }
        tx.execute(
            "UPDATE skills SET published=?2 WHERE id=?1",
            params![id, published],
        )?;
        if published {
            refresh_fts(&tx, id)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// 保存済みの管理情報（画面の非同期保存の応答用）。
    pub(crate) fn stored_metadata(&self, id: &str) -> Result<SkillMetadata> {
        // 保存した直後に重複で不採用になっても、保存できた値を返せるようにIDだけで読む。
        let c = self.connection()?;
        let (tags, category, published): (String, String, bool) = c.query_row(
            "SELECT tags,category,published FROM skills WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(SkillMetadata {
            tags: serde_json::from_str(&tags)?,
            category,
            published,
        })
    }
    /// 使われているタグとカテゴリ（絞り込みの入力候補）。
    pub(crate) fn facets(&self) -> Result<(Vec<String>, Vec<String>)> {
        let c = self.connection()?;
        let mut statement = c.prepare("SELECT k.tags,k.category FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.ignored IS NULL")?;
        let mut tags = std::collections::BTreeSet::new();
        let mut categories = std::collections::BTreeSet::new();
        for row in
            statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        {
            let (raw, category) = row?;
            tags.extend(serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default());
            if !category.trim().is_empty() {
                categories.insert(category.trim().to_owned());
            }
        }
        Ok((tags.into_iter().collect(), categories.into_iter().collect()))
    }
    /// 保存した綴りの項目が実在せず、実際の綴りのパスに同じソースの現存する行があるか。
    /// 大文字小文字を区別しない環境では、走査が別の行にする改名（非ASCIIの文字）でも
    /// 古い綴りのパスが開けるため、フォルダーの一覧で実際の綴りを確かめる。
    fn renamed_in_case(c: &Connection, root: &Path, source: &str, relative: &str) -> Result<bool> {
        let mut path = root.to_owned();
        let mut actual = Vec::new();
        let mut changed = false;
        for part in relative.split('/') {
            // 走査は本文のファイル名を実際の綴りによらず `SKILL.md` で登録する。
            if part == "SKILL.md" {
                path.push(part);
                reject_links(&path)?;
                actual.push(part.to_owned());
                continue;
            }
            let names = fs::read_dir(&path)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<std::io::Result<Vec<_>>>()?;
            let names: Vec<&str> = names.iter().filter_map(|name| name.to_str()).collect();
            let name = if names.contains(&part) {
                part.to_owned()
            } else {
                changed = true;
                let folded = part.to_lowercase();
                let mut matching = names.iter().filter(|name| name.to_lowercase() == folded);
                match (matching.next(), matching.next()) {
                    (Some(name), None) => (*name).to_owned(),
                    _ => return Ok(false),
                }
            };
            path.push(&name);
            reject_links(&path)?;
            actual.push(name);
        }
        Ok(changed
            && c.query_row(
                "SELECT EXISTS(SELECT 1 FROM skills WHERE source=?1 AND relative_path=?2 AND (missing=0 OR ignored IS NOT NULL))",
                params![source, actual.join("/")],
                |r| r.get(0),
            )?)
    }
    pub fn forget_missing(
        &self,
        mut query: SearchQuery,
        selection: RepositorySelection,
        expected: usize,
    ) -> Result<usize> {
        ensure!(
            expected > 0,
            "削除対象がありません。再読み込みしてください。"
        );
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        query.status = "missing".into();
        if !selection.repository_source.is_empty() {
            query.source = selection.repository_source.clone();
        }
        let selection = (!selection.repository_source.is_empty()).then_some(selection);
        let matches = self.search_inner(query, false, selection, None, true)?;
        ensure!(
            matches.total == expected,
            "対象件数が変わりました。再読み込みしてください。"
        );
        let ids: Vec<_> = matches
            .skills
            .iter()
            .map(|skill| skill.id.clone())
            .collect();
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        // 接続障害・権限不足・復活したファイルを、不在として削除しない。
        for skill in &matches.skills {
            let checked = (|| -> Result<()> {
                let (root, path) = self.locate(&tx, &skill.id)?;
                fs::read_dir(&root)
                    .context("ソースを確認できません。接続・権限を確認してください。")?;
                match fs::symlink_metadata(&path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    // 大文字小文字だけの改名では、古い綴りが新しいファイルに当たる。
                    Ok(_)
                        if Self::renamed_in_case(
                            &tx,
                            &root,
                            &skill.source,
                            &skill.relative_path,
                        )
                        .unwrap_or(false) =>
                    {
                        Ok(())
                    }
                    _ => bail!(
                        "パスが存在するか不在を確認できないため、削除を中止しました。再スキャンしてください。"
                    ),
                }
            })();
            if let Err(error) = checked {
                let folder = Self::source_display_name_on(&tx, &skill.source)?;
                let target = format!("{folder}/{}", skill.relative_path);
                let reason = format!("{error:#}");
                return Err(anyhow::anyhow!(
                    "削除を中止しました（対象: {target}）: {reason}"
                ));
            }
        }
        // 固定SQLをループの外で1回だけ準備し、件数分の再コンパイルを省く（設定の削除は準備済み文の使い回し）。
        // 同じトランザクション内で、1件ごとに履歴→ポリシー→索引の順で削除する順序は従来どおり。
        let mut delete_history = tx.prepare("DELETE FROM history WHERE skill_id=?1")?;
        let mut delete_skill = tx.prepare("DELETE FROM skills WHERE id=?1 AND missing=1")?;
        for id in &ids {
            delete_history.execute([id])?;
            delete_setting(&tx, &format!("codex_policy:{id}"))?;
            delete_skill.execute([id])?;
        }
        // 準備済み文はトランザクションを借用するため、FTS再構築・コミットの前に解放する。
        drop((delete_history, delete_skill));
        rebuild_fts(&tx)?;
        tx.commit()?;
        Ok(ids.len())
    }

    pub fn bulk_metadata(
        &self,
        ids: &[String],
        published: Option<bool>,
        add_tags: &[String],
    ) -> Result<()> {
        self.bulk_settings(ids, published, add_tags, None)
    }
    pub fn bulk_settings(
        &self,
        ids: &[String],
        published: Option<bool>,
        add_tags: &[String],
        codex: Option<CodexSkillPolicy>,
    ) -> Result<()> {
        self.bulk_settings_recorded(ids, published, add_tags, codex)
            .map(drop)
    }
    /// `bulk_settings` と同じ変更を行い、取り消しに使う記録を返す。
    pub fn bulk_settings_recorded(
        &self,
        ids: &[String],
        published: Option<bool>,
        add_tags: &[String],
        codex: Option<CodexSkillPolicy>,
    ) -> Result<BulkRecord> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let additions = normalize_tags(add_tags)?;
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        let items = self.bulk_settings_on(&tx, ids, published, &additions, codex.as_ref())?;
        tx.commit()?;
        Ok(BulkRecord {
            published,
            add_tags: additions,
            codex,
            items,
        })
    }
    /// 検索条件に一致する全ページのスキルへ一括設定し、(記録, 対象外の件数) を返す。
    ///
    /// 条件は書込みロック内で解き直し、総数が画面の `expected` と違えば何も保存しない。
    /// 不在・読み取りエラーの行は対象外にする。公開の再検証が1件でも失敗したら全件を取り消す。
    pub fn bulk_matching(
        &self,
        mut query: SearchQuery,
        selection: RepositorySelection,
        expected: usize,
        published: Option<bool>,
        add_tags: &[String],
        codex: Option<CodexSkillPolicy>,
    ) -> Result<(BulkRecord, usize)> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let additions = normalize_tags(add_tags)?;
        if query.status.is_empty() {
            query.status = "present".into();
        }
        if !selection.repository_source.is_empty() {
            query.source = selection.repository_source.clone();
        }
        let selection = (!selection.repository_source.is_empty()).then_some(selection);
        let matches = self.search_inner(query, false, selection, None, true)?;
        ensure!(
            matches.total == expected,
            "対象件数が変わりました。再読み込みしてください。"
        );
        let ids: Vec<String> = matches
            .skills
            .into_iter()
            .filter(|skill| !skill.missing && skill.error.is_none())
            .map(|skill| skill.id)
            .collect();
        ensure!(
            !ids.is_empty(),
            "設定を変更できるスキルがありません。再スキャンしてください。"
        );
        let skipped = expected - ids.len();
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        let items = self.bulk_settings_on(&tx, &ids, published, &additions, codex.as_ref())?;
        tx.commit()?;
        let record = BulkRecord {
            published,
            add_tags: additions,
            codex,
            items,
        };
        Ok((record, skipped))
    }

    /// 一括設定の本体。実際に値が変わったスキルの前後の値を返す。
    fn bulk_settings_on(
        &self,
        c: &Connection,
        ids: &[String],
        published: Option<bool>,
        additions: &[String],
        codex: Option<&CodexSkillPolicy>,
    ) -> Result<Vec<undo::BulkChange>> {
        let before = index_snapshot(c)?;
        let mut touched: HashSet<String> = HashSet::new();
        let mut changes = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            if published == Some(true) {
                let (_, path) = self.locate(c, id)?;
                touched.extend(refresh_valid_deferred(c, id, &path)?);
            } else if published == Some(false) {
                Self::ensure_listed(c, id)?;
            } else {
                self.locate(c, id)?;
            }
            // ループ内の固定SQLは prepare_cached で再利用する（実行順・トランザクションは呼び出し元のまま）。
            let (raw, old): (String, bool) = c
                .prepare_cached("SELECT tags,published FROM skills WHERE id=?1")?
                .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut tags: Vec<String> = serde_json::from_str(&raw)?;
            let old_tags = normalize_tags(&tags)?;
            tags.extend(additions.iter().cloned());
            let tags = normalize_tags(&tags)?;
            c.prepare_cached("UPDATE skills SET tags=?2,published=?3 WHERE id=?1")?
                .execute(params![
                    id,
                    serde_json::to_string(&tags)?,
                    published.unwrap_or(old)
                ])?;
            let key = format!("codex_policy:{id}");
            let old_policy = setting(c, &key)?;
            let mut new_policy = old_policy.clone();
            if let Some(policy) = codex {
                // 固定SQLは put 内の prepare_cached で接続ごとに1回だけ準備される。
                let value = serde_json::to_string(policy)?;
                put(c, &key, &value)?;
                new_policy = Some(value);
            }
            let change = undo::BulkChange {
                id: id.clone(),
                published: (old, published.unwrap_or(old)),
                tags: (old_tags, tags),
                policy: (old_policy, new_policy),
            };
            if change.changed() {
                changes.push(change);
            }
        }
        for source in touched {
            Self::resolve_duplicates(c, &source)?;
        }
        update_fts(c, &before)?;
        Ok(changes)
    }

    pub fn bulk_repository_settings(
        &self,
        selections: &[RepositorySelection],
        published: Option<bool>,
        codex: Option<CodexSkillPolicy>,
    ) -> Result<(usize, usize)> {
        self.bulk_repository_settings_recorded(selections, published, codex)
            .map(|(updated, skipped, _)| (updated, skipped))
    }
    /// `bulk_repository_settings` と同じ変更を行い、件数と取り消しに使う記録を返す。
    pub fn bulk_repository_settings_recorded(
        &self,
        selections: &[RepositorySelection],
        published: Option<bool>,
        codex: Option<CodexSkillPolicy>,
    ) -> Result<(usize, usize, BulkRecord)> {
        ensure!(!selections.is_empty(), "取得元を選択してください。");
        ensure!(
            published.is_some() || codex.is_some(),
            "変更する設定を選択してください。"
        );
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        let (groups, _) = Self::repository_groups_on(&tx, false)?;
        let scopes: HashSet<_> = selections
            .iter()
            .map(|selection| {
                (
                    selection.repository_source.as_str(),
                    selection.repository.as_str(),
                )
            })
            .collect();
        for (source, repository) in &scopes {
            ensure!(
                groups.iter().any(|group| group.source == *source
                    && group.repository == *repository
                    && !group.unknown
                    && group.count > 0),
                "取得元が存在しないか、対象のスキルがありません。再スキャンしてください。"
            );
        }
        // キャッシュされた取得元でも、切断中のソースへ設定を書き込まない。
        for source in Self::source_rows_on(&tx)? {
            if scopes.iter().any(|(alias, _)| *alias == source.alias) {
                Self::detect_repositories(Path::new(&source.path))?;
            }
        }
        let mut ids = Vec::new();
        let mut skipped = 0;
        {
            let mut statement = tx.prepare("SELECT k.id,k.source,k.relative_path,k.missing,k.error IS NULL FROM skills k JOIN sources s ON s.alias=k.source WHERE s.active=1 AND k.ignored IS NULL")?;
            for row in statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })? {
                let (id, source, relative, missing, valid) = row?;
                let repository = Self::repository_for(
                    &relative,
                    groups
                        .iter()
                        .filter(|group| group.source == source)
                        .map(|group| group.repository.as_str()),
                );
                if scopes.contains(&(source.as_str(), repository)) {
                    if missing || !valid {
                        skipped += 1;
                    } else {
                        ids.push(id);
                    }
                }
            }
        }
        ensure!(
            !ids.is_empty(),
            "設定を変更できるスキルがありません。再スキャンしてください。"
        );
        let items = self.bulk_settings_on(&tx, &ids, published, &[], codex.as_ref())?;
        tx.commit()?;
        let record = BulkRecord {
            published,
            add_tags: Vec::new(),
            codex,
            items,
        };
        Ok((ids.len(), skipped, record))
    }
    pub fn restore(&self, id: &str, history_id: i64, expected_revision: &str) -> Result<()> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let content: String = self
            .connection()?
            .query_row(
                "SELECT content FROM history WHERE id=?1 AND skill_id=?2",
                params![history_id, id],
                |r| r.get(0),
            )
            .context("History entry not found")?;
        self.save_locked(id, expected_revision, &content, "restore")
    }
    pub fn create_skill(&self, source: &str, relative_dir: &str, content: &str) -> Result<String> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let content = &content.replace("\r\n", "\n");
        ensure!(
            content.len() as u64 <= CONTENT_LIMIT,
            "Content exceeds 2 MiB"
        );
        let (name, _) = parse(content)?;
        let c = self.connection()?;
        // 同じ取得元の同名スキルは階層の浅い1件だけが読み込まれるため、重複する作成は拒否する。
        ensure!(
            !c.query_row(
                "SELECT EXISTS(SELECT 1 FROM skills WHERE source=?1 AND name=?2 AND (missing=0 OR ignored IS NOT NULL))",
                params![source, name],
                |r| r.get::<_, bool>(0),
            )?,
            "A skill with the same name already exists in this source"
        );
        let root: String = c
            .query_row(
                "SELECT path FROM sources WHERE alias=?1 AND active=1",
                [source],
                |r| r.get(0),
            )
            .context("Source not found")?;
        let root = PathBuf::from(root);
        // 移動・切断した登録フォルダーを、作成のついでに作り直さない。
        fs::read_dir(&root).context("Cannot read source directory")?;
        let directory = safe_join(&root, relative_dir)?;
        ensure!(
            !directory.join("SKILL.md").exists(),
            "A skill already exists in this directory"
        );
        fs::create_dir_all(&directory)?;
        reject_links(&directory)?;
        let path = directory.join("SKILL.md");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        self.scan_locked(&c)?;
        let relative = relative_key(&root, &path)?;
        // 大文字小文字を区別しないファイルシステムでは、走査が綴りだけ違う既存行のIDを再利用する。
        // 返すIDも走査と同じ規則（`choose_existing_id`）で選ぶ。
        let computed = skill_id(source, &relative);
        let existing: Option<String> = c
            .query_row(
                &format!(
                    "SELECT id FROM skills WHERE source=?1 AND relative_path=?2 COLLATE {} ORDER BY id=?3 DESC, relative_path=?2 DESC, published DESC, id LIMIT 1",
                    path_collation()
                ),
                params![source, relative, computed],
                |r| r.get(0),
            )
            .optional()?;
        Ok(existing.unwrap_or(computed))
    }
    fn nested_skill_roots(c: &Connection, id: &str, root: &Path) -> Result<HashSet<PathBuf>> {
        // 消失扱いの子も境界として残す。マーカーを移動しただけでは親の公開範囲を広げない。
        let mut statement = c.prepare("SELECT s.path,k.relative_path FROM skills k JOIN sources s ON s.alias=k.source WHERE k.source=(SELECT source FROM skills WHERE id=?1) AND k.id<>?1")?;
        let mut boundaries = HashSet::new();
        for row in statement.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (source, relative) = row?;
            let skill = Path::new(&source).join(relative);
            if let Some(directory) = skill.parent()
                && !same_path(directory, root)
                && path_within(directory, root)
            {
                boundaries.insert(directory.to_path_buf());
            }
        }
        Ok(boundaries)
    }
    fn check_file_boundary(c: &Connection, id: &str, root: &Path, target: &Path) -> Result<()> {
        let boundaries = Self::nested_skill_roots(c, id, root)?;
        ensure!(
            !boundaries
                .iter()
                .any(|boundary| path_within(target, boundary)),
            "File belongs to a nested skill; use its skill id"
        );
        let mut ancestor = target.parent().context("Invalid file path")?;
        while ancestor != root {
            ensure!(
                fs::symlink_metadata(ancestor.join("SKILL.md")).is_err(),
                "File belongs to a nested skill; use its skill id"
            );
            ancestor = ancestor.parent().context("Invalid file path")?;
        }
        Ok(())
    }
    pub fn read_file(
        &self,
        id: &str,
        path: &str,
        start_line: usize,
        max_lines: usize,
    ) -> Result<SkillFile> {
        let c = self.connection()?;
        self.read_file_on(&c, id, path, start_line, max_lines)
    }
    /// MCPの `read_skill_file` 用。IDの解決と読み取りを1本の接続で行い、解決後のIDも返す。
    pub(crate) fn mcp_read_file(
        &self,
        key: &str,
        path: &str,
        start_line: usize,
        max_lines: usize,
    ) -> Result<(String, SkillFile)> {
        let c = self.connection()?;
        let id = Self::resolve_published_key_on(&c, key)?;
        let file = self.read_file_on(&c, &id, path, start_line, max_lines)?;
        Ok((id, file))
    }
    /// 接続は自動コミットのまま共有する（トランザクションは開かない）ため、
    /// 後検査は前検査のあとにコミットされた変更も見る。
    fn read_file_on(
        &self,
        c: &Connection,
        id: &str,
        path: &str,
        start_line: usize,
        max_lines: usize,
    ) -> Result<SkillFile> {
        let before = self.detail_on(c, id, true, false, false, false)?;
        let (_, skill) = self.locate(c, id)?;
        let root = skill.parent().context("Invalid skill directory")?;
        let target = safe_join(root, path)?;
        Self::check_file_boundary(c, id, root, &target)?;
        ensure!(target.is_file(), "Not a file");
        let text = read_text(&target, FILE_LIMIT)?;
        // Recheck publication and authoritative frontmatter immediately before returning reference text.
        let after = self.detail_on(c, id, true, false, false, false)?;
        ensure!(
            before.revision == after.revision,
            "Conflict: skill changed during file read"
        );
        Self::check_file_boundary(c, id, root, &target)?;
        let file_revision = revision_parts(&[before.revision.as_bytes(), b"\0", text.as_bytes()]);
        let total_lines = text.lines().count();
        let start = start_line.max(1);
        let text = text
            .lines()
            .skip(start - 1)
            .take(max_lines.clamp(1, 1000))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(SkillFile {
            revision: file_revision,
            path: path.to_owned(),
            text,
            start_line: start,
            total_lines,
        })
    }
}

/// 検索の並び順のキー。曖昧一致した語の少なさ、点数の順に比べる。
type SearchRank = (Reverse<usize>, usize);

/// 全語が一致するときだけ並び順のキー（大きいほど上）を返す。曖昧一致した語が少ないほど上で、
/// 同数なら点数（部分一致は名前1000・タグ500・説明/カテゴリ/本文100、曖昧一致は名前の区切り違い50・
/// 名前の打ち間違い/略記10・他1）の合計順。曖昧一致は本文を対象にせず、`fuzzy` が偽なら使わない。
fn search_score(
    s: &SkillSummary,
    content: &str,
    words: &[String],
    fuzzy: bool,
) -> Option<SearchRank> {
    let name = s.name.to_lowercase();
    let description = s.description.to_lowercase();
    let tags = s.tags.join(" ").to_lowercase();
    let category = s.category.to_lowercase();
    let mut lowered = None;
    let mut fuzzy_words = 0;
    let score = words.iter().try_fold(0, |total, w| {
        let w = w.as_str();
        let exact = if name.contains(w) {
            Some(1000)
        } else if tags.contains(w) {
            Some(500)
        } else if description.contains(w)
            || category.contains(w)
            || lowered
                .get_or_insert_with(|| content.to_lowercase())
                .contains(w)
        {
            Some(100)
        } else {
            None
        };
        if let Some(score) = exact {
            return Some(total + score);
        }
        if !fuzzy {
            return None;
        }
        fuzzy_words += 1;
        let score = if fuzzy::joined(w, &name) {
            50
        } else if fuzzy::typo(w, &name) || fuzzy::abbreviation(w, &name) {
            10
        } else if [&tags, &description, &category]
            .into_iter()
            .any(|text| fuzzy::joined_long(w, text) || fuzzy::typo(w, text))
        {
            1
        } else {
            return None;
        };
        Some(total + score)
    })?;
    Some((Reverse(fuzzy_words), score))
}

fn summary_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SkillSummary> {
    let raw: String = r.get(5)?;
    Ok(SkillSummary {
        id: r.get(0)?,
        source: r.get(1)?,
        relative_path: r.get(2)?,
        name: r.get(3)?,
        description: r.get(4)?,
        tags: serde_json::from_str(&raw).unwrap_or_default(),
        category: r.get(6)?,
        published: r.get(7)?,
        error: r.get(8)?,
        missing: r.get(9)?,
        updated_at: r.get(10)?,
        duplicate: r.get(11)?,
    })
}
fn rebuild_fts(c: &Connection) -> Result<()> {
    c.execute("DELETE FROM skill_fts", [])?;
    insert_fts(c, None)
}
/// 1件の更新。対象の行を置き換え、同名の採用が入れ替わった行も索引の対象に合わせる。
fn refresh_fts(c: &Connection, id: &str) -> Result<()> {
    replace_fts(c, id)?;
    c.execute(
        "DELETE FROM skill_fts WHERE id IN(SELECT id FROM skills WHERE ignored IS NOT NULL)",
        [],
    )?;
    let absent: Vec<String> = c
        .prepare("SELECT id FROM skills WHERE ignored IS NULL EXCEPT SELECT id FROM skill_fts")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in absent {
        insert_fts(c, Some(&id))?;
    }
    Ok(())
}
fn replace_fts(c: &Connection, id: &str) -> Result<()> {
    c.execute("DELETE FROM skill_fts WHERE id=?1", [id])?;
    insert_fts(c, Some(id))
}
/// 索引の内容を決める列。本文はリビジョンで代表し、末尾は索引の対象（不採用でない）か。
type IndexedColumns = (String, String, String, String, String, bool);
fn index_snapshot(c: &Connection) -> Result<HashMap<String, IndexedColumns>> {
    Ok(
        c.prepare("SELECT id,name,description,revision,tags,category,ignored IS NULL FROM skills")?
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    (
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?,
    )
}
/// `id` は索引の列ではなく1行の削除が表全体の走査になるため、変更が多ければ全再構築する。
const FTS_INCREMENTAL_LIMIT: usize = 32;
/// `before` から変わった行だけ索引を更新し、索引と対象の行のIDが食い違えば作り直す。
fn update_fts(c: &Connection, before: &HashMap<String, IndexedColumns>) -> Result<()> {
    let after = index_snapshot(c)?;
    let changed: Vec<&String> = after
        .iter()
        .filter(|(id, row)| before.get(*id) != Some(row))
        .map(|(id, _)| id)
        .chain(before.keys().filter(|id| !after.contains_key(*id)))
        .collect();
    if changed.len() > FTS_INCREMENTAL_LIMIT {
        return rebuild_fts(c);
    }
    for id in changed {
        replace_fts(c, id)?;
    }
    let indexed: Vec<String> = c
        .prepare("SELECT id FROM skill_fts")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let rows = indexed.len();
    let indexed: HashSet<String> = indexed.into_iter().collect();
    let expected = after.values().filter(|row| row.5).count();
    if rows != expected || after.iter().any(|(id, row)| row.5 && !indexed.contains(id)) {
        rebuild_fts(c)?;
    }
    Ok(())
}
fn insert_fts(c: &Connection, id: Option<&str>) -> Result<()> {
    let sql = format!(
        "SELECT id,name,description,content,tags,category FROM skills WHERE ignored IS NULL{}",
        if id.is_some() { " AND id=?1" } else { "" }
    );
    let mut rows = c.prepare(&sql)?;
    let mut insert = c.prepare("INSERT INTO skill_fts(id,name,description,content,tags,category) VALUES(?1,?2,?3,?4,?5,?6)")?;
    for row in rows.query_map(rusqlite::params_from_iter(id), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })? {
        let (id, name, description, content, tags, category) = row?;
        let tags: Vec<String> = serde_json::from_str(&tags)?;
        insert.execute(params![
            id,
            name.to_lowercase(),
            description.to_lowercase(),
            content.to_lowercase(),
            tags.join(" ").to_lowercase(),
            category.to_lowercase()
        ])?;
    }
    Ok(())
}
/// 1件を再検証し、その場で同名の兄弟との採用関係を整理する。
fn refresh_valid(c: &Connection, id: &str, path: &Path) -> Result<()> {
    if let Some(source) = refresh_valid_deferred(c, id, path)? {
        Library::resolve_duplicates(c, &source)?;
    }
    Ok(())
}
/// 再検証だけを行い、整理が必要なら取得元を返す。一括操作はループ中に整理して
/// 後続のIDが不採用になるのを避けるため、ループの後に1回だけ整理する。
fn refresh_valid_deferred(c: &Connection, id: &str, path: &Path) -> Result<Option<String>> {
    let content = read_text(path, CONTENT_LIMIT)?;
    let (name, description) = parse(&content)?;
    let (old_name, was_missing, had_error, source): (String, bool, bool, String) = c.query_row(
        "SELECT name,missing,error IS NOT NULL,source FROM skills WHERE id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    c.execute("UPDATE skills SET name=?2,description=?3,content=?4,revision=?5,error=NULL,missing=0,updated_at=CASE WHEN revision<>?5 THEN CURRENT_TIMESTAMP ELSE updated_at END WHERE id=?1", params![id,name,description,content,revision(&content)])?;
    // 名前・不在・エラーの状態が変わったときだけ、同名の兄弟との採用関係を整理し直す。
    Ok((was_missing || had_error || old_name != name).then_some(source))
}
/// `settings` テーブルから生の文字列値を読む。キーが無ければ `None`。
///
/// codex_index・migration・Library本体で同じSELECTを重複して書いていたため、
/// ここへ集約する。ループ内（ポリシーの一括読込みなど）からも呼ばれるので、
/// 固定SQLは `prepare_cached` で接続ごとに1回だけ準備する。
fn setting(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(c.prepare_cached("SELECT value FROM settings WHERE key=?1")?
        .query_row([key], |r| r.get(0))
        .optional()?)
}
/// `settings` のJSON値を読む。キーが無ければ `None`、JSONが不正なら従来どおり `Err`。
/// 既定値の扱い（`unwrap_or_default` など）は呼び出し元ごとに異なるため、ここでは決めない。
fn setting_json<T: serde::de::DeserializeOwned>(c: &Connection, key: &str) -> Result<Option<T>> {
    Ok(setting(c, key)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?)
}
/// `settings` へ値をUPSERTする。一括設定のループからも呼ばれるため `prepare_cached` を使う。
/// トランザクション内では `&tx`（`Connection` へderefされる）を渡し、境界は呼び出し元が持つ。
fn put(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )?
    .execute(params![key, value])?;
    Ok(())
}
/// `settings` からキーを削除する（無くてもエラーにしない）。
fn delete_setting(c: &Connection, key: &str) -> Result<()> {
    c.prepare_cached("DELETE FROM settings WHERE key=?1")?
        .execute([key])?;
    Ok(())
}
fn revision(text: &str) -> String {
    revision_parts(&[text.as_bytes()])
}
fn revision_parts(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    // スキルIDもこの値から作られSQLiteに保存済みのため、16進表現は共通関数で固定する。
    crate::sha256_hex(&hash.finalize())
}
/// 旧来の明示識別子の書式。URL・設定キー・スキルIDの材料になるため制御文字や区切りを含めない。
fn valid_source_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 100
        && alias
            .chars()
            .all(|c| c.is_alphanumeric() || "_-".contains(c))
}
/// フォルダー名から自動採番の基になる識別子を作る。
///
/// 識別子はURLやスキルIDに入るため、ASCIIの英数字と `-` に限る。日本語などの
/// フォルダー名は表示名で保持し、識別子は `folder` に置き換える。
fn folder_alias_base(root: &Path) -> String {
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut alias = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            alias.push(c);
        } else if !alias.is_empty() && !alias.ends_with('-') {
            alias.push('-');
        }
    }
    let alias: String = alias.trim_end_matches('-').chars().take(60).collect();
    if alias.is_empty() {
        "folder".into()
    } else {
        alias
    }
}
fn skill_id(alias: &str, path: &str) -> String {
    revision(&format!("{alias}\0{path}"))
}
/// 綴りの大文字小文字だけが違う既存行の中から、実パスに対応づける行のIDを決める。
///
/// 優先順位は、(1) 実パスの綴りから計算したIDの行、(2) 綴りが完全に一致する行、(3) 公開中の行、
/// (4) IDの昇順。割り当て後は選んだ行の綴りが実パスに揃うため、再スキャンで同じ行が選ばれ続ける。
/// 保存済みの綴りが今回の走査で別に見つかった行（`live`）は候補にしない。候補がなければ `None`。
fn choose_existing_id(
    rows: &[(String, String, bool)],
    live: &HashSet<String>,
    computed: &str,
    relative: &str,
) -> Option<String> {
    // 保存済みの綴りが今回の走査で別に実在するパスの行は、綴りの違う実在する別のスキル
    // （大文字小文字を区別するフォルダー）なので、再利用の候補にしない。
    rows.iter()
        .filter(|(_, spelled, _)| spelled == relative || !live.contains(spelled))
        .min_by_key(|(id, spelled, published)| {
            (id != computed, spelled != relative, !published, id.clone())
        })
        .map(|(id, ..)| id.clone())
}
fn normalize_tags(tags: &[String]) -> Result<Vec<String>> {
    ensure!(tags.len() <= 100, "Too many tags");
    let mut result = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        ensure!(tag.len() <= 100, "Tag is too long");
        if !tag.is_empty() && !result.iter().any(|t: &String| t.eq_ignore_ascii_case(tag)) {
            result.push(tag.to_owned());
        }
    }
    Ok(result)
}
/// frontmatter の入れ子の上限（解析後の木の深さ。数え方は `yaml_exceeds_nesting_limit` を参照）。
///
/// 根拠: 通常のfrontmatter（name・description・metadata・allowed-tools のマップやリスト）は
/// 実質10段に届かない。一方、saphyr 0.5.0 の読み込みと木の解放は入れ子1段ごとに再帰する。
/// パーサー側の上限（ブロック形式は既定256段。親と同じ字下げの列は数えない。エイリアス展開は512段）は
/// 総段数やスタックに収まることを保証しないため、アプリでも上限を持つ。64は通常の利用の数倍に当たる。
const YAML_NESTING_LIMIT: usize = 64;
/// 解析後のYAMLの木の深さが上限を超えるかを、パーサーのイベント列を数えて判定する。
///
/// saphyr のローダーは入れ子をそのまま再帰で組み立て、木の解放も再帰する。上限のない深い入れ子は
/// 2 MiB のスレッドでスタックあふれになる。イベント列を作る `saphyr_parser::Parser` は状態を自前の
/// スタックで持つ反復処理で、深さに関わらずスタックを使わないため、組み立ての前に深さを数えられる。
/// 構文を文字列で見積もる方式と違い、実際のイベント（コンテナの開始と終了）を数えるので、改行の種類
/// （CR単独）・`: ` や `? ` の後ろの列・タグやアンカーつきの流れ形式・複合キーなど、書き方に左右されず
/// 過小評価しない。エイリアスはローダーが参照先を複製して組み立てるため、参照先の高さを足す。
/// アンカーごとの部分木の高さを記録して、その分を深さに加える。
///
/// 構文エラーは数えずに打ち切る（通常のエラーは `load_from_str` が返す）。
fn yaml_exceeds_nesting_limit(yaml: &str) -> bool {
    // 開いているコンテナごとの (アンカーID, 子の最大の高さ)。アンカーIDは0が「なし」。
    let mut open: Vec<(usize, usize)> = Vec::new();
    // アンカーID → 部分木の高さ（コンテナ1段で1、スカラーは0）。
    let mut heights: HashMap<usize, usize> = HashMap::new();
    for event in saphyr_parser::Parser::new_from_str(yaml) {
        let Ok((event, _)) = event else {
            return false;
        };
        match event {
            saphyr_parser::Event::SequenceStart(anchor, _)
            | saphyr_parser::Event::MappingStart(anchor, _) => {
                open.push((anchor, 0));
                if open.len() > YAML_NESTING_LIMIT {
                    return true;
                }
            }
            saphyr_parser::Event::SequenceEnd | saphyr_parser::Event::MappingEnd => {
                let Some((anchor, child)) = open.pop() else {
                    return false;
                };
                let height = child + 1;
                if anchor != 0 {
                    heights.insert(anchor, height);
                }
                if let Some(parent) = open.last_mut() {
                    parent.1 = parent.1.max(height);
                }
            }
            saphyr_parser::Event::Alias(anchor) => {
                let height = heights.get(&anchor).copied().unwrap_or(0);
                if open.len() + height > YAML_NESTING_LIMIT {
                    return true;
                }
                if let Some(parent) = open.last_mut() {
                    parent.1 = parent.1.max(height);
                }
            }
            _ => {}
        }
    }
    false
}
/// `frontmatter_yaml` と同じ規則（1行目が `---`、最初の `---` だけの行で閉じる）で、
/// 閉じ区切りの後ろの本文を改変せずに返す。閉じていなければ `None`。
fn frontmatter_body(content: &str) -> Option<&str> {
    let eol = |line: &str| {
        let line = line.strip_suffix('\n').unwrap_or(line);
        line.strip_suffix('\r').unwrap_or(line).to_owned()
    };
    let mut lines = content.split_inclusive('\n');
    let first = lines.next()?;
    if eol(first).trim_start_matches('\u{feff}') != "---" {
        return None;
    }
    let mut offset = first.len();
    for line in lines {
        offset += line.len();
        if eol(line) == "---" {
            return Some(&content[offset..]);
        }
    }
    None
}
/// `SKILL.md` 先頭のfrontmatter本文（区切り `---` は含まない）を切り出し、入れ子の深さを検査する。
fn frontmatter_yaml(content: &str) -> Result<String> {
    let mut lines = content.lines();
    ensure!(
        lines.next().map(|s| s.trim_start_matches('\u{feff}')) == Some("---"),
        "SKILL.md must start with YAML frontmatter (---)"
    );
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines {
        if line == "---" {
            closed = true;
            break;
        }
        yaml.push_str(line);
        yaml.push('\n');
    }
    ensure!(closed, "Unclosed YAML frontmatter");
    // saphyr の上限は総段数を抑えないため、解析の前に入れ子を数え、
    // 上限を超える入力は通常の不正frontmatterとして扱う（スタックあふれによる異常終了を防ぐ）。
    if yaml_exceeds_nesting_limit(&yaml) {
        return Err(FrontmatterError {
            message: format!(
                "YAMLヘッダーの入れ子が深すぎます（上限{YAML_NESTING_LIMIT}段）。項目の階層を浅くしてください"
            ),
            english: format!(
                "YAML header is nested too deeply (limit {YAML_NESTING_LIMIT} levels). Reduce the nesting"
            ),
        }
        .into());
    }
    Ok(yaml)
}
/// 原本のコマンド表から見つけた分岐（`/<スキル> <name>` として呼べるもの）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Subcommand {
    name: String,
    /// 引数のヒント（例 `[target]`。なければ空）。
    hint: String,
    description: String,
}
/// コマンド表の1行（リンク先の実在確認の前）。
struct CommandRow {
    name: String,
    hint: String,
    description: String,
    links: Vec<String>,
}
/// Markdownの見出し行から（階層, 文言）を返す。
fn markdown_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.chars().take_while(|&c| c == '#').count();
    let rest = trimmed.get(level..)?;
    if !(1..=6).contains(&level) || !rest.starts_with([' ', '\t']) {
        return None;
    }
    Some((level, rest.trim().trim_end_matches('#').trim()))
}
/// 表の1行をセルへ分ける（`\|` はセル内の `|`）。
fn table_cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let line = match line.strip_suffix('|') {
        Some(rest) if !rest.ends_with('\\') => rest,
        _ => line,
    };
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            current.push('|');
            chars.next();
        } else if ch == '|' {
            cells.push(current.trim().to_owned());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_owned());
    cells
}
fn is_table_separator(line: &str) -> bool {
    line.contains('|')
        && table_cells(line).iter().all(|cell| {
            let dashes = cell.trim_matches(':');
            !dashes.is_empty() && dashes.chars().all(|c| c == '-')
        })
}
/// 行ごとに、コードフェンスの内側（区切り行を含む）かを返す。
fn fenced_lines(lines: &[&str]) -> Vec<bool> {
    let mut open: Option<(char, usize)> = None;
    lines
        .iter()
        .map(|line| {
            let trimmed = line.trim_start();
            let fence = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
            let run = fence.map_or(0, |f| trimmed.chars().take_while(|&c| c == f).count());
            match (open, fence) {
                (Some((f, n)), Some(c))
                    if c == f && run >= n && trimmed[run..].trim().is_empty() =>
                {
                    open = None;
                    true
                }
                (Some(_), _) => true,
                (None, Some(c)) if run >= 3 => {
                    open = Some((c, run));
                    true
                }
                _ => false,
            }
        })
        .collect()
}
/// 行の中の相対リンク先（`](...)` の中身）を取り出す。
fn markdown_link_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("](") {
        rest = &rest[at + 2..];
        let Some(end) = rest.find(')') else { break };
        let target = rest[..end].trim().trim_start_matches('<');
        let target = target.split_whitespace().next().unwrap_or("");
        let target = target.trim_end_matches('>');
        let target = target.split(['#', '?']).next().unwrap_or("");
        if !target.is_empty() {
            targets.push(target.to_owned());
        }
        rest = &rest[end..];
    }
    targets
}
/// 本文の「## Commands」などの見出しの下にある最初の表から、分岐の候補行を取り出す純粋関数
/// （リンク先の実在はここでは確かめない）。見出し・列名・語の形・deprecated の条件は満たした行だけ返す。
fn parse_command_table(body: &str) -> Vec<CommandRow> {
    let lines: Vec<&str> = body.lines().collect();
    let fenced = fenced_lines(&lines);
    for (start, line) in lines.iter().enumerate() {
        let Some((level, title)) = markdown_heading(line).filter(|_| !fenced[start]) else {
            continue;
        };
        let title = title.to_ascii_lowercase();
        if !matches!(level, 2 | 3)
            || !matches!(title.as_str(), "commands" | "subcommands" | "sub-commands")
        {
            continue;
        }
        let mut table = None;
        for at in start + 1..lines.len() {
            if fenced[at] {
                continue;
            }
            if markdown_heading(lines[at]).is_some_and(|(next, _)| next <= level) {
                break;
            }
            if at + 1 < lines.len()
                && !fenced[at + 1]
                && lines[at].contains('|')
                && is_table_separator(lines[at + 1])
                && table_cells(lines[at]).len() == table_cells(lines[at + 1]).len()
            {
                table = Some(at);
                break;
            }
        }
        let Some(at) = table else { continue };
        let header: Vec<String> = table_cells(lines[at])
            .iter()
            .map(|cell| cell.to_ascii_lowercase())
            .collect();
        if !matches!(header[0].as_str(), "command" | "subcommand") {
            return Vec::new();
        }
        let description = header.iter().position(|cell| cell == "description");
        let mut rows = Vec::new();
        for row in &lines[at + 2..] {
            if row.trim().is_empty() || !row.contains('|') {
                break;
            }
            let cells = table_cells(row);
            let Some(code) = cells[0].strip_prefix('`').and_then(|c| c.split('`').next()) else {
                continue;
            };
            let code = code.trim();
            let word = code.split_whitespace().next().unwrap_or("");
            let valid = word.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }) && word.starts_with(|c: char| c.is_ascii_lowercase());
            if !valid {
                continue;
            }
            let hint = code[word.len()..].trim().to_owned();
            let description = description
                .and_then(|i| cells.get(i))
                .map(|d| d.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            if description.to_ascii_lowercase().contains("deprecated") {
                continue;
            }
            rows.push(CommandRow {
                name: word.to_owned(),
                hint,
                description,
                links: markdown_link_targets(row),
            });
        }
        return rows;
    }
    Vec::new()
}
/// 原本の `SKILL.md` から、`/<スキル> <分岐>` を1つのコマンドで呼べる分岐を検出する。
/// 見出しが Commands などで、表の1列目が Command、行ごとに分岐と同名のファイルへの相対リンクが実在
/// （スキルフォルダー内の通常ファイル）し、採用行が2行以上のときだけ返す。
fn detect_subcommands(content: &str, skill_dir: &Path) -> Vec<Subcommand> {
    let Some(body) = frontmatter_body(content) else {
        return Vec::new();
    };
    let found: Vec<Subcommand> = parse_command_table(body)
        .into_iter()
        .filter(|row| {
            row.links.iter().any(|link| {
                let path = Path::new(link);
                let safe = !link.contains([':', '\\'])
                    && !link.starts_with('/')
                    && path.components().all(|c| {
                        matches!(
                            c,
                            std::path::Component::Normal(_) | std::path::Component::CurDir
                        )
                    });
                if !safe || path.file_stem().and_then(|s| s.to_str()) != Some(row.name.as_str()) {
                    return false;
                }
                let full = skill_dir.join(path);
                reject_links(&full).is_ok()
                    && fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_file())
            })
        })
        .map(|row| Subcommand {
            name: row.name,
            hint: row.hint.chars().filter(|c| !c.is_control()).collect(),
            description: row.description,
        })
        .collect();
    if found.len() >= 2 { found } else { Vec::new() }
}
/// frontmatter の失敗。画面と保存するエラー文は日本語、MCPは英語を使う。
#[derive(Debug)]
struct FrontmatterError {
    message: String,
    english: String,
}
impl std::fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for FrontmatterError {}
/// MCPへ返す英語のエラー文。
pub(crate) fn mcp_error_message(error: &anyhow::Error) -> String {
    error
        .downcast_ref::<FrontmatterError>()
        .map_or_else(|| error.to_string(), |e| e.english.clone())
}
/// `parse` が作るYAMLヘッダーのエラー文から、SKILL.md上の行番号を取り出す。
/// 画面で編集欄の該当行へ移動する入口に使う。他のエラーでは `None`。
pub fn yaml_error_line(error: &str) -> Option<usize> {
    let rest = error.split_once("YAMLヘッダーのエラー（SKILL.md の")?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|line| *line > 0)
}

/// 編集欄で選ぶ行の範囲（開始, 終了）。閉じ忘れは次の行で検出されることがあるため、
/// 項目名の重複以外は直前の行も含める。1行目の `---` は含めない。
pub fn yaml_error_range(error: &str) -> Option<(usize, usize)> {
    let line = yaml_error_line(error)?;
    if line <= 2 || error.contains("項目名が重複") {
        Some((line, line))
    } else {
        Some((line - 1, line))
    }
}
fn parse(content: &str) -> Result<(String, String)> {
    let yaml = frontmatter_yaml(content)?;
    let docs = saphyr::Yaml::load_from_str(&yaml).map_err(|error| {
        // YAMLから除いた先頭の「---」を補い、SKILL.md上の位置を表示する。
        let line = error.marker().line() + 1;
        let column = error.marker().col() + 1;
        let (reason, english_reason) = if error.info() == "duplicated key in mapping" {
            (
                "項目名が重複しています。同じ階層では項目名を1つにしてください",
                "duplicated key; use each key once per level",
            )
        } else {
            (error.info(), error.info())
        };
        let excerpt: String = content
            .lines()
            .nth(line - 1)
            .unwrap_or_default()
            .trim()
            .chars()
            .take(160)
            .collect();
        let quoted = |label: &str| {
            if excerpt.is_empty() {
                String::new()
            } else {
                format!("{label}{excerpt}")
            }
        };
        FrontmatterError {
            message: format!(
                "YAMLヘッダーのエラー（SKILL.md の{line}行目・{column}列目）: {reason}{}",
                quoted("。該当行: ")
            ),
            english: format!(
                "YAML header error (SKILL.md line {line}, column {column}): {english_reason}{}",
                quoted(". Line: ")
            ),
        }
    })?;
    ensure!(docs.len() == 1, "Expected one YAML document");
    let doc = &docs[0];
    // 添字参照（`doc["name"]`）はキー欠落・非マッピングでpanicするため、非panicの参照で
    // 「空でない文字列」の検査へ落とす。
    ensure!(
        doc.as_mapping().is_some(),
        "Frontmatter must be a YAML mapping with name and description"
    );
    let name = doc
        .as_mapping_get("name")
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
        .context("Frontmatter name must be a nonempty string")?
        .to_owned();
    let description = doc
        .as_mapping_get("description")
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
        .context("Frontmatter description must be a nonempty string")?
        .to_owned();
    Ok((name, description))
}
fn read_text(path: &Path, limit: u64) -> Result<String> {
    reject_links(path)?;
    read_checked_text(path, limit)
}
/// `read_text` の、リンクの検査を呼び出し側で済ませている場合。
fn read_checked_text(path: &Path, limit: u64) -> Result<String> {
    let file = fs::File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "Not a regular file");
    ensure!(file.metadata()?.len() <= limit, "File exceeds size limit");
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .context("File is not UTF-8 text")?;
    ensure!(text.len() as u64 <= limit, "File exceeds size limit");
    ensure!(!text.contains('\0'), "Binary files are not supported");
    Ok(text)
}
/// 保存済みのパスは表記揺れ（大文字小文字・\\?\ 接頭辞など）を正規化して比べる。
/// 一時的に読めないフォルダーは保存値のまま比べる。
fn canonical_stored(stored: &str) -> PathBuf {
    Path::new(stored)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(stored))
}
/// 登録・場所の変更が共通で使う、別の管理中フォルダーとの関係。
enum SourceConflict {
    /// 同じフォルダー。
    Same,
    /// 親子関係（片方が他方の内側）。
    Overlap,
}
fn source_conflict(root: &Path, root_key: &str, other: &Path) -> Option<SourceConflict> {
    if path_key(other) == root_key {
        Some(SourceConflict::Same)
    } else if root.starts_with(other) || other.starts_with(root) {
        Some(SourceConflict::Overlap)
    } else {
        None
    }
}
/// エラー文に出すパス。Windowsの \\?\ 接頭辞を外す。
fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(plain) = text.strip_prefix(r"\\?\") {
            return plain.to_owned();
        }
    }
    text
}
/// 無変更の判定だけに使う。入力欄は単独のCRもLFにするため、CRLF・CRをLFにそろえる。
fn lf_only(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}
fn reject_links(path: &Path) -> Result<()> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut current = PathBuf::new();
    for component in absolute.components() {
        ensure!(
            !matches!(component, Component::ParentDir),
            "Parent traversal is forbidden"
        );
        current.push(component);
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        reject_link(&current)?;
    }
    Ok(())
}
/// `path` 自身がリンクなら拒否する（祖先は見ない）。
fn reject_link(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(
                !meta.file_type().is_symlink(),
                "Symbolic links are forbidden"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes()
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                        == 0,
                    "Reparse points are forbidden"
                );
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("Cannot inspect path {}", path.display())),
    }
}
/// 相対パスの名前だけを検査する（実パスは見ない）。`safe_join` と走査が同じ検査を共有し、
/// 後から読めない名前を公開のまま登録しないようにする。
fn validate_relative(relative: &str) -> Result<()> {
    ensure!(
        !relative.is_empty() && !relative.contains('\0'),
        "Invalid relative path"
    );
    #[cfg(windows)]
    ensure!(
        !relative.contains('\\') && !relative.contains(':'),
        "Invalid Windows relative path"
    );
    let p = Path::new(relative);
    ensure!(
        p.components().all(|c| matches!(c, Component::Normal(_))),
        "Path must stay within its source"
    );
    for part in relative.split('/') {
        ensure!(!skipped(part), "Path is excluded from the library");
        #[cfg(windows)]
        ensure!(
            !part.ends_with(['.', ' ']),
            "Windows path aliases are forbidden"
        );
    }
    Ok(())
}
fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    validate_relative(relative)?;
    let p = Path::new(relative);
    let mut target = root.to_owned();
    for part in p.components() {
        target.push(part);
    }
    reject_links(root)?;
    reject_links(&target)?;
    ensure!(target.starts_with(root), "Path escapes source");
    Ok(target)
}
/// 探索が辿らないフォルダー名。監視の通知の除外と共有する。
pub(crate) fn skipped(name: &str) -> bool {
    name.starts_with(".skilvella-")
        || matches!(
            name.to_ascii_lowercase().as_str(),
            ".git" | "node_modules" | "target" | ".work"
        )
}
fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return true;
        }
    }
    meta.file_type().is_symlink()
}
fn discover(
    dir: &Path,
    found: &mut Vec<PathBuf>,
    blocked: &mut Vec<PathBuf>,
    excluded: &std::collections::HashSet<String>,
    unverified: &std::collections::HashSet<PathBuf>,
    first_only: bool,
) -> Result<()> {
    if unverified
        .iter()
        .any(|region| migration::path_is_within(dir, region))
    {
        blocked.push(dir.to_path_buf());
        anyhow::bail!("Skill entry index ownership is unverified");
    }
    let skill = dir.join("SKILL.md");
    let mut absent = false;
    match fs::symlink_metadata(&skill) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {
            if !excluded.contains(&path_key(&skill)) {
                found.push(skill);
                if first_only {
                    return Ok(());
                }
            }
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            blocked.push(dir.to_path_buf());
            return Err(error.into());
        }
        Err(_) => absent = true,
        _ => {}
    }
    let mut first_error = None;
    let entries = fs::read_dir(dir).inspect_err(|_| {
        blocked.push(dir.to_path_buf());
    })?;
    for entry in entries {
        let result = (|| -> Result<()> {
            let entry = entry.inspect_err(|_| {
                blocked.push(dir.to_path_buf());
            })?;
            let meta = fs::symlink_metadata(entry.path()).inspect_err(|_| {
                blocked.push(entry.path());
            })?;
            // 確認では無かったのに一覧にあれば、その間にフォルダーが戻ったので、不在にせず拾う。
            if absent
                && entry.file_name().eq_ignore_ascii_case("SKILL.md")
                && meta.is_file()
                && !is_link(&meta)
            {
                // 綴りが違うときは、大文字小文字を区別しない環境で同じファイルを指すかを確かめ直す。
                let skill = dir.join("SKILL.md");
                if !excluded.contains(&path_key(&skill))
                    && (entry.file_name() == "SKILL.md"
                        || fs::symlink_metadata(&skill)
                            .is_ok_and(|meta| meta.is_file() && !is_link(&meta)))
                {
                    absent = false;
                    found.push(skill);
                }
            }
            if !is_link(&meta) && meta.is_dir() && !skipped(&entry.file_name().to_string_lossy()) {
                discover(
                    &entry.path(),
                    found,
                    blocked,
                    excluded,
                    unverified,
                    first_only,
                )?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            if first_only {
                return Err(error);
            }
            first_error.get_or_insert(error);
        }
        if first_only && !found.is_empty() {
            return Ok(());
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}
fn relative_key(root: &Path, path: &Path) -> Result<String> {
    ensure!(
        migration::path_is_within(path, root),
        "Path is outside its source"
    );
    path.components()
        .skip(root.components().count())
        .map(|component| {
            component
                .as_os_str()
                .to_str()
                .map(str::to_owned)
                .context("File paths must be valid UTF-8")
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}
fn path_collation() -> &'static str {
    if cfg!(any(windows, target_os = "macos")) {
        "NOCASE"
    } else {
        "BINARY"
    }
}
fn path_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    if cfg!(windows) {
        path.replace('\\', "/").to_ascii_lowercase()
    } else if cfg!(target_os = "macos") {
        path.to_ascii_lowercase()
    } else {
        path.into_owned()
    }
}
/// 2つのパスを、ファイルシステムと同じ大文字小文字の扱いで比べる。
///
/// 境界はDBの相対パスの表記、対象はクライアントが指定した表記から作るため、大文字小文字を
/// 区別しないファイルシステム（Windows・macOS）では `path_key` で正規化して比べる。
/// Linuxでは従来どおり区別する。
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        path_key(a) == path_key(b)
    } else {
        a == b
    }
}
/// `path` が `boundary` と同じか、その配下にあるか（コンポーネント単位の前方一致）。
fn path_within(path: &Path, boundary: &Path) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        let (path, boundary) = (path_key(path), path_key(boundary));
        path == boundary
            || path
                .strip_prefix(boundary.trim_end_matches('/'))
                .is_some_and(|rest| rest.starts_with('/'))
    } else {
        path.starts_with(boundary)
    }
}
/// 参照ファイルの一覧を集める。読めない項目・子フォルダーはその範囲だけ除き、`incomplete` を立てる。
fn auxiliary(
    root: &Path,
    entries: fs::ReadDir,
    files: &mut Vec<String>,
    boundaries: &HashSet<PathBuf>,
    incomplete: &mut bool,
) {
    for entry in entries {
        let Ok(entry) = entry else {
            *incomplete = true;
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            *incomplete = true;
            continue;
        };
        if is_link(&meta) || skipped(&entry.file_name().to_string_lossy()) {
            continue;
        }
        if meta.is_dir() {
            if boundaries
                .iter()
                .any(|boundary| same_path(boundary, &entry.path()))
            {
                continue;
            }
            // 子スキルかどうかを確かめられないフォルダーは、丸ごと除く。
            match fs::symlink_metadata(entry.path().join("SKILL.md")) {
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    *incomplete = true;
                    continue;
                }
            }
            match fs::read_dir(entry.path()) {
                Ok(children) => auxiliary(root, children, files, boundaries, incomplete),
                Err(_) => *incomplete = true,
            }
        } else if meta.is_file() {
            // 非UTF-8名などで相対キーにできないファイルは、その1件だけ飛ばして一覧を続ける。
            if let Ok(key) = relative_key(root, &entry.path()) {
                files.push(key);
            }
        }
    }
}
/// データフォルダー内の所有記録を置き換える。失敗しても自分の一時ファイルは残さない
/// （再試行のたびに増えるため）。元のファイルが無くなった場合だけは残す。
fn replace_record(path: &Path, content: &str) -> Result<()> {
    let temporary = temporary_path(path);
    replace_through(path, &temporary, content, None).inspect_err(|_| {
        if path.exists() {
            let _ = fs::remove_file(&temporary);
        }
    })
}
fn temporary_path(path: &Path) -> PathBuf {
    path.with_file_name(format!(".skilvella-{}.tmp", uuid::Uuid::new_v4()))
}
/// スキルの本文を置き換える。失敗時の一時ファイルは復旧用に残す。
fn atomic_write(path: &Path, content: &str, expected: Option<&str>) -> Result<()> {
    replace_through(path, &temporary_path(path), content, expected)
}
fn replace_through(
    path: &Path,
    temporary: &Path,
    content: &str,
    expected: Option<&str>,
) -> Result<()> {
    reject_links(path)?;
    let permissions = fs::metadata(path)?.permissions();
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(temporary)?;
    file.write_all(content.as_bytes())?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let original = fs::File::open(path)?;
        // COPYFILE_ACL + COPYFILE_XATTR。新しい本文の更新時刻はそのまま保持する。
        let copied = unsafe {
            libc::fcopyfile(
                original.as_raw_fd(),
                file.as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
            )
        };
        ensure!(
            copied == 0,
            "Cannot preserve file metadata: {}",
            std::io::Error::last_os_error()
        );
    }
    file.set_permissions(permissions)?;
    file.sync_all()?;
    drop(file);
    if let Some(expected) = expected {
        ensure!(
            revision(&read_text(path, CONTENT_LIMIT)?) == expected,
            "Conflict: file changed externally; recoverable temporary file retained"
        );
    }
    reject_links(path)?;
    #[cfg(not(windows))]
    fs::rename(temporary, path)?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
        let old: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let new: Vec<u16> = temporary.as_os_str().encode_wide().chain(Some(0)).collect();
        let result = unsafe {
            ReplaceFileW(
                old.as_ptr(),
                new.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if result == 0 {
            bail!(
                "Atomic replacement failed; original and recovery file retained: {}",
                std::io::Error::last_os_error()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod yaml_nesting_tests {
    use super::{YAML_NESTING_LIMIT, parse, yaml_exceeds_nesting_limit};

    fn frontmatter(body: &str) -> String {
        format!("---\nname: n\ndescription: d\n{body}---\nbody\n")
    }
    fn rejected_as_too_deep(body: &str) -> bool {
        parse(&frontmatter(body))
            .err()
            .is_some_and(|e| e.to_string().contains("入れ子が深すぎます"))
    }

    /// 通常のスキルが使う形（マップ・リスト・流れ形式・ブロックスカラー・引用符内の括弧・エイリアス）は
    /// 拒否しない。
    #[test]
    fn ordinary_frontmatter_is_accepted() {
        let content = frontmatter(
            "metadata:\n  author: me\n  tags:\n    - a\n    - b\n  nested:\n    deeper:\n      deepest: [1, 2, {k: v}]\nallowed-tools:\n- Read\n- Bash\nnote: \"a [ b { c\"\nother: it's fine [x\nblock: |\n  [unclosed {\n    indented text\n  - not a marker nest\nlist:\n  - - inner\n    - pair\n  - {a: [b, [c]]}\nbase: &base {k: [v]}\nuse: *base\n",
        );
        let (name, description) = parse(&content).unwrap();
        assert_eq!((name.as_str(), description.as_str()), ("n", "d"));
    }

    /// 深さ10000の入れ子は、書き方（インデント型・インライン型・流れ型・CR単独の改行・
    /// `: ` の後ろの列）に関わらず解析の前に拒否し、テストスレッド（既定2 MiB のスタック）でもあふれない。
    #[test]
    fn deeply_nested_frontmatter_is_rejected_before_parsing() {
        const DEPTH: usize = 10_000;
        // 字下げ型は1行ごとに字下げが増えて入力が大きくなるため、上限を十分に超える段数に絞る
        // （1行で列とマップの2段、字下げは2桁ずつ）。
        let mut indented = String::from("list:\n");
        for level in 0..300 {
            indented.push_str(&"  ".repeat(level));
            indented.push_str("- a:\n");
        }
        let inline_list = format!("list:\n{}x\n", "- ".repeat(DEPTH));
        let flow_seq = format!("x: {}{}\n", "[".repeat(DEPTH), "]".repeat(DEPTH));
        let flow_map = format!("x: {}{}\n", "{{a: ".repeat(DEPTH), "}".repeat(DEPTH));
        let multi_line_flow = format!("x: {}\n", "[\n".repeat(DEPTH));
        // CR単独は `str::lines()` では改行にならないが、YAMLパーサーは改行として扱う。
        let cr_separated = format!("list:\r{}x\n", "- ".repeat(DEPTH));
        let cr_indented = format!(
            "list:\r{}\n",
            (0..300)
                .map(|level| format!("{}- a:\r", "  ".repeat(level)))
                .collect::<String>()
        );
        // 複合キーの `? ` と値の `: ` の後ろに、行内で列を連ねる。
        let value_marker = format!("? k\n{}x\n", ": - ".repeat(DEPTH));
        let alternating = format!("? k\n{}x\n", ": - : - ".repeat(DEPTH));
        // タグ・アンカーつきの流れ形式。
        let tagged_flow = format!("x: {}{}\n", "&a !!seq [".repeat(DEPTH), "]".repeat(DEPTH));
        for (kind, body) in [
            ("indent", indented),
            ("inline-list", inline_list),
            ("flow-sequence", flow_seq),
            ("flow-mapping", flow_map),
            ("multi-line-flow", multi_line_flow),
            ("cr-separated", cr_separated),
            ("cr-indented", cr_indented),
            ("value-marker", value_marker),
            ("alternating-markers", alternating),
            ("tagged-flow", tagged_flow),
        ] {
            // 構文として不正な形は構文エラーで拒否されてもよい。いずれも、エラーを返して落ちないこと。
            let error = parse(&frontmatter(&body)).expect_err(kind).to_string();
            if matches!(
                kind,
                "indent" | "inline-list" | "cr-separated" | "cr-indented"
            ) {
                assert!(error.contains("入れ子が深すぎます"), "{kind}: {error}");
            }
        }
        // 流れ形式は saphyr のパーサー自身が深さ255で止める（スタックを使わずエラーにする）。
        // それより浅く上限64を超える範囲は、入れ子の検査で拒否する。
        for body in [
            format!("x: {}{}\n", "[".repeat(100), "]".repeat(100)),
            format!("x: {}{}\n", "{a: ".repeat(100), "}".repeat(100)),
            format!("x: {}\n", "[\n ".repeat(100)),
        ] {
            assert!(
                rejected_as_too_deep(&body),
                "{:?}: {:?}",
                body.chars().take(24).collect::<String>(),
                parse(&frontmatter(&body)).err().map(|e| e.to_string())
            );
        }
    }

    /// エイリアスは参照先の部分木の複製として深さに加わる。連鎖で深さを稼ぐ入力を拒否し、
    /// 浅い連鎖は受理する。
    #[test]
    fn alias_chains_count_the_referenced_depth() {
        let chain = |links: usize| -> String {
            let mut body = String::from("a0: &a0 [v]\n");
            for index in 1..links {
                body.push_str(&format!("a{index}: &a{index} [*a{}]\n", index - 1));
            }
            body
        };
        assert!(!rejected_as_too_deep(&chain(10)));
        assert!(parse(&frontmatter(&chain(10))).is_ok());
        assert!(rejected_as_too_deep(&chain(YAML_NESTING_LIMIT + 10)));
        // 参照先の高さが同じでも、浅い位置の参照は受理され、深い位置の参照は拒否される。
        let wide = "base: &b [[[[[[[[[[x]]]]]]]]]]\nuse: [*b, *b, *b]\n";
        assert!(parse(&frontmatter(wide)).is_ok());
    }

    /// 上限の直前までは受理し、超えた入れ子だけを拒否する（境界の両側）。
    #[test]
    fn nesting_limit_boundary_is_exact() {
        let make =
            |depth: usize| frontmatter(&format!("x: {}{}\n", "[".repeat(depth), "]".repeat(depth)));
        // 最上位のマップが1段を使うので、流れ形式に使えるのは残りの段数。
        let allowed = YAML_NESTING_LIMIT - 1;
        assert!(parse(&make(allowed)).is_ok());
        assert!(parse(&make(allowed + 1)).is_err());
        assert!(!yaml_exceeds_nesting_limit(&format!(
            "x: {}{}\n",
            "[".repeat(allowed),
            "]".repeat(allowed)
        )));
        assert!(yaml_exceeds_nesting_limit(&format!(
            "x: {}{}\n",
            "[".repeat(allowed + 1),
            "]".repeat(allowed + 1)
        )));
    }
}

#[cfg(test)]
mod id_reuse_tests {
    use super::choose_existing_id;
    use std::collections::HashSet;

    fn row(id: &str, spelled: &str, published: bool) -> (String, String, bool) {
        (id.to_owned(), spelled.to_owned(), published)
    }

    /// 綴りだけ違う既存行を再利用するときの優先順位と、実在する別パスの行を乗っ取らない保証。
    #[test]
    fn reuse_prefers_computed_then_exact_then_published_and_skips_live_rows() {
        let none = HashSet::new();
        let rows = [
            row("b", "Alpha/SKILL.md", false),
            row("a", "alpha/SKILL.md", true),
        ];
        // 計算したIDの行が最優先。
        assert_eq!(
            choose_existing_id(&rows, &none, "b", "ALPHA/SKILL.md").as_deref(),
            Some("b")
        );
        // 綴りが完全に一致する行が次（公開状態・IDより優先）。
        assert_eq!(
            choose_existing_id(&rows, &none, "zzz", "Alpha/SKILL.md").as_deref(),
            Some("b")
        );
        // それ以外は公開中の行、同じなら ID の昇順。
        assert_eq!(
            choose_existing_id(&rows, &none, "zzz", "ALPHA/SKILL.md").as_deref(),
            Some("a")
        );
        // 保存済みの綴りが今回の走査でも別に見つかった行は、実在する別のスキルなので再利用しない。
        let live: HashSet<String> = ["alpha/SKILL.md".to_owned()].into();
        assert_eq!(
            choose_existing_id(&rows, &live, "zzz", "ALPHA/SKILL.md").as_deref(),
            Some("b")
        );
        let live: HashSet<String> =
            ["alpha/SKILL.md".to_owned(), "Alpha/SKILL.md".to_owned()].into();
        assert_eq!(
            choose_existing_id(&rows, &live, "zzz", "ALPHA/SKILL.md"),
            None
        );
        assert_eq!(choose_existing_id(&[], &none, "zzz", "x"), None);
    }
}
