mod errors;
mod i18n;

use self::errors::ErrorText;
use self::i18n::Locale;
use crate::{
    AppState,
    library::{BulkRecord, Library},
    model::*,
};
use askama::Template;
use axum::{
    Extension, Router,
    extract::{Form, Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// サービス再起動でも、実行中の保存と完了記録を同じプロセスで共有する。
type PolicyOperations = Mutex<BTreeMap<uuid::Uuid, (&'static str, Instant)>>;
static POLICY_OPERATIONS: OnceLock<PolicyOperations> = OnceLock::new();
fn policy_operations() -> &'static PolicyOperations {
    POLICY_OPERATIONS.get_or_init(Mutex::default)
}
/// 完了済みの操作記録を保持する時間。画面側がこの間に結果を問い合わせる。
const POLICY_OPERATION_TTL: Duration = Duration::from_secs(600);
/// 操作記録の上限件数。実行中の記録は破棄しないため、上限到達時は呼び出し側が拒否する。
const POLICY_OPERATION_LIMIT: usize = 256;
/// 期限切れの完了記録を破棄する。実行中（pending）の記録は結果を書き戻すまで残す。
///
/// 上限到達時の応答（未登録の取消は503、保存開始は409）は呼び出し側ごとに異なるため、
/// ここでは破棄だけを行い、上限判定は `POLICY_OPERATION_LIMIT` を使って呼び出し側で行う。
fn prune_policy_operations(operations: &mut BTreeMap<uuid::Uuid, (&'static str, Instant)>) {
    operations
        .retain(|_, (state, time)| *state == "pending" || time.elapsed() < POLICY_OPERATION_TTL);
}
async fn policy_operation_status(Path(id): Path<String>) -> Response {
    let Ok(id) = uuid::Uuid::parse_str(&id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match policy_operations().lock() {
        Ok(operations) => axum::Json(
            serde_json::json!({"state": operations.get(&id).map_or("unknown", |entry| entry.0)}),
        )
        .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
async fn policy_operation(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(form): Form<Token>,
) -> Response {
    if let Some(response) = request_csrf_error(locale, &state, &headers, &form.csrf) {
        return response;
    }
    let Ok(id) = uuid::Uuid::parse_str(&id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match policy_operations().lock() {
        Ok(mut operations) => {
            prune_policy_operations(&mut operations);
            if !operations.contains_key(&id) {
                if operations.len() >= POLICY_OPERATION_LIMIT {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                // 未受付なら取消を先に確定し、遅れて到着するPOSTを拒否する。
                operations.insert(id, ("cancelled", Instant::now()));
            }
            axum::Json(serde_json::json!({"state": operations[&id].0})).into_response()
        }
        Err(_) => error(
            locale,
            StatusCode::INTERNAL_SERVER_ERROR,
            "保存状態を確認できません。再読み込みしてください。",
        ),
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(index))
        .route("/sources", get(sources))
        .route("/settings", get(settings))
        .route("/settings/language", post(set_language))
        .route("/settings/codex", post(set_codex_enabled))
        .route("/settings/entries/overwrite", post(overwrite_entries))
        .route(
            "/settings/policy-operations/{id}",
            get(policy_operation_status).post(policy_operation),
        )
        .route("/settings/updates/check", post(check_update))
        .route("/settings/updates/install", post(install_update))
        .route("/settings/updates/auto", post(set_auto_update))
        .route("/sources/add", post(add_source))
        .route("/sources/name", post(set_source_name))
        .route("/sources/remove", post(remove_source))
        .route("/sources/location", post(relocate_source))
        .route("/sources/directory", post(set_directory))
        .route("/dialog/folder", post(pick_folder))
        .route("/scan", post(scan))
        .route("/bulk", post(bulk))
        .route("/bulk/undo", post(undo_bulk))
        .route("/settings/search-only", post(set_search_only))
        .route("/missing/forget", post(forget_missing))
        .route("/repositories/bulk", post(repository_bulk))
        .route("/skills/new", get(new_skill))
        .route("/skills/create", post(create))
        .route("/skills/{id}", get(detail))
        .route("/skills/{id}/content", post(save))
        .route("/skills/{id}/metadata", post(metadata))
        .route("/skills/{id}/codex", post(set_codex_policy))
        .route("/skills/{id}/published", post(set_published))
        .route("/skills/{id}/restore", post(restore))
        .route("/preview", post(preview))
        .route("/assets/{name}", get(asset))
        .route("/favicon.ico", get(favicon))
        .layer(middleware::from_fn(i18n::localize))
}
#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage {
    locale: Locale,
    csrf: String,
    version: &'static str,
    /// Setup版（Velopack）のときだけ自動更新の設定を表示する。
    installer: bool,
    /// 自動更新の設定（既定ON）。`installer` が偽のときは使わない。
    auto_update: bool,
    /// 同期先クライアントごとの状態（`SkillClient::ALL` の順）。
    clients: Vec<ClientSyncView>,
    /// 折りたたみ（その他のクライアント）に入れたクライアントの件数（表示用の文字列）。
    hidden_count: String,
    /// 状態の表に1行以上あるか（有効またはエラーありのクライアントがあるか）。
    has_status: bool,
    /// 強制上書きのボタンを出すか（リンク方式で有効なクライアントがあるか）。
    has_link_clients: bool,
    /// 読み取れないフォルダー。同期の停止の警告から、対処できるフォルダー画面へ案内する。
    unavailable_folders: Vec<UnavailableFolder>,
    folder_nav: FolderNav,
    /// 「MCP検索だけで使う」を選んでいる。
    search_only: bool,
    /// 有効な同期先があり、「MCP検索だけで使う」を変更できないか。
    client_enabled: bool,
}
/// 同期停止の警告から案内する、読み取れないフォルダー1件。
struct UnavailableFolder {
    url: String,
    name: String,
}
/// 走査時に保存した印から、読み取れないフォルダーを集める（ファイルシステムは調べない）。
fn unavailable_folders(sources: &[Source]) -> Vec<UnavailableFolder> {
    sources
        .iter()
        .filter(|source| source.unavailable)
        .map(|source| UnavailableFolder {
            url: folder_url(&source.alias),
            name: source.display_name.clone(),
        })
        .collect()
}
/// 設定画面の同期先1件分。パスは表示用に整形済み。
struct ClientSyncView {
    key: &'static str,
    label: &'static str,
    settings: CodexSyncSettings,
    path: String,
    link_path: String,
    /// 同期先のチェックボックスを折りたたまずに出すか（`client_shown`）。
    shown: bool,
    /// 状態の表に行を出すか（`client_has_status`）。
    status: bool,
}
/// 同期先のチェックボックスを折りたたまずに表示するか。
///
/// このPCで検出したクライアントに加え、有効・生成済みの入口がある・同期エラーがある
/// クライアントは検出の有無にかかわらず必ず表示する（不変条件）。保存フォームは
/// `targets=true` で未送信のクライアントを無効化するため、有効なものを隠すと保存時に
/// 黙って無効化されてしまう。折りたたんだものも同じフォーム内に残り、送信される。
fn client_shown(detected: bool, settings: &CodexSyncSettings) -> bool {
    detected || client_has_status(settings) || settings.exported > 0
}
/// 状態（生成先・リンク先・件数・エラー）を表に出すか。無効で問題のないクライアントは出さない。
fn client_has_status(settings: &CodexSyncSettings) -> bool {
    settings.enabled || !settings.last_error.is_empty()
}
async fn settings(Extension(locale): Extension<Locale>, State(state): State<AppState>) -> Response {
    let result = state
        .run(move |lib| {
            let detected = lib.detected_clients()?;
            let clients = SkillClient::ALL
                .into_iter()
                .map(|client| {
                    let mut settings = lib.client_settings(client)?;
                    settings.last_error = errors::sync_error(locale, &settings.last_error);
                    Ok(ClientSyncView {
                        key: client.key(),
                        label: client.label(),
                        path: display_path(&settings.path),
                        link_path: display_path(&settings.link_path),
                        shown: client_shown(detected.contains(&client), &settings),
                        status: client_has_status(&settings),
                        settings,
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            // Libraryとは別のJSONから読む。読めない場合も既定値（ON）で表示する。
            let auto_update = crate::update::auto::load_settings(lib.data_dir()).auto_update;
            let sources = lib.source_rows()?;
            let folder_nav =
                FolderNav::new(locale, &sources, &lib.saved_repository_groups()?, None);
            Ok((
                clients,
                unavailable_folders(&sources),
                folder_nav,
                auto_update,
                lib.search_only()?,
            ))
        })
        .await;
    match result {
        Ok((clients, unavailable_folders, folder_nav, auto_update, search_only)) => render(
            locale,
            SettingsPage {
                search_only,
                client_enabled: clients.iter().any(|c| c.settings.enabled),
                unavailable_folders,
                folder_nav,
                locale,
                csrf: state.csrf.to_string(),
                version: env!("CARGO_PKG_VERSION"),
                installer: crate::update::auto::INSTALLER_BUILD,
                auto_update,
                hidden_count: clients.iter().filter(|c| !c.shown).count().to_string(),
                has_status: clients.iter().any(|c| c.status),
                has_link_clients: clients
                    .iter()
                    .any(|c| c.settings.enabled && !c.settings.link_path.is_empty()),
                clients,
            },
        ),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct LanguageForm {
    csrf: String,
    language: String,
}
async fn set_language(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<LanguageForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    let Some(language) = Locale::valid_preference(&form.language) else {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "表示言語を選択してください。",
        );
    };
    (
        [(header::SET_COOKIE, locale.set_cookie(language))],
        Redirect::to("/settings"),
    )
        .into_response()
}
/// 同期先の設定フォーム。
///
/// - 新しい画面: `targets=1` と、選んだクライアントのチェックボックス（`codex` / `claude` /
///   `grok` / `cursor` / `copilot` / `devin` = `true`）を送る。未選択のチェックボックスは
///   送られないため、`targets` で「全て未選択」と旧形式を区別する。画面で折りたたんだ
///   クライアントも同じフォーム内にあり、選択状態が送られる。
/// - 旧形式: `enabled` だけを送り、Codexだけを切り替える（他クライアントは変えない）。
#[derive(Deserialize)]
struct CodexSettingsForm {
    csrf: String,
    enabled: Option<bool>,
    #[serde(default)]
    targets: bool,
    #[serde(default)]
    codex: bool,
    #[serde(default)]
    claude: bool,
    #[serde(default)]
    grok: bool,
    #[serde(default)]
    cursor: bool,
    #[serde(default)]
    copilot: bool,
    #[serde(default)]
    devin: bool,
}
impl CodexSettingsForm {
    /// クライアントごとの選択。網羅的なmatchで、クライアントの追加時にフォームの更新漏れを防ぐ。
    fn selected(&self, client: SkillClient) -> bool {
        match client {
            SkillClient::Codex => self.codex,
            SkillClient::Claude => self.claude,
            SkillClient::Grok => self.grok,
            SkillClient::Cursor => self.cursor,
            SkillClient::Copilot => self.copilot,
            SkillClient::Devin => self.devin,
        }
    }
}
async fn set_codex_enabled(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<CodexSettingsForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    let changes = match (form.enabled, form.targets) {
        (Some(enabled), false) => vec![(SkillClient::Codex, enabled)],
        (None, true) => SkillClient::ALL
            .into_iter()
            .map(|client| (client, form.selected(client)))
            .collect(),
        _ => {
            return error(
                locale,
                StatusCode::BAD_REQUEST,
                "同期先を選択してください。",
            );
        }
    };
    match state
        .run_mut(move |lib| lib.set_clients_enabled(&changes))
        .await
    {
        Ok(_) => Redirect::to("/settings#codex").into_response(),
        Err(e) => failure(locale, e),
    }
}
/// 全スキルの入口を強制上書きする（設定画面のボタンからの手動操作だけ）。
async fn overwrite_entries(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<Token>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    // `run_mut` は後で通常同期をもう一度走らせ、削除に失敗した名前の last_error を
    // 「上書きしません」の衝突文で上書きしてしまう。`force_overwrite_entries` は自分で
    // 操作ロックを取って全クライアントを同期するので、`run` で足りる。
    match state.run(|lib| lib.force_overwrite_entries()).await {
        Ok(_) => Redirect::to("/settings#codex").into_response(),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct CodexPolicyForm {
    csrf: String,
    mode: String,
    #[serde(default)]
    operation: String,
}
/// 呼び出し方式の名前に対応する表示名の原文キー。
fn mode_label(mode: &str) -> &'static str {
    match mode {
        "search" => "検索のみ（省コンテキスト）",
        "command" => "コマンド候補のみ",
        "automatic_only" => "自動選択のみ",
        _ => "自動選択＋コマンド候補",
    }
}
#[derive(Deserialize)]
struct SearchOnlyForm {
    csrf: String,
    /// チェックボックス。未チェックだと項目ごと送られない。
    #[serde(default)]
    enabled: bool,
    /// `library` なら保存後に一覧へ戻す。
    #[serde(default, rename = "return")]
    back: String,
}
async fn set_search_only(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
    Query(query): Query<SearchQuery>,
    Query(selection): Query<RepositorySelection>,
    Form(form): Form<SearchOnlyForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    let (scope, source) = (selection.clone(), query.source.clone());
    match state
        .run_mut(move |lib| {
            lib.set_search_only(form.enabled)?;
            folder_is_gone(&lib, &scope, &source)
        })
        .await
    {
        Ok(true) if form.back == "library" => Redirect::to("/").into_response(),
        Ok(false) if form.back == "library" => {
            Redirect::to(&list_url(raw.as_deref(), &selection, &query)).into_response()
        }
        Ok(_) => Redirect::to("/settings#codex").into_response(),
        Err(e) => failure(locale, e),
    }
}
/// フォームの action に付けた一覧条件のURL。条件がなければ全体の一覧。
fn list_url(raw: Option<&str>, selection: &RepositorySelection, query: &SearchQuery) -> String {
    if raw.is_none_or(str::is_empty) {
        "/".into()
    } else {
        repository_page_url(selection, query)
    }
}
async fn set_codex_policy(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SearchQuery>,
    Query(selection): Query<RepositorySelection>,
    headers: HeaderMap,
    Form(form): Form<CodexPolicyForm>,
) -> Response {
    if let Some(response) = request_csrf_error(locale, &state, &headers, &form.csrf) {
        return response;
    }
    let Some(policy) = CodexSkillPolicy::from_mode(&form.mode) else {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "呼び出し方式を選択してください。",
        );
    };
    let key = id.clone();
    let operation = if form.operation.is_empty() {
        None
    } else {
        let Ok(id) = uuid::Uuid::parse_str(&form.operation) else {
            return error(
                locale,
                StatusCode::BAD_REQUEST,
                "保存状態を確認できません。再読み込みしてください。",
            );
        };
        let Ok(mut operations) = policy_operations().lock() else {
            return error(
                locale,
                StatusCode::INTERNAL_SERVER_ERROR,
                "保存状態を確認できません。再読み込みしてください。",
            );
        };
        prune_policy_operations(&mut operations);
        if operations.contains_key(&id) || operations.len() >= POLICY_OPERATION_LIMIT {
            return error(
                locale,
                StatusCode::CONFLICT,
                "保存状態を確認できません。再読み込みしてください。",
            );
        }
        operations.insert(id, ("pending", Instant::now()));
        Some(id)
    };
    let owner = state.clone();
    // HTTPが切断されても保存・同期・完了記録まで実行する。
    // 保存結果と、完了判定に使った同期状態を一緒に返す。同期状態はJSON応答で再利用し、
    // 保存失敗時は読まないため `None` とする。
    let result = tokio::spawn(async move {
        let result = owner
            .run_mut(move |lib| lib.set_codex_policy(&key, policy.automatic, policy.command))
            .await;
        let sync = if result.is_err() {
            None
        } else {
            Some(owner.run(|lib| lib.sync_summary()).await)
        };
        let completion = match &sync {
            None => "failed",
            Some(Ok(sync)) if sync.last_error.is_empty() => "complete",
            Some(Ok(_)) => "sync_failed",
            Some(Err(_)) => "failed",
        };
        if let Some(id) = operation
            && let Ok(mut operations) = policy_operations().lock()
        {
            operations.insert(id, (completion, Instant::now()));
        }
        result.map(|saved| (saved, sync))
    })
    .await;
    match result.unwrap_or_else(|e| Err(e.into())) {
        Ok((_, sync)) if wants_json(&headers) => {
            // 完了判定で読めた同期状態をそのまま返す。読めなかった場合だけ従来どおり
            // 読み直し、2回目に成功すればJSONを返す挙動を保つ。
            let sync = match sync {
                Some(Ok(sync)) => Ok(sync),
                _ => state.run(|lib| lib.sync_summary()).await,
            };
            let search_only = state.run(|lib| lib.search_only()).await;
            match sync.and_then(|sync| Ok((sync, search_only?))) {
                Ok((sync, search_only)) => axum::Json(serde_json::json!({
                    "enabled": sync.enabled,
                    "last_error": errors::sync_error(locale, &sync.last_error),
                    "search_only": search_only,
                }))
                .into_response(),
                Err(e) => failure(locale, e),
            }
        }
        Ok(_) => saved_redirect(&selection, &query, &id, "codex-saved", "codex-saved"),
        Err(e) => failure(locale, e),
    }
}
/// 一覧の「状態」列から送る公開状態のフォーム。`published` は `true` か `false`。
#[derive(Deserialize)]
struct PublishedForm {
    csrf: String,
    published: String,
}
/// `Accept: application/json` を含む要求か（画面のJavaScriptからの保存）。
fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| {
            h.split(',')
                .any(|v| v.trim().starts_with("application/json"))
        })
}
/// 1件の公開状態を切り替える。
///
/// 画面のラジオボタンはJSONで結果を受け取り、失敗時は選択を元に戻して理由を表示する。
/// JavaScriptなしの送信は、使い方の保存と同じく元の一覧の同じ行へ戻す。
/// 公開時の再検証と同期は `Library::set_published` と `run_mut` が行う。
async fn set_published(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SearchQuery>,
    Query(selection): Query<RepositorySelection>,
    headers: HeaderMap,
    Form(form): Form<PublishedForm>,
) -> Response {
    if let Some(response) = request_csrf_error(locale, &state, &headers, &form.csrf) {
        return response;
    }
    let json = wants_json(&headers);
    let published = match form.published.as_str() {
        "true" => true,
        "false" => false,
        _ if json => {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({"error": locale.text("公開状態が不正です。")})),
            )
                .into_response();
        }
        _ => return error(locale, StatusCode::BAD_REQUEST, "公開状態が不正です。"),
    };
    let key = id.clone();
    // `run_mut` は閉包の後で同期を行うため、同期状態は保存の後に読み直す。
    let saved = state
        .run_mut(move |lib| lib.set_published(&key, published))
        .await;
    let result = match saved {
        Ok(()) if json => state
            .run(|lib| Ok((lib.sync_summary()?, lib.search_only()?)))
            .await
            .map(Some),
        Ok(()) => Ok(None),
        Err(e) => Err(e),
    };
    match result {
        Ok(Some((sync, search_only))) => axum::Json(serde_json::json!({
            "published": published,
            "enabled": sync.enabled,
            "last_error": errors::sync_error(locale, &sync.last_error),
            "search_only": search_only,
        }))
        .into_response(),
        Err(e) if json => json_failure(locale, &e),
        Ok(None) => saved_redirect(&selection, &query, &id, "skills-updated", "metadata-saved"),
        Err(e) => failure(locale, e),
    }
}
/// 一覧から送った（検索条件を持つ）場合は同じ一覧の同じ行へ、そうでなければ詳細画面へ戻す。
fn saved_redirect(
    selection: &RepositorySelection,
    query: &SearchQuery,
    id: &str,
    list_message: &str,
    detail_message: &str,
) -> Response {
    if !selection.repository_source.is_empty() || !query.status.is_empty() {
        Redirect::to(&format!(
            "{}&message={list_message}#skill-{}",
            repository_page_url(selection, query),
            encoded(id),
        ))
        .into_response()
    } else {
        redirect(&format!("/skills/{}", encoded(id)), detail_message)
    }
}
async fn check_update(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<Token>,
) -> Response {
    if let Some(response) = update_csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    // Setup版はVelopackの更新元で確認する（間引きは無視）。ZIP版・macOS版は R2（skilvella.kagayoi.com/portable）の latest.json で確認する。
    #[cfg(all(windows, feature = "windows-installer"))]
    let task = crate::update::auto::manual_check;
    #[cfg(not(all(windows, feature = "windows-installer")))]
    let task = crate::update::check;
    match tokio::task::spawn_blocking(task).await {
        Ok(Ok(info)) => axum::Json(info).into_response(),
        Ok(Err(error)) => update_failure(locale, &error),
        Err(error) => update_failure(locale, &error.into()),
    }
}
/// 更新操作は画面のJavaScriptだけが呼ぶため、トークン不一致もJSONで返す。
/// アプリの再起動（更新・再起動操作）でトークンは作り直されるので、開いたままの
/// 古い画面から操作すると不一致になる。`reload` で画面に再読み込みを案内させる。
fn update_csrf_error(locale: Locale, state: &AppState, token: &str) -> Option<Response> {
    (token != state.csrf.as_ref()).then(|| {
        (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({
                "error": locale.text(
                    "操作用トークンが一致しません。画面を再読み込みしてからやり直してください。"
                ),
                "reload": true,
            })),
        )
            .into_response()
    })
}
/// 更新の失敗理由。要約は辞書にある文だけにし（なければ空）、原因の全文は詳細に出す。
fn update_error_text(locale: Locale, error: &anyhow::Error) -> ErrorText {
    let top = error.to_string();
    let full = format!("{error:#}");
    let text = errors::describe(locale, &top);
    let known = text.detail.is_some() || errors::is_japanese(&top);
    ErrorText {
        summary: if known { text.summary } else { String::new() },
        detail: Some(full),
    }
}
fn update_failure(locale: Locale, error: &anyhow::Error) -> Response {
    let text = update_error_text(locale, error);
    (
        StatusCode::BAD_GATEWAY,
        axum::Json(serde_json::json!({"error": text.summary, "detail": text.detail})),
    )
        .into_response()
}
async fn install_update(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<Token>,
) -> Response {
    if let Some(response) = update_csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    // Setup版は取得後にVelopackへ適用を依頼する。応答を返してから通常の終了処理へ進む。
    #[cfg(all(windows, feature = "windows-installer"))]
    let task = crate::update::auto::restart_to_apply;
    #[cfg(not(all(windows, feature = "windows-installer")))]
    let task = || {
        let prepared = crate::update::prepare_install()?;
        crate::update::spawn_installer(prepared)
    };
    match install_then_notify(state.shutdown.clone(), task).await {
        Ok(()) => axum::Json(serde_json::json!({"restarting": true})).into_response(),
        Err(error) => update_failure(locale, &error),
    }
}
/// 更新の適用を依頼し、成功したら終了を通知する。
///
/// 切断でハンドラーの future が破棄されても処理は最後まで走るため、通知も処理と同じ閉包で行う。
async fn install_then_notify(
    shutdown: std::sync::Arc<tokio::sync::Notify>,
    install: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || {
        let result = install();
        match &result {
            Ok(()) => shutdown.notify_one(),
            Err(error) => eprintln!("Update installation failed: {error:#}"),
        }
        result
    })
    .await?
}
#[derive(Deserialize)]
struct AutoUpdateForm {
    csrf: String,
    /// チェックボックス。未チェックだと項目ごと送られないため、欠落はOFFを意味する。
    #[serde(default)]
    auto_update: bool,
}
/// 「起動時に自動で更新する」の保存。Setup版だけが対象で、設定はLibraryではなく
/// データフォルダーの別JSONに保存する。通常のフォームPOSTなのでJavaScriptなしでも動く。
async fn set_auto_update(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<AutoUpdateForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    if !crate::update::auto::INSTALLER_BUILD {
        return error(
            locale,
            StatusCode::NOT_FOUND,
            "この環境では自動更新の設定を利用できません。",
        );
    }
    let data_dir = state.library.data_dir().to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        crate::update::auto::set_auto_update(&data_dir, form.auto_update)
    })
    .await;
    match result {
        Ok(Ok(())) => Redirect::to("/settings#updates").into_response(),
        Ok(Err(e)) => failure(locale, e),
        Err(e) => failure(locale, e.into()),
    }
}
fn render(locale: Locale, t: impl Template) -> Response {
    match t.render() {
        Ok(s) => Html(s).into_response(),
        Err(_) => error(
            locale,
            StatusCode::INTERNAL_SERVER_ERROR,
            "画面を表示できませんでした。再読み込みしてください。",
        ),
    }
}
#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    locale: Locale,
    message: &'a str,
    /// 要約と違うときの原文。
    message_detail: Option<String>,
    not_found: bool,
}
fn error(locale: Locale, status: StatusCode, key: &str) -> Response {
    error_page(locale, status, locale.text(key), None)
}
fn error_page(
    locale: Locale,
    status: StatusCode,
    message: &str,
    detail: Option<String>,
) -> Response {
    error_page_with(locale, status, message, detail, false)
}
fn error_page_with(
    locale: Locale,
    status: StatusCode,
    message: &str,
    message_detail: Option<String>,
    not_found: bool,
) -> Response {
    (
        status,
        Html(
            ErrorPage {
                locale,
                message,
                message_detail,
                not_found,
            }
            .render()
            .unwrap_or_else(|_| locale.text("エラー").into()),
        ),
    )
        .into_response()
}
fn csrf_error(locale: Locale, state: &AppState, token: &str) -> Option<Response> {
    if token == state.csrf.as_ref() {
        None
    } else {
        Some(error(
            locale,
            StatusCode::FORBIDDEN,
            "操作用トークンが一致しません。画面を再読み込みしてからやり直してください。",
        ))
    }
}
/// 画面の非同期要求には、更新操作と同じJSONで再読み込みを案内する。通常のフォーム送信はHTMLのまま。
fn request_csrf_error(
    locale: Locale,
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
) -> Option<Response> {
    if wants_json(headers) {
        update_csrf_error(locale, state, token)
    } else {
        csrf_error(locale, state, token)
    }
}
/// 対象のスキルがDBにない（IDが変わった・フォルダーが外された）場合の判定。
fn is_skill_not_found(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.to_string() == "Skill not found")
}
/// 画面の取得（GET）で対象が無いときだけ404にする。操作（POST）の失敗は従来どおり400。
fn lookup_failure(locale: Locale, e: anyhow::Error) -> Response {
    if is_skill_not_found(&e) {
        return error_page_with(locale, StatusCode::NOT_FOUND, "", None, true);
    }
    failure(locale, e)
}
/// 対象の取得元（フォルダー）がDBにない・無効な場合の判定。
fn is_source_not_found(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.to_string() == "Source not found")
}
const SOURCE_NOT_FOUND: &str =
    "この取得元（フォルダー）は見つかりません。外されたか、別の操作で変更された可能性があります。";
fn failure(locale: Locale, e: anyhow::Error) -> Response {
    if is_skill_not_found(&e) {
        return error_page_with(locale, StatusCode::BAD_REQUEST, "", None, true);
    }
    if is_source_not_found(&e) {
        return error(locale, StatusCode::BAD_REQUEST, SOURCE_NOT_FOUND);
    }
    let (message, detail) = with_detail(locale, "操作できませんでした: {detail}", e);
    error_page(locale, StatusCode::BAD_REQUEST, &message, detail)
}
/// (要約を入れた文, 要約と違うときの原文) を返す。
fn with_detail(locale: Locale, key: &str, error: anyhow::Error) -> (String, Option<String>) {
    with_summary(locale, key, error_detail(locale, &error))
}
/// 文の中で句点が続く位置へ差し込むときは、要約の末尾の句点を落とす。
fn with_summary(locale: Locale, key: &str, text: ErrorText) -> (String, Option<String>) {
    let template = locale.text(key);
    let summary = if template.contains("{detail}。") || template.contains("{detail}.") {
        text.summary.trim_end_matches(['。', '.'])
    } else {
        text.summary.as_str()
    };
    (locale.format(key, &[("detail", summary)]), text.detail)
}
/// 画面とJSONで共通の、利用者向けの失敗理由。
fn error_detail(locale: Locale, error: &anyhow::Error) -> ErrorText {
    let known = |key: &str| ErrorText {
        summary: locale.text(key).to_owned(),
        detail: None,
    };
    // 対象のスキルがない場合は、内部の英語文言（DBの「Query returned no rows」）を出さない。
    if is_skill_not_found(error) {
        known(
            "このスキルは見つかりません。再スキャンでIDが変わったか、フォルダーが外された可能性があります。",
        )
    } else if is_source_not_found(error) {
        known(SOURCE_NOT_FOUND)
    } else {
        errors::describe(locale, &format!("{error:#}"))
    }
}
/// 画面の非同期保存へ返す失敗。
fn json_failure(locale: Locale, error: &anyhow::Error) -> Response {
    let text = error_detail(locale, error);
    (
        StatusCode::BAD_REQUEST,
        axum::Json(serde_json::json!({"error": text.summary, "detail": text.detail})),
    )
        .into_response()
}
/// `CURRENT_TIMESTAMP` の形（UTC）の時刻を `<time datetime>` の値にする。他の形は `None`。
fn utc_datetime(value: &str) -> Option<String> {
    let shape = value.len() == 19
        && value.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            10 => b == b' ',
            13 | 16 => b == b':',
            _ => b.is_ascii_digit(),
        });
    shape.then(|| format!("{}Z", value.replacen(' ', "T", 1)))
}
fn encoded(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            result.push(b as char);
        } else {
            let hex = b"0123456789ABCDEF";
            result.push('%');
            result.push(hex[(b >> 4) as usize] as char);
            result.push(hex[(b & 15) as usize] as char);
        }
    }
    result
}
// message は内部で決まる通知IDと数値だけを含む。表示言語は遷移先のリクエストで決める。
fn redirect(path: &str, message: &str) -> Response {
    // フォルダー表示（`/?source=...`）のように既に条件を持つURLへは `&` で足す。
    let separator = if path.contains('?') { '&' } else { '?' };
    Redirect::to(&format!("{path}{separator}message={message}")).into_response()
}
fn tags(s: &str) -> Vec<String> {
    // 中国語IMEの既定の全角カンマ（U+FF0C）も区切りとして扱う。
    s.split([',', '，', '、', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Notice {
    message: String,
    indexed: usize,
    errors: usize,
    missing: usize,
    updated: Option<usize>,
    skipped: usize,
    /// 一括変更の取り消し記録のID。
    undo: String,
    restored: usize,
    kept: usize,
}
/// 期限切れの取り消しは警告として出す。
const UNDO_EXPIRED: &str = "bulk-undo-expired";
/// 一括変更で指定した内容を、通知用の1行にする。
fn change_list(locale: Locale, record: &BulkRecord) -> String {
    let mut parts = Vec::new();
    match record.published {
        Some(true) => parts.push(locale.text("公開にする").to_owned()),
        Some(false) => parts.push(locale.text("非公開にする").to_owned()),
        None => {}
    }
    if !record.add_tags.is_empty() {
        parts.push(locale.format(
            "タグを追加: {tags}",
            &[("tags", &record.add_tags.join(", "))],
        ));
    }
    if let Some(policy) = &record.codex {
        parts.push(locale.text(mode_label(policy.mode_name())).to_owned());
    }
    parts.join(list_separator(locale))
}
/// 項目を並べるときの区切り。
fn list_separator(locale: Locale) -> &'static str {
    if locale.language() == "ja" {
        "、"
    } else {
        ", "
    }
}
fn changed_text(locale: Locale, record: &BulkRecord) -> String {
    locale.format(
        "{count}件を変更しました: {changes}。",
        &[
            ("count", &record.changed().to_string()),
            ("changes", &change_list(locale, record)),
        ],
    )
}
impl Notice {
    /// 取り消せる一括変更の通知なら、記録のIDを返す。
    fn undo_id(&self) -> Option<uuid::Uuid> {
        matches!(
            self.message.as_str(),
            "skills-updated" | "repositories-updated"
        )
        .then(|| uuid::Uuid::parse_str(&self.undo).ok())
        .flatten()
    }
    fn text(&self, locale: Locale, record: Option<&BulkRecord>) -> String {
        let count = |key: &str, value: usize| locale.format(key, &[("count", &value.to_string())]);
        let key = match self.message.as_str() {
            "codex-saved" => "呼び出し方式を保存しました。同期状態を確認してください。",
            "source-renamed" => "表示名を保存しました。",
            "source-removed" => "登録を解除しました。元のフォルダーとファイルは保持されています。",
            "missing-forgotten" => {
                "不在スキルの登録情報と履歴を削除しました。実ファイルは変更していません。"
            }
            "skills-updated" => match self.updated {
                Some(updated) => {
                    let mut text = match record {
                        Some(record) => changed_text(locale, record),
                        None => count("{count}件を変更しました。", updated),
                    };
                    if self.skipped > 0 {
                        text.push_str(locale.separator());
                        text.push_str(&count("{count}件は対象外でした。", self.skipped));
                    }
                    return text;
                }
                None => "選択したスキルを更新しました。",
            },
            "bulk-undone" => {
                let mut text = count("{count}件を元に戻しました。", self.restored);
                if self.kept > 0 {
                    text.push_str(locale.separator());
                    text.push_str(&count(
                        "{count}件は後から変更されたか読み取れないため、戻していません。",
                        self.kept,
                    ));
                }
                return text;
            }
            UNDO_EXPIRED => "元に戻せる期間を過ぎました。",
            "content-saved" => "SKILL.md を保存しました。",
            "metadata-saved" => "管理情報を保存しました。",
            "history-restored" => "履歴から復元しました。",
            // 同じパスの再作成では以前の公開状態が保たれるため、公開済みとも未公開とも断定しない。
            "skill-created" => {
                "スキルを作成しました。公開状態は一覧または管理情報で確認・変更できます。"
            }
            "scan" | "directory-saved" | "folder-added" | "folder-relocated" => {
                let summary = locale.format(
                    "スキャン完了: {count}件を登録、エラー{errors}件、見つからないスキル{missing}件。",
                    &[("count", &self.indexed.to_string()), ("errors", &self.errors.to_string()), ("missing", &self.missing.to_string())],
                );
                let prefix = match self.message.as_str() {
                    "directory-saved" => locale.text("管理対象フォルダーの設定を保存しました。"),
                    "folder-added" => locale.text("フォルダーを追加しました。"),
                    "folder-relocated" => locale.text("フォルダーの場所を変更しました。"),
                    _ => return summary,
                };
                return format!("{prefix}{}{summary}", locale.separator());
            }
            "repositories-updated" => {
                // 記録があるときは、適用した件数ではなく実際に変わった件数だけを示す。
                if let Some(record) = record {
                    let mut text = changed_text(locale, record);
                    if self.skipped > 0 {
                        text.push_str(locale.separator());
                        text.push_str(&count("{count}件は対象外でした。", self.skipped));
                    }
                    return text;
                }
                return locale.format(
                    "取得元の一括設定: {updated}件更新、{skipped}件対象外。",
                    &[
                        ("updated", &self.updated.unwrap_or_default().to_string()),
                        ("skipped", &self.skipped.to_string()),
                    ],
                );
            }
            // 以前のバージョンが生成したURLの通知も、原文のまま表示する。
            _ => return self.message.clone(),
        };
        locale.text(key).to_owned()
    }
}
/// 上の帯のメニューに出すフォルダーの一覧（`templates/folder_nav.html`）。ライブラリ・設定・詳細・新規作成の画面で使う。
///
/// フォルダー内にGitリポジトリなどの取得元が複数ある場合だけ、取得元を入れ子で示す。
/// 以前は「ライブラリ（取得元）」と「フォルダー」を別画面にしていたが、
/// ライブラリはフォルダーの中身そのものなので、1画面のツリーにまとめている。
struct FolderNav {
    /// 全フォルダーの現在のスキル数（「すべてのスキル」の件数）。
    total: usize,
    /// 「すべてのスキル」を表示中か。
    all_current: bool,
    folders: Vec<FolderNavItem>,
}
struct FolderNavItem {
    url: String,
    path: String,
    name: String,
    unavailable: bool,
    error_count: usize,
    skill_count: usize,
    /// `aria-current` の値。表示中の一覧は `page`、表示中のスキルの所属は `location`。
    current: Option<&'static str>,
    /// 入れ子で示す取得元。フォルダー全体が1つの個人スキル群なら空。
    groups: Vec<FolderNavGroup>,
}
struct FolderNavGroup {
    url: String,
    label: String,
    /// 現在のファイル数。取得元を判定できないときはNone。
    count: Option<usize>,
    current: Option<&'static str>,
}
impl FolderNav {
    /// `current` は表示中のフォルダーまたは取得元のURL。ライブラリ以外の画面ではNone。
    fn new(
        locale: Locale,
        sources: &[Source],
        groups: &[RepositoryGroup],
        current: Option<&str>,
    ) -> Self {
        let folders = sources
            .iter()
            .map(|source| {
                let own = groups
                    .iter()
                    .filter(|g| g.source == source.alias)
                    .collect::<Vec<_>>();
                let nested = own.len() > 1 || own.iter().any(|g| !g.repository.is_empty());
                let url = folder_url(&source.alias);
                FolderNavItem {
                    current: (current == Some(url.as_str())).then_some("page"),
                    url,
                    path: display_path(&source.path),
                    name: source.display_name.clone(),
                    unavailable: source.unavailable,
                    error_count: source.error_count,
                    skill_count: source.skill_count,
                    groups: own
                        .into_iter()
                        .filter(|_| nested)
                        .map(|group| {
                            let url = group_url(group);
                            FolderNavGroup {
                                // 未確認の取得元はフォルダーと同じURLなので、フォルダー側だけを選択中にする。
                                current: (!group.unknown && current == Some(url.as_str()))
                                    .then_some("page"),
                                url,
                                label: group_label(locale, sources, group),
                                count: (!group.unknown).then(|| group.count - group.missing),
                            }
                        })
                        .collect(),
                }
            })
            .collect();
        Self {
            total: sources.iter().map(|s| s.skill_count).sum(),
            all_current: false,
            folders,
        }
    }
    /// 閉じたメニューの見出しに出す警告の文言。読み取れないフォルダーを優先する。
    fn warning(&self) -> Option<&'static str> {
        if self.folders.iter().any(|f| f.unavailable) {
            Some("フォルダーを読み取れません")
        } else if self.folders.iter().any(|f| f.error_count > 0) {
            Some("読み取りエラー・見つからない")
        } else {
            None
        }
    }
    /// 表示中のスキルの所属を、いちばん深い1項目だけに印を付けて示す。
    /// 取得元を入れ子で示していなければフォルダーに付ける。
    fn locate(&mut self, folder: &str, group: Option<&str>) {
        let folder = folder_url(folder);
        let Some(item) = self.folders.iter_mut().find(|item| item.url == folder) else {
            return;
        };
        match item
            .groups
            .iter_mut()
            .find(|nested| Some(nested.url.as_str()) == group && nested.url != folder)
        {
            Some(nested) => nested.current = Some("location"),
            None => item.current = Some("location"),
        }
    }
}
fn group_url(group: &RepositoryGroup) -> String {
    if group.unknown {
        // 取得元を判定できないフォルダーは、警告と対処を示すフォルダー表示へ案内する。
        return folder_url(&group.source);
    }
    repository_url(&group.source, &group.repository)
}
/// 取得元の表示名。リポジトリ外のスキルは「個人スキル」、フォルダー自体が
/// リポジトリなら（`.`）フォルダーの表示名を使う。
fn group_label(locale: Locale, sources: &[Source], group: &RepositoryGroup) -> String {
    if group.unknown {
        locale.text("取得元を確認できません").into()
    } else if group.repository.is_empty() {
        locale.text("個人スキル").into()
    } else if group.repository == "." {
        source_name(sources, &group.source)
    } else {
        group.repository.clone()
    }
}
/// 識別子を付けない表示名。フォルダーの一覧と見出しで使う。
fn source_name(sources: &[Source], alias: &str) -> String {
    sources
        .iter()
        .find(|s| s.alias == alias)
        .map(|s| s.display_name.clone())
        .unwrap_or_else(|| alias.to_owned())
}
#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage {
    locale: Locale,
    csrf: String,
    query: SearchQuery,
    selection: RepositorySelection,
    groups: Vec<RepositoryGroup>,
    reset: String,
    results: SearchResults,
    error_count: usize,
    policies: BTreeMap<String, Option<CodexSkillPolicy>>,
    /// 入口を生成できるスキルの呼び出しコマンド名（id → 入口名）。
    commands: BTreeMap<String, String>,
    /// 呼び出し入口の同期が有効なクライアント。
    clients: Vec<SkillClient>,
    /// 「自動選択のみ」でもコマンドを隠せないクライアント。
    automatic_only_clients: Vec<SkillClient>,
    current_query: String,
    sources: Vec<Source>,
    folder_nav: FolderNav,
    /// 表示中のフォルダー。「すべてのスキル」ではNone。
    folder: Option<Source>,
    /// 表示中の取得元。フォルダー全体の表示ではNone。
    group: Option<RepositoryGroup>,
    directory: DirectorySettings,
    /// 追加に失敗したときに入力欄へ戻すパス。
    add_path: String,
    /// 既定フォルダーの場所を変更するフォームの値と、失敗後に開いておくか。
    directory_path: String,
    directory_editing: bool,
    /// フォルダーの場所を変更するフォームの値と、失敗後に開いておくか。
    relocate_path: String,
    relocate_editing: bool,
    /// 読み取れないフォルダー（同期停止の警告の案内用）。
    unavailable_folders: Vec<UnavailableFolder>,
    codex: CodexSyncSettings,
    message: String,
    /// 通知の要約と違うときの原文。
    message_detail: Option<String>,
    /// 失敗の通知は警告として表示する。
    failed: bool,
    /// 取り消せる一括変更の記録ID。
    undo: Option<uuid::Uuid>,
    /// 「MCP検索だけで使う」を選んでいる（同期先がない警告を出さない）。
    search_only: bool,
    /// 絞り込みの入力候補。
    tag_options: Vec<String>,
    category_options: Vec<String>,
    previous: String,
    next: String,
}
impl IndexPage {
    /// 状態（エラー・不在）の一覧そのものではなく、条件で絞り込んだ一覧か（検索語は除く）。
    fn narrowed(&self) -> bool {
        !self.query.tag.is_empty()
            || !self.query.category.is_empty()
            || !self.query.policy.is_empty()
            || !matches!(self.query.status.as_str(), "present" | "error" | "missing")
            // フォルダー内の状態の絞り込みは、見出しのフォルダー名が指す全件と件数が違う。
            || (self.folder.is_some() && self.query.status != "present")
    }
    /// 検索語・条件・フォルダーで対象を狭めているか。0件でも全体に該当がないとは言えない。
    fn scoped(&self) -> bool {
        !self.query.q.is_empty()
            || !self.query.tag.is_empty()
            || !self.query.category.is_empty()
            || !self.query.policy.is_empty()
            || !self.query.source.is_empty()
            || self.folder.is_some()
    }
    fn filtered(&self) -> bool {
        !self.query.q.is_empty() || self.narrowed() || self.query.status != "present"
    }
    /// 解除リンクを並べるための (条件名, 値, 解除するURL)。
    fn conditions(&self) -> Vec<(&str, String, String)> {
        let text = |key: &'static str| self.locale.text(key);
        let status = match self.query.status.as_str() {
            "all" => "すべて",
            "published" => "公開",
            "unpublished" => "非公開",
            "error" => "エラー",
            "duplicate" => "重複",
            "missing" => "見つからない",
            _ => "",
        };
        let policy = if self.query.policy.is_empty() {
            ""
        } else {
            mode_label(&self.query.policy)
        };
        [
            ("q", "検索", self.query.q.clone()),
            ("tag", "タグ", self.query.tag.clone()),
            ("category", "カテゴリ", self.query.category.clone()),
            (
                "status",
                "状態",
                if status.is_empty() {
                    String::new()
                } else {
                    text(status).to_owned()
                },
            ),
            (
                "policy",
                "呼び出し方式",
                if policy.is_empty() {
                    String::new()
                } else {
                    text(policy).to_owned()
                },
            ),
        ]
        .into_iter()
        .filter(|(_, _, value)| !value.is_empty())
        .map(|(name, label, value)| (text(label), value, self.clear_url(name)))
        .collect()
    }
    /// 読み取りエラーがYAMLヘッダーの行を指しているとき、詳細画面の編集欄で選ぶ行番号。
    fn error_range(&self, error: &str) -> Option<(usize, usize)> {
        crate::library::yaml_error_range(error)
    }
    fn error_text(&self, error: &str) -> ErrorText {
        errors::describe(self.locale, error)
    }
    fn utc_datetime(&self, value: &str) -> Option<String> {
        utc_datetime(value)
    }
    /// 一覧の行に出すパス。名前の繰り返しになる部分は省き、残らなければ出さない。
    fn path_hint<'a>(&self, skill: &'a SkillSummary) -> Option<&'a str> {
        let path = skill.relative_path.as_str();
        if skill.error.is_some() {
            return Some(path);
        }
        let folder = path.strip_suffix("SKILL.md")?.trim_end_matches('/');
        (!folder.is_empty() && folder != skill.name).then_some(folder)
    }
    /// 今の条件を保って1項目だけ置き換えた一覧のURL（先頭ページ）。
    fn url_with(&self, change: impl FnOnce(&mut SearchQuery)) -> String {
        let mut query = self.query.clone();
        query.offset = 0;
        change(&mut query);
        repository_page_url(&self.selection, &query)
    }
    fn tag_url(&self, tag: &str) -> String {
        self.url_with(|query| query.tag = tag.to_owned())
    }
    fn category_url(&self, category: &str) -> String {
        self.url_with(|query| query.category = category.to_owned())
    }
    /// 条件を1つ解除するURL。`name` は `q`・`tag`・`category`・`status`・`policy`。
    fn clear_url(&self, name: &str) -> String {
        self.url_with(|query| match name {
            "q" => query.q.clear(),
            "tag" => query.tag.clear(),
            "category" => query.category.clear(),
            "status" => query.status = "present".into(),
            "policy" => query.policy.clear(),
            _ => {}
        })
    }
    /// このページの先頭と末尾が何件目か（0件なら 0, 0）。
    fn page_range(&self) -> (usize, usize) {
        match self.results.skills.len() {
            0 => (0, 0),
            shown => (self.query.offset + 1, self.query.offset + shown),
        }
    }
    /// 見出しに添える母数（表示中のフォルダー・取得元の現在のファイル数）。
    fn scope_total(&self) -> Option<usize> {
        if self.query.status != "present" {
            return None;
        }
        Some(match (&self.group, &self.folder) {
            (Some(group), _) => group.count - group.missing,
            (None, Some(folder)) => folder.skill_count,
            (None, None) => self.folder_nav.total,
        })
    }
    /// 一覧の行に出す呼び出しコマンド（クライアント名, コマンド）。
    /// 使い方が「検索のみ」の行も返し、表示の切替は画面側（`data-command-visible`）で行う。
    fn skill_commands(&self, id: &str) -> Vec<(String, String)> {
        command_list(self.locale, &self.clients, self.commands.get(id))
    }
    /// 「自動選択のみ」の行に出すコマンド。コマンドを隠せるクライアントは除く。
    fn skill_commands_automatic_only(&self, id: &str) -> Vec<(String, String)> {
        command_list(
            self.locale,
            &self.automatic_only_clients,
            self.commands.get(id),
        )
    }
    fn policy_mode(&self, id: &str) -> &'static str {
        let Some(Some(policy)) = self.policies.get(id) else {
            return "";
        };
        policy.mode_name()
    }
    fn group_value(&self, group: &RepositoryGroup) -> String {
        serde_json::json!({"repository_source": group.source, "repository": group.repository})
            .to_string()
    }
    fn group_url(&self, group: &RepositoryGroup) -> String {
        group_url(group)
    }
    fn folder_url(&self, alias: &str) -> String {
        folder_url(alias)
    }
    /// フォルダーを作成先に選んだ状態で新規作成画面を開くURL。
    fn new_skill_url(&self, alias: &str) -> String {
        format!("/skills/new?source={}", encoded(alias))
    }
    fn group_label(&self, group: &RepositoryGroup) -> String {
        group_label(self.locale, &self.sources, group)
    }
    fn source_label(&self, alias: &str) -> String {
        self.sources
            .iter()
            .find(|s| s.alias == alias)
            .map(Source::label)
            .unwrap_or_else(|| alias.to_owned())
    }
    fn display_path(&self, path: impl AsRef<str>) -> String {
        display_path(path.as_ref())
    }
    /// 取得元ごとの一括設定は、絞り込みのない「すべてのスキル」でだけ表示する。
    fn show_repository_bulk(&self) -> bool {
        !self.scoped() && self.query.status == "present" && !self.groups.is_empty()
    }
}
fn display_path(path: &str) -> String {
    #[cfg(windows)]
    {
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(drive) = path.strip_prefix(r"\\?\") {
            let bytes = drive.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                return drive.to_owned();
            }
        }
    }
    path.to_owned()
}
/// 管理中フォルダー全体を表示するURL。
fn folder_url(alias: &str) -> String {
    format!("/?source={}", encoded(alias))
}
/// 取得元一覧の1リポジトリを開く基本URLを組み立てる。
///
/// 取得元とリポジトリ名はどちらも `encoded` で同じ規則に従ってエンコードする。
/// メッセージや状態などの追加パラメーターは、呼び出し側で `&...` として後ろへ足す。
fn repository_url(source: &str, repository: &str) -> String {
    format!(
        "/?repository_source={}&repository={}",
        encoded(source),
        encoded(repository)
    )
}
/// 検索条件とページ位置を保ったまま一覧を開くURL。
///
/// 取得元を選んでいる場合は従来の `repository_source` 形式、フォルダー全体や
/// 「すべてのスキル」では `source` だけで絞り込む形式にする。
fn repository_page_url(selection: &RepositorySelection, query: &SearchQuery) -> String {
    let policy = if query.policy.is_empty() {
        String::new()
    } else {
        format!("&policy={}", encoded(&query.policy))
    };
    if selection.repository_source.is_empty() {
        return format!(
            "/?q={}&source={}&tag={}&category={}&status={}&offset={}{policy}",
            encoded(&query.q),
            encoded(&query.source),
            encoded(&query.tag),
            encoded(&query.category),
            encoded(&query.status),
            query.offset,
        );
    }
    let page = format!(
        "/?repository_source={}&repository={}&q={}&source={}&tag={}&category={}&status={}&offset={}",
        encoded(&selection.repository_source),
        encoded(&selection.repository),
        encoded(&query.q),
        encoded(&selection.repository_source),
        encoded(&query.tag),
        encoded(&query.category),
        encoded(&query.status),
        query.offset,
    );
    page + &policy
}
/// 一覧画面へ戻すフォームの入力値と通知の付属情報。失敗時に入力をやり直さずに済むよう保持する。
#[derive(Default)]
struct LibraryForms {
    message_detail: Option<String>,
    undo: Option<uuid::Uuid>,
    add_path: String,
    directory_draft: Option<String>,
    relocate_draft: Option<String>,
}
/// 操作の完了通知で戻った先のフォルダーが、別の画面で管理から外されている場合の一覧のURL。
/// 完了した操作を「見つからない」画面で失敗に見せないため、通知だけを残して全体の一覧へ移す。
fn without_list_conditions(raw: &str) -> String {
    const CONDITIONS: [&str; 9] = [
        "repository_source",
        "repository",
        "q",
        "source",
        "tag",
        "category",
        "status",
        "policy",
        "offset",
    ];
    let kept: Vec<&str> = raw
        .split('&')
        .filter(|pair| !CONDITIONS.contains(&pair.split('=').next().unwrap_or_default()))
        .collect();
    format!("/?{}", kept.join("&"))
}
/// 一覧の条件が指すフォルダーが管理から外れているか。
fn folder_is_gone(
    lib: &Library,
    selection: &RepositorySelection,
    source: &str,
) -> anyhow::Result<bool> {
    let alias = if selection.repository_source.is_empty() {
        source
    } else {
        &selection.repository_source
    };
    Ok(!alias.is_empty() && !lib.sources()?.iter().any(|source| source.alias == alias))
}
async fn index(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
    Query(query): Query<SearchQuery>,
    Query(selection): Query<RepositorySelection>,
    Query(notice): Query<Notice>,
) -> Response {
    if !notice.message.is_empty() {
        let (scope, source) = (selection.clone(), query.source.clone());
        match state
            .run(move |lib| folder_is_gone(&lib, &scope, &source))
            .await
        {
            Ok(true) => {
                return Redirect::to(&without_list_conditions(raw.as_deref().unwrap_or_default()))
                    .into_response();
            }
            Ok(false) => {}
            Err(e) => return failure(locale, e),
        }
    }
    let undo = notice
        .undo_id()
        .and_then(|id| state.bulk_undo.get(id).map(|record| (id, record)));
    let message = notice.text(locale, undo.as_ref().map(|(_, record)| record.as_ref()));
    library_page(
        locale,
        &state,
        query,
        selection,
        message,
        notice.message == UNDO_EXPIRED,
        LibraryForms {
            undo: undo.map(|(id, _)| id),
            ..Default::default()
        },
    )
    .await
}
async fn library_page(
    locale: Locale,
    state: &AppState,
    mut query: SearchQuery,
    selection: RepositorySelection,
    message: String,
    failed: bool,
    forms: LibraryForms,
) -> Response {
    if query.status.is_empty() {
        query.status = "present".into();
    }
    query.limit = 50;
    if CodexSkillPolicy::from_mode(&query.policy).is_none() {
        query.policy.clear();
    }
    if !selection.repository_source.is_empty() {
        query.source = selection.repository_source.clone();
    }
    let mut q = query.clone();
    let scope = selection.clone();
    match state
        .run(move |lib| {
            let (groups, error_count) = lib.repository_groups_with_error_count()?;
            let search = |q: SearchQuery| {
                if scope.repository_source.is_empty() {
                    lib.search(q, false)
                } else {
                    lib.search_repository_with_groups(q, scope.clone(), &groups)
                }
            };
            let mut results = search(q.clone())?;
            // 一括変更や取り消しで件数が減り、ページが範囲外になったら最終ページを出す。
            if results.total > 0 && q.offset >= results.total {
                q.offset = (results.total - 1) / q.limit * q.limit;
                results = search(q.clone())?;
            }
            let ids = results
                .skills
                .iter()
                .map(|skill| skill.id.clone())
                .collect::<Vec<_>>();
            let policies = lib.codex_policies(&ids)?;
            let commands = (lib.skill_commands(&ids)?, lib.enabled_clients()?);
            Ok((
                (results, q.offset),
                groups,
                policies,
                commands,
                lib.sources()?,
                lib.sync_summary()?,
                error_count,
                lib.directory_settings()?,
                (lib.search_only()?, lib.facets()?),
            ))
        })
        .await
    {
        Ok((
            (results, offset),
            groups,
            policies,
            (commands, clients),
            sources,
            mut codex,
            error_count,
            directory,
            (search_only, (tag_options, category_options)),
        )) => {
            codex.last_error = errors::sync_error(locale, &codex.last_error);
            query.offset = offset;
            let automatic_only_clients = clients
                .iter()
                .copied()
                .filter(|client| !client.hides_automatic_only_command())
                .collect::<Vec<_>>();
            let reset = if !selection.repository_source.is_empty() {
                repository_url(&selection.repository_source, &selection.repository)
            } else if !query.source.is_empty() {
                folder_url(&query.source)
            } else {
                "/".into()
            };
            let page_url = |offset| {
                let mut page = query.clone();
                page.offset = offset;
                repository_page_url(&selection, &page)
            };
            let current_query = page_url(query.offset).trim_start_matches("/?").to_owned();
            let previous = if query.offset > 0 {
                page_url(query.offset.saturating_sub(50))
            } else {
                String::new()
            };
            let next = if query.offset.saturating_add(50) < results.total {
                page_url(query.offset.saturating_add(50))
            } else {
                String::new()
            };
            let folder = sources.iter().find(|s| s.alias == query.source).cloned();
            // 登録のないフォルダーの指定は、全体の一覧に見せかけない。
            // 場所の変更に失敗した再表示だけは、入力と理由を残すため一覧のまま出す。
            if folder.is_none()
                && !query.source.is_empty()
                && selection.repository_source.is_empty()
                && forms.relocate_draft.is_none()
            {
                return error(locale, StatusCode::NOT_FOUND, SOURCE_NOT_FOUND);
            }
            let group = groups
                .iter()
                .find(|g| {
                    !selection.repository_source.is_empty()
                        && g.source == selection.repository_source
                        && g.repository == selection.repository
                })
                .cloned();
            let current = group
                .as_ref()
                .map(group_url)
                .or_else(|| folder.as_ref().map(|f| folder_url(&f.alias)));
            let mut folder_nav = FolderNav::new(locale, &sources, &groups, current.as_deref());
            folder_nav.all_current = folder.is_none() && query.status == "present";
            let relocate_editing = forms.relocate_draft.is_some();
            // 古い場所は入力の助けにならないため、失敗後の入力値だけを戻す。
            let relocate_path = forms.relocate_draft.unwrap_or_default();
            let unavailable_folders = unavailable_folders(&sources);
            let directory_editing = forms.directory_draft.is_some();
            let directory_path = forms
                .directory_draft
                .unwrap_or_else(|| directory.path.clone());
            render(
                locale,
                IndexPage {
                    locale,
                    csrf: state.csrf.to_string(),
                    query,
                    selection,
                    groups,
                    reset,
                    results,
                    error_count,
                    policies,
                    commands,
                    clients,
                    automatic_only_clients,
                    current_query,
                    sources,
                    folder_nav,
                    folder,
                    group,
                    directory,
                    add_path: forms.add_path,
                    directory_path,
                    directory_editing,
                    relocate_path,
                    relocate_editing,
                    unavailable_folders,
                    codex,
                    message,
                    message_detail: forms.message_detail,
                    failed,
                    undo: forms.undo,
                    search_only,
                    tag_options,
                    category_options,
                    previous,
                    next,
                },
            )
        }
        Err(e) => failure(locale, e),
    }
}
/// 旧「フォルダー」画面のURL。ブックマークや以前の通知リンクを一覧へ転送する。
async fn sources(axum::extract::RawQuery(query): axum::extract::RawQuery) -> Response {
    match query {
        Some(query) if !query.is_empty() => Redirect::to(&format!("/?{query}")).into_response(),
        _ => Redirect::to("/").into_response(),
    }
}
#[derive(Deserialize)]
struct SourceNameForm {
    csrf: String,
    alias: String,
    display_name: String,
}
async fn set_source_name(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<SourceNameForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    let alias = form.alias.clone();
    match state
        .run_mut(move |lib| lib.set_source_display_name(&form.alias, &form.display_name))
        .await
    {
        Ok(()) => redirect(&folder_url(&alias), "source-renamed"),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct DirectoryForm {
    csrf: String,
    mode: String,
    #[serde(default)]
    path: String,
}
async fn set_directory(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<DirectoryForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    let mode = form.mode.clone();
    let path = form.path.trim().to_owned();
    match state
        .run_mut(move |library| {
            let report = library.set_directory(&mode, &path)?;
            // 切断でハンドラーが破棄されても監視の更新が届くよう、成功した直後に通知する。
            library.rescan.notify_one();
            Ok((report, library.directory_settings()?.source_alias))
        })
        .await
    {
        Ok((report, alias)) => {
            let target = if alias.is_empty() {
                "/".to_owned()
            } else {
                folder_url(&alias)
            };
            redirect(&target, &scan_notice("directory-saved", report))
        }
        Err(error) => {
            let current = state
                .run(|lib| lib.directory_settings())
                .await
                .map(|d| d.source_alias)
                .unwrap_or_default();
            let (message, message_detail) = folder_error_text(
                locale,
                "設定を変更できませんでした: {detail}。以前の設定は保持されています。",
                error,
            );
            library_page(
                locale,
                &state,
                SearchQuery {
                    source: current,
                    ..Default::default()
                },
                RepositorySelection::default(),
                message,
                true,
                LibraryForms {
                    message_detail,
                    directory_draft: Some(form.path.trim().to_owned()),
                    ..Default::default()
                },
            )
            .await
        }
    }
}
#[derive(Deserialize)]
struct SourceForm {
    csrf: String,
    /// 旧来の明示識別子。現在の画面は送らず、フォルダー名から自動で採番する。
    #[serde(default)]
    alias: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    action: String,
}
/// フォルダー登録の失敗を、原因と対処が分かる翻訳済みの文言にする。
fn folder_error_text(
    locale: Locale,
    fallback: &str,
    error: anyhow::Error,
) -> (String, Option<String>) {
    let message = match error.downcast_ref::<FolderError>() {
        Some(FolderError::AlreadyRegistered { name }) => locale.format(
            "このフォルダーは「{name}」として管理中です。",
            &[("name", name)],
        ),
        Some(FolderError::Overlaps { name, path }) => locale.format(
            "「{name}」（{path}）と親子関係にあるため追加できません。同じスキルを二重に読み込まないよう、どちらか一方だけを管理してください。",
            &[("name", name), ("path", &display_path(path))],
        ),
        Some(FolderError::RelocationTargetManaged { name }) => locale.format(
            "この場所は「{name}」として管理中です。移動先に使うには、先に「{name}」を管理から外してください。",
            &[("name", name)],
        ),
        Some(FolderError::OverlapsData) => locale
            .text("Skilvellaのデータフォルダーと重なるフォルダーは追加できません。")
            .to_owned(),
        None => return with_detail(locale, fallback, error),
    };
    (message, None)
}
async fn add_source(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(f): Form<SourceForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    if !matches!(f.action.as_str(), "" | "register") {
        return error(locale, StatusCode::BAD_REQUEST, "登録方法が不正です。");
    }
    let alias = f.alias.trim().to_owned();
    let path = f.path.trim().to_owned();
    let result = if path.is_empty() {
        Err(anyhow::anyhow!(
            locale.text("フォルダーを選んでください。").to_owned()
        ))
    } else {
        state
            .run_mut(move |lib| {
                let path = std::path::Path::new(&path);
                let added = if alias.is_empty() {
                    lib.add_folder(path)?
                } else {
                    let report = lib.add_source(&alias, path)?;
                    (alias, report)
                };
                lib.rescan.notify_one();
                Ok(added)
            })
            .await
    };
    match result {
        Ok((alias, report)) => redirect(&folder_url(&alias), &scan_notice("folder-added", report)),
        Err(e) => {
            let (message, message_detail) =
                folder_error_text(locale, "登録できませんでした: {detail}", e);
            library_page(
                locale,
                &state,
                SearchQuery::default(),
                RepositorySelection::default(),
                message,
                true,
                LibraryForms {
                    message_detail,
                    add_path: f.path.trim().to_owned(),
                    ..Default::default()
                },
            )
            .await
        }
    }
}
async fn remove_source(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(f): Form<SourceForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    match state
        .run_mut(move |lib| {
            lib.remove_source(&f.alias)?;
            lib.rescan.notify_one();
            Ok(())
        })
        .await
    {
        Ok(_) => redirect("/", "source-removed"),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct LocationForm {
    csrf: String,
    alias: String,
    #[serde(default)]
    path: String,
}
/// 管理中フォルダーの登録の場所だけを付け替える（ファイルは移動しない）。
///
/// 識別子を保つため、公開状態・使い方・履歴は引き継がれる。失敗時はフォルダー画面へ戻し、
/// 入力した場所を保持する。
async fn relocate_source(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(form): Form<LocationForm>,
) -> Response {
    if let Some(response) = csrf_error(locale, &state, &form.csrf) {
        return response;
    }
    let path = form.path.trim().to_owned();
    let alias = form.alias.clone();
    let result = if path.is_empty() {
        Err(anyhow::anyhow!(
            locale.text("フォルダーを選んでください。").to_owned()
        ))
    } else {
        state
            .run_mut(move |lib| {
                let report = lib.relocate_source(&alias, std::path::Path::new(&path))?;
                lib.rescan.notify_one();
                Ok(report)
            })
            .await
    };
    match result {
        Ok(report) => redirect(
            &folder_url(&form.alias),
            &scan_notice("folder-relocated", report),
        ),
        Err(error) => {
            let (message, message_detail) = folder_error_text(
                locale,
                "場所を変更できませんでした: {detail}。以前の設定は保持されています。",
                error,
            );
            library_page(
                locale,
                &state,
                SearchQuery {
                    source: form.alias,
                    ..Default::default()
                },
                RepositorySelection::default(),
                message,
                true,
                LibraryForms {
                    message_detail,
                    relocate_draft: Some(form.path.trim().to_owned()),
                    ..Default::default()
                },
            )
            .await
        }
    }
}
/// 「参照…」ボタンから、OS標準のフォルダー選択ダイアログを開く。
///
/// 選ばれたパスを返すだけで、登録や変更は行わない（登録は従来のフォームPOSTで行う）。
/// デスクトップのない環境では `unsupported` を返し、画面側はパスの直接入力へ切り替える。
async fn pick_folder(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<Token>,
) -> Response {
    if let Some(response) = request_csrf_error(locale, &state, &headers, &form.csrf) {
        return response;
    }
    let title = locale.text("スキルフォルダーを選択").to_owned();
    // 終了・再起動を妨げないよう、ダイアログは切り離したスレッドで開いて非同期に待つ。
    match crate::dialog::pick_folder_async(title).await {
        Ok(crate::dialog::Picked::Folder(path)) => {
            axum::Json(serde_json::json!({"path": display_path(&path.to_string_lossy())}))
                .into_response()
        }
        Ok(crate::dialog::Picked::Cancelled) => {
            axum::Json(serde_json::json!({"cancelled": true})).into_response()
        }
        Ok(crate::dialog::Picked::Busy) => (
            StatusCode::CONFLICT,
            axum::Json(serde_json::json!({"busy": true})),
        )
            .into_response(),
        Ok(crate::dialog::Picked::Unsupported) => (
            StatusCode::NOT_IMPLEMENTED,
            axum::Json(serde_json::json!({"unsupported": true})),
        )
            .into_response(),
        Err(error) => {
            // 開けなかった理由はログに残し、画面はパスの直接入力へ切り替える。
            eprintln!("Folder dialog failed: {error:#}");
            (
                StatusCode::NOT_IMPLEMENTED,
                axum::Json(serde_json::json!({"unsupported": true})),
            )
                .into_response()
        }
    }
}
#[derive(Deserialize)]
struct Token {
    csrf: String,
}
fn scan_notice(id: &str, r: ScanReport) -> String {
    format!(
        "{id}&indexed={}&errors={}&missing={}",
        r.indexed, r.errors, r.missing
    )
}
#[derive(Deserialize)]
struct RepositoryToken {
    csrf: String,
    #[serde(flatten)]
    selection: RepositorySelection,
    /// フォルダー全体を表示中の場合のフォルダー識別子。操作後に同じ表示へ戻す。
    #[serde(default)]
    source: String,
}
fn repository_redirect(selection: &RepositorySelection, source: &str, message: &str) -> Response {
    if selection.repository_source.is_empty() {
        if source.is_empty() {
            redirect("/", message)
        } else {
            redirect(&folder_url(source), message)
        }
    } else {
        // メッセージは既存どおりエンコードせずに付け足す（呼び出し側が固定文字列を渡す）。
        Redirect::to(&format!(
            "{}&message={message}",
            repository_url(&selection.repository_source, &selection.repository)
        ))
        .into_response()
    }
}
async fn scan(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(f): Form<RepositoryToken>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    match state
        .run_mut(|lib| {
            let report = lib.scan()?;
            lib.rescan.notify_one();
            Ok(report)
        })
        .await
    {
        Ok(r) => repository_redirect(&f.selection, &f.source, &scan_notice("scan", r)),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct BulkForm {
    csrf: String,
    #[serde(flatten)]
    selection: RepositorySelection,
    #[serde(default)]
    source: String,
    #[serde(default)]
    selected: String,
    #[serde(default)]
    published: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    codex_mode: String,
    /// `all` なら `selected` ではなく、action の一覧条件に一致する全件を対象にする。
    #[serde(default)]
    scope: String,
    /// `scope=all` のとき、画面に表示していた総数。
    expected: Option<usize>,
}
#[derive(Deserialize)]
struct ForgetMissingForm {
    csrf: String,
    expected: usize,
    #[serde(flatten)]
    selection: RepositorySelection,
    #[serde(default)]
    source: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    policy: String,
}
async fn forget_missing(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(f): Form<ForgetMissingForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    let selection = f.selection.clone();
    let query = SearchQuery {
        q: f.q,
        tag: f.tag,
        category: f.category,
        source: f.source.clone(),
        policy: f.policy,
        ..Default::default()
    };
    match state
        .run_mut(move |lib| lib.forget_missing(query, selection, f.expected))
        .await
    {
        Ok(_) => {
            let list = if f.selection.repository_source.is_empty() && !f.source.is_empty() {
                folder_url(&f.source)
            } else {
                repository_url(&f.selection.repository_source, &f.selection.repository)
            };
            let target = format!("{list}&status=missing");
            Redirect::to(&format!("{target}&message=missing-forgotten")).into_response()
        }
        Err(e) => failure(locale, e),
    }
}
fn bulk_settings(
    published: &str,
    mode: &str,
) -> Result<(Option<bool>, Option<CodexSkillPolicy>), &'static str> {
    let published = match published {
        "true" => Some(true),
        "false" => Some(false),
        "" => None,
        _ => return Err("公開状態が不正です。"),
    };
    let codex = if mode.is_empty() {
        None
    } else {
        Some(CodexSkillPolicy::from_mode(mode).ok_or("呼び出し方式を選択してください。")?)
    };
    Ok((published, codex))
}

/// 一覧の一括変更。action の一覧条件があれば同じ一覧へ戻り、取り消しのボタンを出す。
async fn bulk(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
    Query(query): Query<SearchQuery>,
    Query(list): Query<RepositorySelection>,
    Form(f): Form<BulkForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    let ids: Vec<String> = f
        .selected
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    let listed = raw.as_deref().is_some_and(|raw| !raw.is_empty());
    let all = f.scope == "all";
    // 全件指定は条件を action から取るため、条件のない送信では対象を決めない。
    let expected = match (all, f.expected) {
        (true, Some(expected)) if listed => Some(expected),
        (false, _) if f.scope.is_empty() => None,
        _ => {
            return error(
                locale,
                StatusCode::BAD_REQUEST,
                "対象件数が変わりました。再読み込みしてください。",
            );
        }
    };
    if expected.is_none() && ids.is_empty() {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "スキルを1件以上選んでください。ブラウザーでJavaScriptを有効にしてください。",
        );
    }
    let (published, codex) = match bulk_settings(&f.published, &f.codex_mode) {
        Ok(settings) => settings,
        Err(message) => return error(locale, StatusCode::BAD_REQUEST, message),
    };
    let add_tags = tags(&f.tags);
    if published.is_none() && add_tags.is_empty() && codex.is_none() {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "変更する公開状態・追加タグ・呼び出し方式のいずれかを指定してください。",
        );
    }
    let operation = uuid::Uuid::new_v4();
    let records = state.bulk_undo.clone();
    let (q, scope) = (query.clone(), list.clone());
    match state
        .run_mut(move |lib| {
            let (record, skipped) = match expected {
                Some(expected) => {
                    lib.bulk_matching(q, scope, expected, published, &add_tags, codex)?
                }
                None => (
                    lib.bulk_settings_recorded(&ids, published, &add_tags, codex)?,
                    0,
                ),
            };
            let updated = record.changed();
            records.insert(operation, record);
            Ok((updated, skipped))
        })
        .await
    {
        Ok((updated, skipped)) if listed => Redirect::to(&format!(
            "{}&message=skills-updated&updated={updated}&skipped={skipped}&undo={operation}",
            repository_page_url(&list, &query)
        ))
        .into_response(),
        Ok(_) => repository_redirect(&f.selection, &f.source, "skills-updated"),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct UndoForm {
    csrf: String,
    operation: String,
}
/// 直前の一括変更を元に戻す。期限切れ・二重送信・再起動後は記録がない扱いにする。
async fn undo_bulk(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
    Query(query): Query<SearchQuery>,
    Query(list): Query<RepositorySelection>,
    Form(f): Form<UndoForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    let records = state.bulk_undo.clone();
    let result = match uuid::Uuid::parse_str(&f.operation) {
        Ok(id) => {
            state
                .run_mut(move |lib| {
                    let Some(entry) = records.take(id) else {
                        return Ok(None);
                    };
                    match lib.undo_bulk(&entry.2) {
                        Ok(counts) => Ok(Some(counts)),
                        Err(e) => {
                            records.put_back(entry);
                            Err(e)
                        }
                    }
                })
                .await
        }
        Err(_) => Ok(None),
    };
    let target = list_url(raw.as_deref(), &list, &query);
    match result {
        Ok(Some((restored, kept))) => redirect(
            &target,
            &format!("bulk-undone&restored={restored}&kept={kept}"),
        ),
        Ok(None) => redirect(&target, UNDO_EXPIRED),
        Err(e) => failure(locale, e),
    }
}
// 重複する selected は保持し、単一フィールドの重複や未知のキーは拒否する。
async fn repository_bulk(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Scope {
        repository_source: String,
        repository: String,
    }
    let mut csrf = None;
    let mut published = None;
    let mut mode = None;
    let mut selections = Vec::new();
    for (key, value) in fields {
        let slot = match key.as_str() {
            "csrf" => &mut csrf,
            "published" => &mut published,
            "codex_mode" => &mut mode,
            "selected" => {
                let Ok(scope) = serde_json::from_str::<Scope>(&value) else {
                    return error(locale, StatusCode::BAD_REQUEST, "取得元の選択が不正です。");
                };
                if scope.repository_source.is_empty() {
                    return error(locale, StatusCode::BAD_REQUEST, "取得元の選択が不正です。");
                }
                selections.push(RepositorySelection {
                    repository_source: scope.repository_source,
                    repository: scope.repository,
                });
                continue;
            }
            _ => {
                return error(
                    locale,
                    StatusCode::BAD_REQUEST,
                    "取得元の一括設定が不正です。",
                );
            }
        };
        if slot.replace(value).is_some() {
            return error(
                locale,
                StatusCode::BAD_REQUEST,
                "取得元の一括設定が不正です。",
            );
        }
    }
    let (Some(csrf), Some(published), Some(mode)) = (csrf, published, mode) else {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "取得元の一括設定が不正です。",
        );
    };
    if let Some(response) = csrf_error(locale, &state, &csrf) {
        return response;
    }
    if selections.is_empty() {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "取得元を1件以上選んでください。",
        );
    }
    let (published, codex) = match bulk_settings(&published, &mode) {
        Ok(settings) => settings,
        Err(message) => return error(locale, StatusCode::BAD_REQUEST, message),
    };
    if published.is_none() && codex.is_none() {
        return error(
            locale,
            StatusCode::BAD_REQUEST,
            "変更する公開状態・呼び出し方式を指定してください。",
        );
    }
    let operation = uuid::Uuid::new_v4();
    let records = state.bulk_undo.clone();
    match state
        .run_mut(move |lib| {
            let (updated, skipped, record) =
                lib.bulk_repository_settings_recorded(&selections, published, codex)?;
            records.insert(operation, record);
            Ok((updated, skipped))
        })
        .await
    {
        Ok((updated, skipped)) => redirect(
            "/",
            &format!("repositories-updated&updated={updated}&skipped={skipped}&undo={operation}"),
        ),
        Err(e) => failure(locale, e),
    }
}
/// 有効なクライアントごとの呼び出しコマンド（クライアント名, コマンド）。
/// Codex以外は同じ `/name` になるため、同じコマンドは1つにまとめて名前を並べる。
fn command_list(
    locale: Locale,
    clients: &[SkillClient],
    name: Option<&String>,
) -> Vec<(String, String)> {
    let Some(name) = name else {
        return Vec::new();
    };
    let mut list: Vec<(Vec<&'static str>, String)> = Vec::new();
    for client in clients {
        let command = client.command(name);
        match list.iter_mut().find(|(_, existing)| *existing == command) {
            Some((labels, _)) => labels.push(client.label()),
            None => list.push((vec![client.label()], command)),
        }
    }
    list.into_iter()
        .map(|(labels, command)| (labels.join(list_separator(locale)), command))
        .collect()
}
/// 派生入口名を、クライアントの組ごとのコマンド列（クライアント名, コマンド一覧）にまとめる。
fn subcommand_list(
    locale: Locale,
    clients: &[SkillClient],
    names: &[String],
) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for name in names {
        for (label, command) in command_list(locale, clients, Some(name)) {
            match groups.iter_mut().find(|(existing, _)| *existing == label) {
                Some((_, commands)) => commands.push(command),
                None => groups.push((label, vec![command])),
            }
        }
    }
    groups
}
#[derive(Template)]
#[template(path = "detail.html")]
struct DetailPage {
    locale: Locale,
    csrf: String,
    codex: CodexSyncSettings,
    source_label: String,
    library_url: String,
    /// スキルの取得元リポジトリを開けるURL（取得できないときはNone）。
    repository_link: Option<String>,
    detail: SkillDetail,
    /// 呼び出しコマンド（クライアント名, コマンド）。入口を生成できない場合は空。
    commands: Vec<(String, String)>,
    /// 分岐スキルのサブコマンドの呼び出しコマンド（クライアント名, コマンド一覧）。
    subcommands: Vec<(String, Vec<String>)>,
    /// 同期先が1つ以上有効か（コマンドがない理由の案内に使う）。
    clients_enabled: bool,
    /// 「自動選択のみ」で、選んだ同期先がすべてコマンドを隠すため表示できないか。
    automatic_only_hidden: bool,
    /// 読み取れないフォルダー（同期停止の警告の案内用）。
    unavailable_folders: Vec<UnavailableFolder>,
    preview: String,
    tag_text: String,
    message: String,
    /// 通知の要約と違うときの原文。
    message_detail: Option<String>,
    dirty: bool,
    /// 上の帯のメニューに出すフォルダー一覧（所属に `aria-current="location"`）。
    folder_nav: FolderNav,
    /// パンくずに出すフォルダー名と、取得元を確認できるときの取得元名。
    folder_name: String,
    origin_label: Option<String>,
}
impl DetailPage {
    /// フォルダーと別の名前の取得元。同じ名前ならパンくずを1段にする。
    fn separate_origin(&self) -> Option<&str> {
        self.origin_label
            .as_deref()
            .filter(|origin| *origin != self.folder_name)
    }
    fn folder_url(&self) -> String {
        folder_url(&self.detail.summary.source)
    }
    /// 読み取りエラーがYAMLヘッダーの行を指しているとき、編集欄で選ぶ行の範囲。
    fn error_range(&self, error: &str) -> Option<(usize, usize)> {
        crate::library::yaml_error_range(error)
    }
    fn error_text(&self, error: &str) -> ErrorText {
        errors::describe(self.locale, error)
    }
    fn utc_datetime(&self, value: &str) -> Option<String> {
        utc_datetime(value)
    }
    fn policy_mode(&self) -> &'static str {
        self.detail.codex_policy.mode_name()
    }
    /// 履歴の理由IDを表示名にする。未知の値は保存された文字列をそのまま表示する。
    fn history_reason<'a>(&self, reason: &'a str) -> &'a str {
        match reason {
            "edit" => self.locale.text("編集"),
            "restore" => self.locale.text("復元"),
            other => other,
        }
    }
}
async fn detail(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(n): Query<Notice>,
) -> Response {
    detail_page(locale, &state, id, (n.text(locale, None), None), None).await
}
#[derive(Template)]
#[template(path = "draft.html")]
struct DraftPage {
    locale: Locale,
    csrf: String,
    id: String,
    content: String,
    revision: String,
    message: String,
    message_detail: Option<String>,
}
async fn detail_page(
    locale: Locale,
    state: &AppState,
    id: String,
    (message, message_detail): (String, Option<String>),
    draft: Option<(String, String)>,
) -> Response {
    let key = id.clone();
    match state
        .run(move |lib| {
            let detail = lib.detail(&key, false)?;
            let source_label = lib.source_label(&detail.summary.source)?;
            let groups = lib.saved_repository_groups()?;
            let selection = Library::repository_selection_in(&groups, &detail.summary);
            let (library_url, repository_link) = match &selection {
                Some(selection) => (
                    repository_url(&selection.repository_source, &selection.repository),
                    lib.repository_url(&selection.repository_source, &selection.repository),
                ),
                None => (folder_url(&detail.summary.source), None),
            };
            let sources = lib.source_rows()?;
            let group = selection.as_ref().and_then(|selection| {
                groups.iter().find(|group| {
                    group.source == selection.repository_source
                        && group.repository == selection.repository
                })
            });
            let origin_label = group.map(|group| group_label(locale, &sources, group));
            let mut folder_nav = FolderNav::new(locale, &sources, &groups, None);
            folder_nav.locate(&detail.summary.source, group.map(group_url).as_deref());
            let folder_name = source_name(&sources, &detail.summary.source);
            let mut codex = lib.sync_summary()?;
            codex.last_error = errors::sync_error(locale, &codex.last_error);
            let clients = lib.enabled_clients()?;
            let names = lib.skill_commands(std::slice::from_ref(&key))?;
            let policy = &detail.codex_policy;
            let shown = clients
                .iter()
                .copied()
                .filter(|client| policy.command || !client.hides_automatic_only_command())
                .collect::<Vec<_>>();
            let commands = if policy.command || policy.automatic {
                command_list(locale, &shown, names.get(&key))
            } else {
                Vec::new()
            };
            let subcommands = if policy.command {
                subcommand_list(locale, &shown, &lib.subcommand_commands(&key)?)
            } else {
                Vec::new()
            };
            let automatic_only_hidden =
                policy.automatic && !policy.command && !clients.is_empty() && shown.is_empty();
            Ok((
                detail,
                source_label,
                codex,
                library_url,
                repository_link,
                commands,
                subcommands,
                !clients.is_empty(),
                automatic_only_hidden,
                unavailable_folders(&sources),
                (folder_nav, folder_name, origin_label),
            ))
        })
        .await
    {
        Ok((
            mut detail,
            source_label,
            codex,
            library_url,
            repository_link,
            commands,
            subcommands,
            clients_enabled,
            automatic_only_hidden,
            unavailable_folders,
            (folder_nav, folder_name, origin_label),
        )) => {
            let dirty = draft.is_some();
            if let Some((content, revision)) = draft {
                detail.content = content;
                detail.revision = revision;
            }
            let preview = markdown(&detail.content);
            let tag_text = detail.summary.tags.join(", ");
            render(
                locale,
                DetailPage {
                    locale,
                    csrf: state.csrf.to_string(),
                    codex,
                    source_label,
                    library_url,
                    repository_link,
                    detail,
                    commands,
                    subcommands,
                    clients_enabled,
                    automatic_only_hidden,
                    unavailable_folders,
                    preview,
                    tag_text,
                    message,
                    message_detail,
                    dirty,
                    folder_nav,
                    folder_name,
                    origin_label,
                },
            )
        }
        Err(e) => match draft {
            Some((content, revision)) => {
                let (latest, latest_detail) =
                    with_detail(locale, "最新内容の取得にも失敗しました: {detail}", e);
                let details = [message_detail, latest_detail]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>();
                render(
                    locale,
                    DraftPage {
                        locale,
                        csrf: state.csrf.to_string(),
                        id,
                        content,
                        revision,
                        message: format!("{message} {latest}"),
                        message_detail: (!details.is_empty()).then(|| details.join(" / ")),
                    },
                )
            }
            None => lookup_failure(locale, e),
        },
    }
}
#[derive(Deserialize)]
struct ContentForm {
    csrf: String,
    content: String,
    revision: String,
}
async fn save(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Form(f): Form<ContentForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    let key = id.clone();
    let content = f.content.clone();
    let revision = f.revision.clone();
    match state.run_mut(move |lib| lib.save_content(&key, &revision, &content)).await {
        Ok(_) => redirect(&format!("/skills/{}", encoded(&id)), "content-saved"),
        Err(e) => detail_page(
            locale, &state, id,
            with_summary(locale, "保存できませんでした: {detail}。下書きは下の編集欄に保持しています。競合時は下書きをコピーしてから「最新版を開く」で最新内容へ統合してください。", errors::keep_draft(locale, error_detail(locale, &e))),
            Some((f.content, f.revision)),
        ).await,
    }
}
#[derive(Deserialize)]
struct MetadataForm {
    csrf: String,
    tags: Option<String>,
    category: Option<String>,
    published: Option<String>,
    /// `true` なら送られた項目だけを更新する（画面の非同期保存）。公開は `true` か `false` で送る。
    /// 指定がなければフォーム全体の送信とみなし、チェックのない公開は非公開にする。
    partial: Option<String>,
}
/// 管理情報（公開・カテゴリ・タグ）を保存する。
///
/// 画面の非同期保存はJSONで保存後の値を受け取り、JavaScriptなしの送信は詳細画面へ戻す。
async fn metadata(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<MetadataForm>,
) -> Response {
    if let Some(r) = request_csrf_error(locale, &state, &headers, &f.csrf) {
        return r;
    }
    let json = wants_json(&headers);
    let key = id.clone();
    let partial = f.partial.as_deref() == Some("true");
    let published = match f.published.as_deref() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => (!partial).then_some(false),
    };
    // 全体の送信では、欠けた文字欄は空にする。
    let names = f
        .tags
        .as_deref()
        .map(tags)
        .or_else(|| (!partial).then(Vec::new));
    let category = f.category.or_else(|| (!partial).then(String::new));
    let saved = state
        .run_mut(move |lib| {
            lib.update_metadata(&key, names.as_deref(), category.as_deref(), published)
        })
        .await;
    let result = match saved {
        Ok(()) if json => {
            let key = id.clone();
            state
                .run(move |lib| {
                    Ok((
                        lib.stored_metadata(&key)?,
                        lib.sync_summary()?,
                        lib.search_only()?,
                    ))
                })
                .await
                .map(Some)
        }
        Ok(()) => Ok(None),
        Err(e) => Err(e),
    };
    match result {
        Ok(Some((metadata, sync, search_only))) => axum::Json(serde_json::json!({
            "published": metadata.published,
            "category": metadata.category,
            "tags": metadata.tags,
            "enabled": sync.enabled,
            "last_error": errors::sync_error(locale, &sync.last_error),
            "search_only": search_only,
        }))
        .into_response(),
        Ok(None) => redirect(&format!("/skills/{}", encoded(&id)), "metadata-saved"),
        Err(e) if json => json_failure(locale, &e),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct RestoreForm {
    csrf: String,
    history_id: i64,
    revision: String,
}
async fn restore(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Form(f): Form<RestoreForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    let key = id.clone();
    match state
        .run_mut(move |lib| lib.restore(&key, f.history_id, &f.revision))
        .await
    {
        Ok(_) => redirect(&format!("/skills/{}", encoded(&id)), "history-restored"),
        Err(e) => {
            detail_page(
                locale,
                &state,
                id,
                with_detail(locale, "復元できませんでした: {detail}", e),
                None,
            )
            .await
        }
    }
}
#[derive(Template)]
#[template(path = "new.html")]
struct NewPage {
    locale: Locale,
    csrf: String,
    sources: Vec<Source>,
    source: String,
    relative_dir: String,
    content: String,
    message: String,
    /// 通知の要約と違うときの原文。
    message_detail: Option<String>,
    /// 失敗の原因の入力欄（`relative_dir`・`content`。見分けられなければ空）と、その理由。
    invalid: &'static str,
    invalid_reason: String,
    folder_nav: FolderNav,
}
/// 作成の失敗を画面へ戻すときの表示内容。
#[derive(Default)]
struct CreateFailure {
    message: String,
    message_detail: Option<String>,
    invalid: &'static str,
    invalid_reason: String,
}
/// 作成の失敗の原因になった入力欄。
fn create_invalid_field(raw: &str) -> &'static str {
    const FOLDER: [&str; 10] = [
        "Invalid relative path",
        "Invalid Windows relative path",
        "Path must stay within its source",
        "Path is excluded from the library",
        "Windows path aliases are forbidden",
        "Parent traversal is forbidden",
        "Path escapes source",
        "Symbolic links are forbidden",
        "Reparse points are forbidden",
        "A skill already exists in this directory",
    ];
    const CONTENT: [&str; 6] = [
        "SKILL.md must start with",
        "Unclosed YAML frontmatter",
        "Frontmatter ",
        "Expected one YAML document",
        "A skill with the same name",
        "Content exceeds 2 MiB",
    ];
    if FOLDER.iter().any(|head| raw.starts_with(head)) {
        "relative_dir"
    } else if raw.starts_with("YAMLヘッダー") || CONTENT.iter().any(|head| raw.starts_with(head))
    {
        "content"
    } else {
        ""
    }
}
/// 新規作成画面の初期値。フォルダー表示から開いた場合はそのフォルダーを選んでおく。
#[derive(Deserialize, Default)]
#[serde(default)]
struct NewSkillQuery {
    source: String,
}
async fn new_skill(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Query(initial): Query<NewSkillQuery>,
) -> Response {
    new_page(
        locale,
        &state,
        initial.source,
        String::new(),
        // 訳文は YAML の値をそのまま書ける文にしている。
        format!(
            "---\nname: new-skill\ndescription: {}\n---\n\n# {}\n\n",
            locale.text("スキルの用途"),
            locale.text("手順")
        ),
        CreateFailure::default(),
    )
    .await
}
async fn new_page(
    locale: Locale,
    state: &AppState,
    source: String,
    relative_dir: String,
    content: String,
    failure_view: CreateFailure,
) -> Response {
    match state
        .run(|lib| Ok((lib.source_rows()?, lib.saved_repository_groups()?)))
        .await
    {
        Ok((sources, groups)) => render(
            locale,
            NewPage {
                locale,
                csrf: state.csrf.to_string(),
                folder_nav: FolderNav::new(locale, &sources, &groups, None),
                sources,
                source,
                relative_dir,
                content,
                message: failure_view.message,
                message_detail: failure_view.message_detail,
                invalid: failure_view.invalid,
                invalid_reason: failure_view.invalid_reason,
            },
        ),
        Err(e) => failure(locale, e),
    }
}
#[derive(Deserialize)]
struct CreateForm {
    csrf: String,
    source: String,
    relative_dir: String,
    content: String,
}
async fn create(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    Form(f): Form<CreateForm>,
) -> Response {
    if let Some(r) = csrf_error(locale, &state, &f.csrf) {
        return r;
    }
    let source = f.source.clone();
    let relative_dir = f.relative_dir.trim().to_owned();
    let dir = relative_dir.clone();
    let content = f.content.clone();
    match state
        .run_mut(move |lib| {
            let id = lib.create_skill(&source, &dir, &content)?;
            lib.rescan.notify_one();
            Ok(id)
        })
        .await
    {
        Ok(id) => redirect(&format!("/skills/{}", encoded(&id)), "skill-created"),
        Err(e) => {
            let invalid = create_invalid_field(&format!("{e:#}"));
            let invalid_reason = if invalid.is_empty() {
                String::new()
            } else {
                error_detail(locale, &e).summary
            };
            let (message, message_detail) =
                with_detail(locale, "作成できませんでした: {detail}", e);
            let failure_view = CreateFailure {
                message,
                message_detail,
                invalid,
                invalid_reason,
            };
            new_page(
                locale,
                &state,
                f.source,
                relative_dir,
                f.content,
                failure_view,
            )
            .await
        }
    }
}
// 生HTMLを無効にし、スキル本文の画像読込とリンク遷移も防ぐ。
fn markdown(content: &str) -> String {
    use comrak::{
        Arena, Options, format_html,
        nodes::{NodeEmph, NodeValue},
        parse_document,
    };
    let arena = Arena::new();
    let mut options = Options::default();
    // 先頭のYAMLヘッダー（front matter）は本文ではないため、描画しない。
    options.extension.front_matter_delimiter = Some("---".to_string());
    options.extension.table = true;
    options.extension.strikethrough = true;
    options.extension.tasklist = true;
    // 生HTMLと危険なURLは出力しない（クレートの既定に頼らない）。
    options.render.r#unsafe = false;
    let root = parse_document(&arena, content, &options);
    for node in root.descendants() {
        let mut data = node.data.borrow_mut();
        match &mut data.value {
            NodeValue::Image(_) | NodeValue::Link(_) => {
                data.value = NodeValue::Emph(NodeEmph::default())
            }
            // 画面の h1 は画面名だけにするため、本文の見出しは1段下げる。
            NodeValue::Heading(heading) => heading.level = (heading.level + 1).min(6),
            _ => {}
        }
    }
    let mut html = String::new();
    if format_html(root, &options, &mut html).is_err() {
        return String::new();
    }
    html
}
#[derive(Deserialize)]
struct PreviewForm {
    csrf: String,
    content: String,
}
async fn preview(
    Extension(locale): Extension<Locale>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<PreviewForm>,
) -> Response {
    if let Some(r) = request_csrf_error(locale, &state, &headers, &f.csrf) {
        return r;
    }
    // 保存層と同じく、改行をLFにした長さで判定する。
    if f.content.len() - f.content.matches("\r\n").count() > 2 * 1024 * 1024 {
        return error(
            locale,
            StatusCode::PAYLOAD_TOO_LARGE,
            "本文は2 MiB以内にしてください。",
        );
    }
    Html(format!(
        "<div class=\"markdown\">{}</div>",
        markdown(&f.content)
    ))
    .into_response()
}
/// 同梱書体のキャッシュ指定。ファイル名に版を含むため、中身が変わらない前提で長く保持させる。
pub(crate) const FONT_CACHE: &str = "public, max-age=31536000, immutable";
fn font(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "ibm-plex-sans-jp-3.0.0-400.woff2" => {
            include_bytes!("../static/fonts/ibm-plex-sans-jp-3.0.0-400.woff2")
        }
        "ibm-plex-sans-jp-3.0.0-500.woff2" => {
            include_bytes!("../static/fonts/ibm-plex-sans-jp-3.0.0-500.woff2")
        }
        "ibm-plex-sans-jp-3.0.0-600.woff2" => {
            include_bytes!("../static/fonts/ibm-plex-sans-jp-3.0.0-600.woff2")
        }
        _ => return None,
    })
}
async fn asset(Path(name): Path<String>) -> Response {
    if let Some(body) = font(&name) {
        return (
            [
                (header::CONTENT_TYPE, "font/woff2"),
                (header::CACHE_CONTROL, FONT_CACHE),
            ],
            body,
        )
            .into_response();
    }
    let (mime, body): (&str, &[u8]) = match name.as_str() {
        "app.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../static/app.css"),
        ),
        "app.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/app.js"),
        ),
        "policy-navigation.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/policy-navigation.js"),
        ),
        "theme.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/theme.js"),
        ),
        "ibm-plex-sans-jp-OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../static/fonts/OFL.txt"),
        ),
        "icon-32.png" => ("image/png", include_bytes!("../static/icons/icon-32.png")),
        "icon-180.png" => ("image/png", include_bytes!("../static/icons/icon-180.png")),
        "icon-512.png" => ("image/png", include_bytes!("../static/icons/icon-512.png")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, mime)], body).into_response()
}
async fn favicon() -> Response {
    (
        [(header::CONTENT_TYPE, "image/x-icon")],
        crate::APP_ICON_ICO,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, time::Duration};
    use tokio::{sync::Notify, time::timeout};

    #[tokio::test]
    async fn install_success_notifies_shutdown_even_if_the_request_is_dropped() {
        let shutdown = Arc::new(Notify::new());
        let (release, released) = std::sync::mpsc::channel::<()>();
        let request = install_then_notify(shutdown.clone(), move || {
            released.recv()?;
            Ok(())
        });
        // 処理の途中で切断された場合と同じく、待つ側の future を破棄する。
        assert!(timeout(Duration::from_millis(50), request).await.is_err());
        release.send(()).unwrap();
        timeout(Duration::from_secs(10), shutdown.notified())
            .await
            .expect("the shutdown notification was lost");
    }

    #[tokio::test]
    async fn failed_install_does_not_notify_shutdown() {
        let shutdown = Arc::new(Notify::new());
        let result = install_then_notify(shutdown.clone(), || anyhow::bail!("failed")).await;
        assert!(result.is_err());
        assert!(
            timeout(Duration::from_millis(50), shutdown.notified())
                .await
                .is_err()
        );
    }

    #[test]
    fn update_failure_keeps_the_cause_in_the_detail_only() {
        let locale = Locale::english();
        let known = anyhow::anyhow!("os cause").context("Cannot read update");
        let text = update_error_text(locale, &known);
        assert_eq!(
            text.summary,
            errors::describe(locale, "Cannot read update").summary
        );
        assert_eq!(text.detail.as_deref(), Some("Cannot read update: os cause"));
        let unknown = anyhow::anyhow!("os cause").context("Download failed");
        let text = update_error_text(locale, &unknown);
        assert_eq!(text.summary, "");
        assert_eq!(text.detail.as_deref(), Some("Download failed: os cause"));
    }
}
