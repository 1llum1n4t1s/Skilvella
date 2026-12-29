use reqwest::{Client, StatusCode, header};
use skilvella::{AppState, library::Library};

mod common;

#[tokio::test]
async fn settings_are_read_only_and_update_actions_require_csrf() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let state = AppState::new(Library::open(&root).unwrap());
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    let base = server.base.clone();
    let response = client
        .get(format!("{base}/settings?check_updates=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("data-language-selector"));
    assert!(body.contains("data-theme-selector"));
    assert!(body.contains(state.csrf.as_ref()));
    assert!(body.contains("data-client-messages"));
    assert!(!body.contains("/assets/i18n.js"));
    for action in ["check", "install"] {
        let url = format!("{base}/settings/updates/{action}");
        assert_eq!(
            client.get(&url).send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        let response = common::form_post(&client, &url)
            .body("csrf=wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        // 画面のJavaScriptが「HTTP 403」ではなく再読み込みの案内を出せるよう、JSONで返す。
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["reload"], true);
        assert!(body["error"].as_str().unwrap().contains("再読み込み"));
    }
    let response = client
        .get(format!("{base}/assets/i18n.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// 自動更新の設定保存はCSRFを要求し、Setup版以外では受け付けない。
/// 設定画面のチェックボックスはSetup版（`windows-installer`）のときだけ表示する。
#[tokio::test]
async fn auto_update_setting_requires_csrf_and_is_installer_only() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let state = AppState::new(Library::open(&root).unwrap());
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    let base = server.base.clone();
    let url = format!("{base}/settings/updates/auto");
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let response = common::form_post(&client, &url)
        .body("csrf=wrong&auto_update=true")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = client
        .get(format!("{base}/settings"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let installer = skilvella::update::auto::INSTALLER_BUILD;
    assert_eq!(body.contains("name=\"auto_update\""), installer);
    let response = common::form_post(&client, &url)
        .body(format!("csrf={}", state.csrf))
        .send()
        .await
        .unwrap();
    if installer {
        // 欠落したチェックボックスはOFF。Libraryとは別のJSONに保存され、再表示へ反映される。
        assert!(response.status().is_redirection() || response.status().is_success());
        let settings = skilvella::update::auto::load_settings(state.library.data_dir());
        assert!(!settings.auto_update);
        let body = client
            .get(format!("{base}/settings"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains("name=\"auto_update\""));
        assert!(
            body.contains("action=\"/settings/updates/auto\" class=\"stack\" data-save-on-change")
        );
        assert!(!body.contains("name=\"auto_update\" value=\"true\" checked"));
    } else {
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!state.library.data_dir().join("app-update.json").exists());
    }
}

#[tokio::test]
async fn initial_html_is_localized_without_javascript() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let source = root.join("skills");
    std::fs::create_dir_all(&source).unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &source).unwrap();
    let id = library
        .create_skill(
            "local",
            "unique-path",
            "---\nname: 設定\ndescription: 日本語の説明\n---\n\n# 保存\n",
        )
        .unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    for (header_value, lang, title) in [
        ("ja", "ja", "設定"),
        ("en-GB", "en", "Settings"),
        ("zh-Hans", "zh-CN", "设置"),
        ("zh-HK", "zh-TW", "設定"),
        ("ko", "ko", "설정"),
        ("es-MX", "es", "Configuración"),
        ("de;q=0.4, fr-CA;q=0.9, en;q=0", "fr", "Paramètres"),
        ("de", "de", "Einstellungen"),
        ("pt-PT", "pt-BR", "Configurações"),
    ] {
        let body = client
            .get(format!("{}/settings", server.base))
            .header(header::ACCEPT_LANGUAGE, header_value)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            body.contains(&format!("<html lang=\"{lang}\">")),
            "{header_value}"
        );
        assert!(
            body.contains(&format!("<title>{title} · Skilvella</title>")),
            "{header_value}"
        );
    }
    let body = client
        .get(format!("{}/skills/{id}", server.base))
        .header(header::ACCEPT_LANGUAGE, "en")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("<title>設定 · Skilvella</title>"));
    assert!(body.contains("日本語の説明"));
    // 本文の見出しは画面の h1 と重ならないよう1段下げる。
    assert!(body.contains("<h2>保存</h2>"));
    assert!(body.contains("unique-path/SKILL.md"));

    // 件数は通知IDと値で引き渡し、遷移先のリクエストで翻訳する。
    let response = common::form_post(
        &common::no_redirect_client(),
        format!("{}/scan", server.base),
    )
    .body(format!("csrf={}", state.csrf))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(location.starts_with("/?message=scan&indexed=1&"));
    let body = client
        .get(format!("{}{location}", server.base))
        .header(header::ACCEPT_LANGUAGE, "en")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("Scan complete: 1 registered, 0 errors, 0 missing skills."));
    assert!(body.contains("<title>Library · Skilvella</title>"));
}

/// 保存時にスキルが消えていても、下書きは保持し、内部の英語文言ではなく専用文言を出す。
#[tokio::test]
async fn draft_page_for_missing_skill_keeps_draft_and_hides_internal_error() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(root.join("skills")).unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &root.join("skills")).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let response = common::form_post(
        &Client::new(),
        format!("{}/skills/no-such-id/content", server.base),
    )
    .header(header::ACCEPT_LANGUAGE, "ja")
    .body(format!(
        "csrf={}&content=DRAFT-BODY&revision=r1",
        state.csrf
    ))
    .send()
    .await
    .unwrap();
    let body = response.text().await.unwrap();
    assert!(body.contains("DRAFT-BODY"));
    assert!(body.contains("このスキルは見つかりません。再スキャンでIDが変わったか、フォルダーが外された可能性があります。"));
    assert!(!body.contains("Query returned no rows"));
    assert!(!body.contains("Skill not found"));

    // 本文の先頭の空行は、HTMLが textarea 直後の改行を1つ捨てても残る。
    for (path, fields) in [
        ("skills/no-such-id/content", "revision=r1"),
        ("skills/create", "source=local&relative_dir=x"),
    ] {
        let body = common::form_post(&Client::new(), format!("{}/{path}", server.base))
            .body(format!(
                "csrf={}&content=%0ALEADING-BLANK&{fields}",
                state.csrf
            ))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains(">\n\nLEADING-BLANK</textarea>"), "{path}");
    }

    // 復元: 履歴もスキルもない場合は、再表示も失敗して404の専用画面になる。
    let response = common::form_post(
        &Client::new(),
        format!("{}/skills/no-such-id/restore", server.base),
    )
    .header(header::ACCEPT_LANGUAGE, "ja")
    .body(format!("csrf={}&history_id=1&revision=r1", state.csrf))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = response.text().await.unwrap();
    assert!(body.contains("このスキルは見つかりません。"));
    assert!(!body.contains("Query returned no rows"));
    assert!(!body.contains("Skill not found"));
    assert!(!body.contains("History entry not found"));

    // 作成: create_skill に「Skill not found」を返す経路はなく、存在しない取得元は
    // 「Source not found」で、スキル用の文言にはしない。
    let response = common::form_post(&Client::new(), format!("{}/skills/create", server.base))
        .header(header::ACCEPT_LANGUAGE, "ja")
        .body(format!(
            "csrf={}&source=nope&relative_dir=x&content=---%0Aname%3A%20x%0Adescription%3A%20y%0A---%0A",
            state.csrf
        ))
        .send()
        .await
        .unwrap();
    let body = response.text().await.unwrap();
    assert!(body.contains("作成できませんでした"));
    assert!(body.contains(
        "この取得元（フォルダー）は見つかりません。外されたか、別の操作で変更された可能性があります。"
    ));
    assert!(!body.contains("このスキルは見つかりません。"));
    assert!(!body.contains("Skill not found"));
    assert!(!body.contains("Source not found"));
    assert!(!body.contains("Query returned no rows"));

    // 本文が原因の失敗は警告として知らせ、本文の欄に印を付ける。新規作成は所属を示さない。
    let body = common::form_post(&Client::new(), format!("{}/skills/create", server.base))
        .header(header::ACCEPT_LANGUAGE, "ja")
        .body(format!(
            "csrf={}&source=local&relative_dir=x&content=no-header",
            state.csrf
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("class=\"notice warning\" role=\"alert\""));
    assert!(body.contains("name=\"content\" aria-invalid=\"true\""));
    assert_eq!(body.matches("aria-invalid=\"true\"").count(), 1);
    assert!(!body.contains("aria-current=\"location\""));
}

/// 存在しない取得元の名前変更は、エラー画面（`failure`）で400と専用文言を返す。
#[tokio::test]
async fn renaming_missing_source_shows_user_facing_message_with_400() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(root.join("skills")).unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &root.join("skills")).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let response = common::form_post(&Client::new(), format!("{}/sources/name", server.base))
        .header(header::ACCEPT_LANGUAGE, "ja")
        .body(format!("csrf={}&alias=nope&display_name=x", state.csrf))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.text().await.unwrap();
    assert!(body.contains(
        "この取得元（フォルダー）は見つかりません。外されたか、別の操作で変更された可能性があります。"
    ));
    assert!(body.contains("class=\"notice danger\""));
    assert!(!body.contains("Source not found"));
    assert!(!body.contains("Query returned no rows"));
}

/// 存在しないスキルのURLは404で、内部の英語文言ではなく利用者向けの文言と戻るボタンを返す。
#[tokio::test]
async fn missing_skill_page_shows_user_facing_message_with_404() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(root.join("skills")).unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &root.join("skills")).unwrap();
    let server = common::HttpServer::start(AppState::new(library)).await;
    for (language, message) in [
        (
            "ja",
            "このスキルは見つかりません。再スキャンでIDが変わったか、フォルダーが外された可能性があります。",
        ),
        (
            "en",
            "This skill was not found. Its ID may have changed after a rescan, or its folder may have been removed.",
        ),
    ] {
        let response = Client::new()
            .get(format!("{}/skills/no-such-id", server.base))
            .header(header::ACCEPT_LANGUAGE, language)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response.text().await.unwrap();
        assert!(body.contains(message), "{language}");
        assert!(body.contains("class=\"notice danger\""), "{language}");
        assert!(
            body.contains("<a class=\"button\" href=\"/\" data-library-link>"),
            "{language}"
        );
        assert!(!body.contains("Query returned no rows"), "{language}");
        assert!(!body.contains("Skill not found"), "{language}");
    }
}

/// 一覧のラジオ（JSON）で存在しないスキルの公開状態を切り替えても、内部の英語文言ではなく
/// HTML経路の失敗画面と同じ利用者向けの文言を `error` に返す。
#[tokio::test]
async fn publication_switch_json_error_hides_internal_text_for_missing_skill() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(root.join("skills")).unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &root.join("skills")).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    for (language, message) in [
        (
            "ja",
            "このスキルは見つかりません。再スキャンでIDが変わったか、フォルダーが外された可能性があります。",
        ),
        (
            "en",
            "This skill was not found. Its ID may have changed after a rescan, or its folder may have been removed.",
        ),
    ] {
        for published in ["true", "false"] {
            let response = common::form_post(
                &Client::new(),
                format!("{}/skills/no-such-id/published", server.base),
            )
            .header(header::ACCEPT_LANGUAGE, language)
            .header(header::ACCEPT, "application/json")
            .body(format!("csrf={}&published={published}", state.csrf))
            .send()
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{language}");
            let body: serde_json::Value = response.json().await.unwrap();
            let error = body["error"].as_str().unwrap();
            assert_eq!(error, message, "{language} {published}");
            assert!(!error.contains("Query returned no rows"), "{language}");
            assert!(!error.contains("Skill not found"), "{language}");
        }
    }
}

#[tokio::test]
async fn language_cookie_requires_csrf_and_is_scoped_to_the_port() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let state = AppState::new(Library::open(&root).unwrap());
    let server = common::HttpServer::start(state.clone()).await;
    let other = common::HttpServer::start(state.clone()).await;
    let client = common::no_redirect_client();
    let url = format!("{}/settings/language", server.base);
    for (origin, csrf, language, status) in [
        (server.base.as_str(), "wrong", "de", StatusCode::FORBIDDEN),
        (
            other.base.as_str(),
            state.csrf.as_ref(),
            "de",
            StatusCode::FORBIDDEN,
        ),
        (
            server.base.as_str(),
            state.csrf.as_ref(),
            "de%3B+Path%3D%2F",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = common::form_post(&client, &url)
            .header(header::ORIGIN, origin)
            .body(format!("csrf={csrf}&language={language}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
    }
    let port = server.base.rsplit_once(':').unwrap().1;
    let fresh = client
        .get(format!("{}/settings", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(fresh.contains(&format!(
        "data-language-cookie=\"skilvella-language-{port}\""
    )));
    for (choice, lang) in [("de", "de"), ("auto", "fr")] {
        let response = common::form_post(&client, &url)
            .header(header::ORIGIN, &server.base)
            .body(format!("csrf={}&language={choice}", state.csrf))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/settings");
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with(&format!("skilvella-language-{port}={choice};")));
        assert!(cookie.contains("SameSite=Lax"));
        let cookie = cookie.split(';').next().unwrap();
        for (base, expected) in [(&server.base, lang), (&other.base, "fr")] {
            let body = client
                .get(format!("{base}/settings"))
                .header(header::ACCEPT_LANGUAGE, "fr")
                .header(header::COOKIE, cookie)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(body.contains(&format!("<html lang=\"{expected}\">")));
            if base == &server.base {
                assert!(!body.contains("data-language-cookie"));
            }
        }
    }
}

const LOCALES: [&str; 8] = ["en", "de", "es", "fr", "ko", "pt-BR", "zh-CN", "zh-TW"];

fn catalog(language: &str) -> std::collections::BTreeMap<String, String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/web/locales")
        .join(format!("{language}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// `{name}` 形式のプレースホルダー名の集合を取り出す。
fn placeholders(text: &str) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    let mut rest = text;
    while let Some((_, token)) = rest.split_once('{') {
        let Some((name, suffix)) = token.split_once('}') else {
            break;
        };
        names.insert(name.to_owned());
        rest = suffix;
    }
    names
}

/// テンプレートが `locale.text("…")` / `locale.format("…")` へ直接渡す文字列リテラルを集める。
fn template_keys() -> std::collections::BTreeSet<String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let mut keys = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "html") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for call in ["locale.text(\"", "locale.format(\""] {
            let mut rest = source.as_str();
            while let Some((_, after)) = rest.split_once(call) {
                // Rust の文字列リテラルと同じく、バックスラッシュのエスケープを解いてキーにする。
                let mut key = String::new();
                let mut chars = after.char_indices();
                let end = loop {
                    let (offset, c) = chars.next().expect("文字列リテラルが閉じている");
                    match c {
                        '"' => break offset,
                        '\\' => key.push(chars.next().expect("エスケープが完結している").1),
                        c => key.push(c),
                    }
                };
                keys.insert(key);
                rest = &after[end..];
            }
        }
    }
    keys
}

/// 辞書は全言語で同じキー・同じプレースホルダーを持ち、空の訳を含まない。
#[test]
fn catalogs_share_keys_and_placeholders() {
    let reference = catalog(LOCALES[0]);
    assert!(!reference.is_empty());
    for language in LOCALES {
        let entries = catalog(language);
        assert!(
            entries.keys().eq(reference.keys()),
            "{language}: キー集合が en と一致しない"
        );
        for (key, value) in &entries {
            assert!(!value.trim().is_empty(), "{language}: 空の訳 {key}");
            assert_eq!(
                placeholders(key),
                placeholders(value),
                "{language}: プレースホルダーが原文と一致しない {key}"
            );
        }
    }
}

/// テンプレートが直接参照する日本語の原文は、すべての辞書に訳がある。
#[test]
fn template_keys_exist_in_every_catalog() {
    let keys = template_keys();
    assert!(keys.len() > 50, "テンプレートのキーを抽出できていない");
    for language in LOCALES {
        let entries = catalog(language);
        for key in &keys {
            assert!(
                entries.contains_key(key),
                "{language}: テンプレートのキーが辞書にない {key}"
            );
        }
    }
}

/// 履歴の理由IDと作成後の通知は、表示言語に合わせた文言で出る。
#[tokio::test]
async fn history_reasons_and_created_notice_are_localized() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let source = root.join("skills");
    std::fs::create_dir_all(&source).unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &source).unwrap();
    let id = library
        .create_skill(
            "local",
            "history-skill",
            "---\nname: history\ndescription: d\n---\n\nfirst\n",
        )
        .unwrap();
    let revision = library.detail(&id, false).unwrap().revision;
    library
        .save_content(
            &id,
            &revision,
            "---\nname: history\ndescription: d\n---\n\nsecond\n",
        )
        .unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    let fetch = |language: &'static str| {
        let url = format!("{}/skills/{id}?message=skill-created", server.base);
        let client = client.clone();
        async move {
            client
                .get(url)
                .header(header::ACCEPT_LANGUAGE, language)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap()
        }
    };
    let ja = fetch("ja").await;
    assert!(ja.contains("<p>編集</p>"));
    assert!(ja.contains("公開状態は一覧または管理情報で確認・変更できます。"));
    assert!(!ja.contains("<p>edit</p>"));
    let en = fetch("en").await;
    assert!(en.contains("<p>Edit</p>"));
    assert!(en.contains("check or change its publication status"));
    let zh = fetch("zh-TW").await;
    assert!(zh.contains("<p>編輯</p>"));
}

// ---- CLI・トレイ・メッセージボックスなど、管理画面の外の文言（`src/locales/`、`skilvella::locale`） ----

const NATIVE_LOCALES: [&str; 8] = ["en", "de", "es", "fr", "ko", "pt-BR", "zh-CN", "zh-TW"];

fn native_catalog(language: &str) -> std::collections::BTreeMap<String, String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/locales")
        .join(format!("{language}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn rust_sources(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_sources(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// コードが `locale::text("…")` / `locale::format("…")` へ直接渡す文字列リテラルを集める。
/// 空白・改行を挟んだ呼び出しも拾う。キーにエスケープは使わない（使うとここで失敗する）。
fn native_keys() -> std::collections::BTreeSet<String> {
    let mut files = Vec::new();
    rust_sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut keys = std::collections::BTreeSet::new();
    for path in files {
        // 辞書の実装自身はテスト用の仮キーを使うため対象外にする。
        if path.file_name().is_some_and(|name| name == "locale.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for call in ["locale::text(", "locale::format("] {
            let mut rest = source.as_str();
            while let Some((_, after)) = rest.split_once(call) {
                rest = after;
                let Some(literal) = after.trim_start().strip_prefix('"') else {
                    continue;
                };
                let end = literal.find('"').expect("文字列リテラルが閉じている");
                let key = &literal[..end];
                assert!(
                    !key.contains('\\'),
                    "{}: キーにエスケープを使わない: {key}",
                    path.display()
                );
                keys.insert(key.to_owned());
            }
        }
    }
    keys
}

/// 辞書は全言語で同じキー・同じプレースホルダーを持ち、空の訳を含まない。
#[test]
fn native_catalogs_share_keys_and_placeholders() {
    let reference = native_catalog(NATIVE_LOCALES[0]);
    assert!(!reference.is_empty());
    for language in NATIVE_LOCALES {
        let entries = native_catalog(language);
        assert!(
            entries.keys().eq(reference.keys()),
            "{language}: キー集合が en と一致しない"
        );
        for (key, value) in &entries {
            assert!(!value.trim().is_empty(), "{language}: 空の訳 {key}");
            assert_eq!(
                placeholders(key),
                placeholders(value),
                "{language}: プレースホルダーが原文と一致しない {key}"
            );
        }
    }
}

/// コードが参照するキーはすべての辞書にあり、どこからも参照されない古いキーは残さない。
#[test]
fn native_keys_match_the_catalogs() {
    let keys = native_keys();
    assert!(keys.len() > 40, "コードのキーを抽出できていない");
    for language in NATIVE_LOCALES {
        let entries = native_catalog(language);
        for key in &keys {
            assert!(
                entries.contains_key(key),
                "{language}: コードのキーが辞書にない {key}"
            );
        }
        for key in entries.keys() {
            assert!(
                keys.contains(key),
                "{language}: コードから参照されない辞書のキー {key}"
            );
        }
    }
}

/// `--help` の言語は SKILVELLA_LANGUAGE が最優先で、未対応の言語は英語になる。
#[test]
fn help_follows_the_language_override() {
    let help = |language: &str, lang_var: &str| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_skilvella"))
            .args(["--data-dir", "explicit-data", "--help"])
            .env("SKILVELLA_LANGUAGE", language)
            // 下位の変数より SKILVELLA_LANGUAGE が優先されることも確かめる。
            .env("LC_ALL", lang_var)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    // 日本語は原文そのまま、他の言語は辞書の訳。
    assert!(help("ja", "de_DE.UTF-8").contains("使い方: skilvella"));
    assert!(help("en", "ja_JP.UTF-8").contains("Usage: skilvella"));
    for (language, expected) in [
        ("zh-CN", native_catalog("zh-CN")["使い方:"].clone()),
        ("zh_TW.UTF-8", native_catalog("zh-TW")["使い方:"].clone()),
        ("ko", native_catalog("ko")["使い方:"].clone()),
        ("es", native_catalog("es")["使い方:"].clone()),
        ("fr", native_catalog("fr")["使い方:"].clone()),
        ("de", native_catalog("de")["使い方:"].clone()),
        ("pt_PT", native_catalog("pt-BR")["使い方:"].clone()),
    ] {
        let text = help(language, "C");
        assert!(
            text.contains(&format!("{expected} skilvella")),
            "{language}"
        );
        assert!(!text.contains("使い方:"), "{language}");
    }
    // 対応外の言語は英語。
    assert!(help("sv_SE", "ja_JP").contains("Usage: skilvella"));
}

/// 引数のエラーも現在の言語で出る。
#[test]
fn unknown_option_error_is_localized() {
    let run = |language: &str| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_skilvella"))
            .arg("--bogus")
            .env("SKILVELLA_LANGUAGE", language)
            .output()
            .unwrap();
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(run("en").contains("Unknown option: --bogus (see --help)"));
    assert!(run("ja").contains("不明なオプション: --bogus（--help を参照）"));
}

#[test]
fn invalid_port_error_is_localized() {
    for port in ["abc", "70000"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_skilvella"))
            .args(["--port", port])
            .env("SKILVELLA_LANGUAGE", "ja")
            .output()
            .unwrap();
        assert!(!output.status.success(), "{port}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("ポート番号が不正です"), "{stderr}");
    }
}

/// 画面の非同期要求のトークン不一致は、更新操作と同じJSONで再読み込みを案内する。
/// 通常のフォーム送信はHTMLのまま。
#[tokio::test]
async fn fetch_requests_get_a_json_reload_notice_for_a_stale_token() {
    let root = common::isolated_root("stale-token");
    let state = AppState::new(Library::open(&root).unwrap());
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    let id = "00000000-0000-0000-0000-000000000000";
    for (path, body) in [
        (
            format!("/skills/{id}/published"),
            "csrf=old&published=true".to_owned(),
        ),
        (format!("/skills/{id}/metadata"), "csrf=old".to_owned()),
        (
            format!("/skills/{id}/codex"),
            "csrf=old&mode=search".to_owned(),
        ),
        (
            format!("/settings/policy-operations/{id}"),
            "csrf=old".to_owned(),
        ),
        ("/dialog/folder".to_owned(), "csrf=old".to_owned()),
        ("/preview".to_owned(), "csrf=old&content=x".to_owned()),
    ] {
        let url = format!("{}{path}", server.base);
        let response = common::form_post(&client, &url)
            .header(header::ACCEPT, "application/json")
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        let json: serde_json::Value = response.json().await.expect(&path);
        assert_eq!(json["reload"], true, "{path}");
        assert!(
            json["error"].as_str().unwrap().contains("再読み込み"),
            "{path}"
        );
        let response = common::form_post(&client, &url)
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        assert!(
            response
                .text()
                .await
                .unwrap()
                .starts_with("<!doctype html>"),
            "{path}"
        );
    }
}

const LANGUAGES: [&str; 9] = [
    "ja", "en", "zh-CN", "zh-TW", "ko", "es", "fr", "de", "pt-BR",
];

/// 本文保存の競合の案内は、句点が重ならず、下書きを失う再読み込みを促さない。
#[tokio::test]
async fn save_conflict_notice_has_single_punctuation_and_no_reload_advice() {
    let root = common::isolated_root("save-conflict");
    std::fs::create_dir_all(root.join("skills/demo")).unwrap();
    std::fs::write(
        root.join("skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: d\n---\nbody\n",
    )
    .unwrap();
    let library = Library::open(&root.join("data")).unwrap();
    library.add_source("local", &root.join("skills")).unwrap();
    let id = library.search(Default::default(), false).unwrap().skills[0]
        .id
        .clone();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    // 詳細の同期停止の欄は、エラーがない間も説明の段落を持つ（非同期保存の失敗で欄だけを出すため）。
    let detail = Client::new()
        .get(format!("{}/skills/{id}", server.base))
        .header(header::ACCEPT_LANGUAGE, "ja")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(detail.contains("<p>同期が停止しています。"));
    for language in LANGUAGES {
        let body = common::form_post(
            &Client::new(),
            format!("{}/skills/{id}/content", server.base),
        )
        .header(header::ACCEPT_LANGUAGE, language)
        .body(format!("csrf={}&content=---%0Aname%3A%20demo%0Adescription%3A%20d%0A---%0Adraft%0A&revision=stale", state.csrf))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
        let notice = body
            .split_once("class=\"notice warning\" role=\"alert\">")
            .expect(language)
            .1;
        let notice = &notice[..notice.find('<').unwrap()];
        assert!(
            !notice.contains("。。") && !notice.contains(".."),
            "{notice}"
        );
        if language == "ja" {
            assert!(!notice.contains("再読み込み"), "{notice}");
        }
    }
}

/// フォルダーの追加で利用者の入力が原因の失敗は、訳した要約を出し、原文は詳細に残す。
#[tokio::test]
async fn folder_input_errors_are_translated_with_the_original_in_detail() {
    let root = common::isolated_root("folder-errors");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let state = AppState::new(Library::open(&root.join("data")).unwrap());
    let server = common::HttpServer::start(state.clone()).await;
    for (path, summary, raw) in [
        (
            root.join("missing").to_string_lossy().into_owned(),
            "The folder was not found.",
            "Source directory does not exist",
        ),
        (
            "relative/folder".to_owned(),
            "Enter the folder as an absolute path.",
            "Directory must be absolute",
        ),
        (
            file.to_string_lossy().into_owned(),
            "The path is not a folder.",
            "Source must be a directory",
        ),
    ] {
        let body = common::form_post(&Client::new(), format!("{}/sources/add", server.base))
            .header(header::ACCEPT_LANGUAGE, "en")
            .body(common::encode_form(&[
                ("csrf", state.csrf.as_ref()),
                ("path", &path),
            ]))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains(summary), "{raw}: {body}");
        assert!(body.contains(raw), "{raw}");
    }
}
