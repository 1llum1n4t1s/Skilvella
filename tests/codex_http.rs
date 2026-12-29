use reqwest::{Client, StatusCode};
use skilvella::{AppState, library::Library};
use std::fs;

mod common;

#[tokio::test]
async fn disconnected_policy_save_remains_observable_until_sync_finishes() {
    let root = common::isolated_root("navigation");
    fs::create_dir_all(root.join("source/one")).unwrap();
    fs::write(
        root.join("source/one/SKILL.md"),
        "---\nname: one\ndescription: Test\n---\nBody\n",
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &root.join("source")).unwrap();
    let id = library.search(Default::default(), false).unwrap().skills[0]
        .id
        .clone();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let operation = uuid::Uuid::new_v4();
    let status_url = format!("{}/settings/policy-operations/{operation}", server.base);
    let client = Client::new();
    let db = rusqlite::Connection::open(root.join("data/library.sqlite3")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let request = common::form_post(&client, format!("{}/skills/{id}/codex", server.base))
        .header("accept", "application/json")
        .body(format!(
            "csrf={}&mode=automatic&operation={operation}",
            state.csrf
        ));
    let pending = tokio::spawn(async move { request.send().await });
    for i in 0..100 {
        let status: serde_json::Value = client
            .get(&status_url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if status["state"] == "pending" {
            break;
        }
        assert!(i < 99, "Save was not registered");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    pending.abort();
    db.execute_batch("ROLLBACK").unwrap();
    for i in 0..100 {
        let status: serde_json::Value = client
            .get(&status_url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if status["state"] == "complete" {
            break;
        }
        assert!(i < 99, "Disconnected save did not finish");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(state.library.codex_policy(&id).unwrap().automatic);
    let response = common::form_post(&client, format!("{}/skills/{id}/codex", server.base))
        .body(format!(
            "csrf={}&mode=search&operation={operation}",
            state.csrf
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(state.library.codex_policy(&id).unwrap().automatic);
    let cancelled = uuid::Uuid::new_v4();
    let status: serde_json::Value = common::form_post(
        &client,
        format!("{}/settings/policy-operations/{cancelled}", server.base),
    )
    .body(format!("csrf={}", state.csrf))
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(status["state"], "cancelled");
    let late = common::form_post(&client, format!("{}/skills/{id}/codex", server.base))
        .body(format!(
            "csrf={}&mode=search&operation={cancelled}",
            state.csrf
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(late.status(), StatusCode::CONFLICT);
    assert!(state.library.codex_policy(&id).unwrap().automatic);
}

#[tokio::test]
async fn codex_forms_validate_requests_and_preserve_modes() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let home = root.join("home");
    let source = root.join("source");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(source.join("example")).unwrap();
    fs::write(
        source.join("example/SKILL.md"),
        "---\nname: example\ndescription: Example skill\n---\nOriginal body\n",
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    library.add_source("test", &source).unwrap();
    let id = library.search(Default::default(), false).unwrap().skills[0]
        .id
        .clone();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let base = server.base.clone();
    let client = common::no_redirect_client();
    let policy_url = format!("{base}/skills/{id}/codex");
    let bulk_url = format!("{base}/bulk");
    let settings_url = format!("{base}/settings/codex");
    let token = state.csrf.to_string();
    let detail_url = format!("{base}/skills/{id}");
    let body = client
        .get(&detail_url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("value=\"search\" selected"));
    assert!(body.contains("呼び出し方式"));
    // 呼び出し方式と管理情報は、値を切り替えたときに送る。保存ボタンはJavaScriptなしのときだけ出す。
    for action in [
        format!("action=\"/skills/{id}/codex\""),
        format!("action=\"/skills/{id}/metadata\""),
    ] {
        let start = body.find(&action).unwrap();
        let form = &body[start..start + body[start..].find("</form>").unwrap()];
        assert!(form.contains("data-save-on-change"), "{action}");
        let button = form.find("<button type=\"submit\"").unwrap();
        let noscript = form.find("<noscript>").unwrap();
        assert!(
            noscript < button && form[button..].contains("</noscript>"),
            "{action}"
        );
    }
    assert!(!state.library.codex_settings().unwrap().enabled);
    assert!(body.contains("設定画面で選んだ同期先へ、同期に成功した場合に適用されます。"));
    assert!(body.contains("href=\"/settings#codex\""));
    for (url, field, value) in [
        (&policy_url, "mode", "command"),
        (&settings_url, "enabled", "true"),
        (&bulk_url, "codex_mode", "command"),
    ] {
        assert_eq!(
            client.get(url).send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        for bad_token in ["", "wrong"] {
            assert_eq!(
                common::form_post(&client, url)
                    .body(format!("csrf={bad_token}&{field}={value}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            common::form_post(&client, url)
                .header("origin", "https://attacker.example")
                .body(format!("csrf={token}&{field}={value}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        common::form_post(&client, &policy_url)
            .body(format!("csrf={token}&mode=unknown"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    for (mode, automatic, command) in [
        ("command", false, true),
        ("automatic", true, true),
        ("automatic_only", true, false),
        ("search", false, false),
    ] {
        assert_eq!(
            common::form_post(&client, &policy_url)
                .body(format!("csrf={token}&mode={mode}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SEE_OTHER
        );
        let body = client
            .get(&detail_url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains(&format!("value=\"{mode}\" selected")));
        let select_start = body.find("<select name=\"mode\"").unwrap();
        let select_end = body[select_start..].find("</select>").unwrap() + select_start;
        assert_eq!(
            body[select_start..select_end].matches("selected").count(),
            1
        );
        let policy = state.library.codex_policy(&id).unwrap();
        assert_eq!((policy.automatic, policy.command), (automatic, command));
    }
    for (url, body) in [
        (
            format!("{base}/skills/{id}/metadata"),
            format!("csrf={token}&published=true"),
        ),
        (policy_url.clone(), format!("csrf={token}&mode=command")),
    ] {
        assert_eq!(
            common::form_post(&client, url)
                .body(body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SEE_OTHER
        );
    }
    for name in ["second", "untouched"] {
        fs::create_dir_all(source.join(name)).unwrap();
        fs::write(
            source.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Another skill\n---\nBody\n"),
        )
        .unwrap();
    }
    state.library.scan().unwrap();
    let results = state.library.search(Default::default(), false).unwrap();
    let second = &results
        .skills
        .iter()
        .find(|s| s.name == "second")
        .unwrap()
        .id;
    let untouched = &results
        .skills
        .iter()
        .find(|s| s.name == "untouched")
        .unwrap()
        .id;
    let listing = client
        .get(format!("{base}/?repository_source=test&repository="))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(listing.contains("name=\"codex_mode\""));
    assert!(listing.contains("自動選択＋コマンド候補"));
    let row = |body: &str, skill_id: &str| {
        let start = body.find(&format!("id=\"skill-{skill_id}\"")).unwrap();
        let end = body[start..].find("</tr>").unwrap() + start;
        body[start..end].to_owned()
    };
    assert!(row(&listing, &id).contains("value=\"command\" selected"));
    assert!(row(&listing, second).contains("value=\"search\" selected"));
    let inline_url = format!(
        "{base}/skills/{second}/codex?repository_source=test&repository=&q=two%20words&tag=a%2Bb&offset=50"
    );
    let response = common::form_post(&client, &inline_url)
        .header("accept", "application/json")
        .body(format!("csrf={token}&mode=automatic"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let sync: serde_json::Value = response.json().await.unwrap();
    assert_eq!(sync["enabled"], false);
    assert!(state.library.codex_policy(second).unwrap().automatic);
    assert!(state.library.codex_policy(&id).unwrap().command);
    assert_eq!(
        state.library.codex_policy(untouched).unwrap(),
        Default::default()
    );
    let listing = client
        .get(format!("{base}/?repository_source=test&repository="))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(row(&listing, second).contains("value=\"automatic\" selected"));
    let aria = row(&listing, second);
    assert!(aria.contains("<select name=\"mode\" aria-label=\"呼び出し方式: second\">"));
    state.library.set_codex_policy(second, true, false).unwrap();
    let listing = client
        .get(format!("{base}/?repository_source=test&repository="))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let only = row(&listing, second);
    assert!(only.contains("value=\"automatic_only\" selected"));
    assert!(!only.contains("value=\"automatic\" selected"));
    assert_eq!(only.matches("selected").count(), 1);
    assert_eq!(
        common::form_post(&client, &inline_url)
            .header("accept", "application/json")
            .body("csrf=bad&mode=search")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(state.library.codex_policy(second).unwrap().automatic);
    let fallback = common::form_post(&client, &inline_url)
        .body(format!("csrf={token}&mode=search"))
        .send()
        .await
        .unwrap();
    assert_eq!(fallback.status(), StatusCode::SEE_OTHER);
    let location = fallback.headers()["location"].to_str().unwrap();
    assert!(location.contains("q=two%20words"));
    assert!(location.contains("tag=a%2Bb"));
    assert!(location.contains("offset=50"));
    assert!(location.ends_with(&format!("#skill-{second}")));
    let db = rusqlite::Connection::open(root.join("data/library.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![format!("codex_policy:{untouched}"), "{broken"],
    ).unwrap();
    let listing = client
        .get(format!("{base}/?repository_source=test&repository="))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let unknown = row(&listing, untouched);
    assert!(unknown.contains("不明な設定です。呼び出し方式を選んでください。"));
    // 同じ行には公開状態のラジオもあるため、呼び出し方式のフォームだけで未選択を確認する。
    let mode_form = unknown
        .split("class=\"codex-policy-form\"")
        .nth(1)
        .and_then(|rest| rest.split("</form>").next())
        .unwrap();
    assert_eq!(mode_form.matches(" selected").count(), 1);
    assert!(mode_form.contains("value=\"\" disabled selected"));
    assert_eq!(
        common::form_post(&client, format!("{base}/skills/{untouched}/codex"))
            .header("accept", "application/json")
            .body(format!("csrf={token}&mode=search"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        state.library.codex_policy(untouched).unwrap(),
        Default::default()
    );
    drop(db);
    for (mode, automatic, command) in [
        ("command", false, true),
        ("automatic", true, true),
        ("automatic_only", true, false),
        ("search", false, false),
    ] {
        let response = common::form_post(&client, &bulk_url)
            .body(
                [
                    ("csrf", token.as_str()),
                    ("selected", &format!("{id},{second}")),
                    ("codex_mode", mode),
                    ("repository_source", "test"),
                    ("repository", ""),
                ]
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join("&"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(
            response.headers()["location"]
                .to_str()
                .unwrap()
                .contains("repository_source=test")
        );
        for key in [&id, second] {
            let policy = state.library.codex_policy(key).unwrap();
            assert_eq!((policy.automatic, policy.command), (automatic, command));
        }
        assert_eq!(
            state.library.codex_policy(untouched).unwrap(),
            Default::default()
        );
    }
    for (selected, published, mode, message) in [
        (
            format!("{id},{second}"),
            "",
            "unknown",
            "呼び出し方式を選択してください。",
        ),
        (
            String::new(),
            "invalid",
            "unknown",
            "スキルを1件以上選んでください。",
        ),
        (
            format!("{id},{second}"),
            "invalid",
            "unknown",
            "公開状態が不正です。",
        ),
        (
            format!("{id},{second}"),
            "",
            "",
            "変更する公開状態・追加タグ・呼び出し方式のいずれかを指定してください。",
        ),
    ] {
        let response = common::form_post(&client, &bulk_url)
            .body(
                [
                    ("csrf", token.as_str()),
                    ("selected", &selected),
                    ("published", published),
                    ("codex_mode", mode),
                ]
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join("&"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(response.text().await.unwrap().contains(message));
    }
    let before = state.library.detail(&id, false).unwrap();
    assert_eq!(
        common::form_post(&client, &bulk_url)
            .body(
                [
                    ("csrf", token.as_str()),
                    ("selected", &format!("{id},unknown")),
                    ("codex_mode", "automatic"),
                    ("published", "false"),
                    ("tags", "rollback")
                ]
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join("&")
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(state.library.codex_policy(&id).unwrap(), Default::default());
    let after = state.library.detail(&id, false).unwrap();
    assert_eq!(before.summary.published, after.summary.published);
    assert_eq!(before.summary.tags, after.summary.tags);
    assert_eq!(
        common::form_post(&client, &bulk_url)
            .body(
                [
                    ("csrf", token.as_str()),
                    ("selected", &format!("{id},{second}")),
                    ("codex_mode", "command"),
                    ("published", "true"),
                    ("tags", "batch")
                ]
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join("&")
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SEE_OTHER
    );
    for key in [&id, second] {
        let detail = state.library.detail(key, false).unwrap();
        assert!(detail.summary.published);
        assert!(detail.summary.tags.contains(&"batch".to_string()));
        assert!(detail.codex_policy.command);
    }
    // Codexモード未指定の従来の一括操作では設定を維持する。
    assert_eq!(
        common::form_post(&client, &bulk_url)
            .body(
                [
                    ("csrf", token.as_str()),
                    ("selected", id.as_str()),
                    ("tags", "metadata-only")
                ]
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join("&")
            )
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SEE_OTHER
    );
    assert!(state.library.codex_policy(&id).unwrap().command);
    for enabled in [true, false] {
        assert_eq!(
            common::form_post(&client, &settings_url)
                .body(format!("csrf={token}&enabled={enabled}"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SEE_OTHER
        );
        let body = client
            .get(format!("{base}/settings"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        // 旧形式（enabledだけ）のPOSTはCodexのチェック状態だけを切り替える。
        assert_eq!(
            body.contains("name=\"codex\" value=\"true\" checked"),
            enabled
        );
        assert!(!body.contains("name=\"claude\" value=\"true\" checked"));
        // 状態の表は有効または同期エラーありのクライアントだけに行を出す
        // （無効化時は前回置いた管理外ファイルで同期が止まり、エラーとして残る）。
        let codex = state.library.codex_settings().unwrap();
        assert_eq!(
            body.contains("id=\"sync-codex\""),
            codex.enabled || !codex.last_error.is_empty()
        );
        assert!(body.contains("skilvella-search"));
        let saved = Library::open_for_user(&root.join("data"), &home, None).unwrap();
        assert_eq!(saved.codex_settings().unwrap().enabled, enabled);
        let unknown_file = home.join(".agents/skills/skilvella/unknown.txt");
        if enabled {
            assert_eq!(
                common::form_post(&client, &bulk_url)
                    .body(format!(
                        "csrf={token}&selected={id},{second}&codex_mode=automatic"
                    ))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::SEE_OTHER
            );
            for name in ["example", "second"] {
                let entry = home.join(".agents/skills/skilvella").join(name);
                assert!(
                    fs::read_to_string(entry.join("agents/openai.yaml"))
                        .unwrap()
                        .contains("allow_implicit_invocation: true")
                );
                assert!(
                    !fs::read_to_string(entry.join("SKILL.md"))
                        .unwrap()
                        .contains("Original body")
                );
            }
            assert!(!home.join(".agents/skills/skilvella/untouched").exists());
            let response = common::form_post(&client, &policy_url)
                .header("accept", "application/json")
                .body(format!("csrf={token}&mode=command"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let sync: serde_json::Value = response.json().await.unwrap();
            assert_eq!(sync["enabled"], true);
            assert_eq!(sync["last_error"], "");
            let config = home.join(".agents/skills/skilvella/example/agents/openai.yaml");
            assert!(
                fs::read_to_string(config)
                    .unwrap()
                    .contains("allow_implicit_invocation: false")
            );
            fs::write(&unknown_file, "User-owned file").unwrap();
            // 一覧の公開ラジオ（JSON）も、同期の後に読み直した状態を返す。ここで初めて同期が
            // 失敗するので、同期前の古い値（空）を返していれば last_error が空になる。
            let response = common::form_post(&client, format!("{base}/skills/{id}/published"))
                .header("accept", "application/json")
                .body(format!("csrf={token}&published=true"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let sync: serde_json::Value = response.json().await.unwrap();
            assert_eq!(sync["published"], true);
            let last_error = sync["last_error"].as_str().unwrap();
            assert!(last_error.starts_with("Codex: "), "{last_error}");
            let response = common::form_post(&client, &policy_url)
                .header("accept", "application/json")
                .body(format!("csrf={token}&mode=automatic"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let sync: serde_json::Value = response.json().await.unwrap();
            assert_eq!(sync["enabled"], true);
            // 同期先の失敗は、Codexも含めて全クライアント共通の「表示名: エラー」形式で返す。
            let last_error = sync["last_error"].as_str().unwrap();
            assert!(last_error.starts_with("Codex: "), "{last_error}");
        } else {
            let settings = saved.codex_settings().unwrap();
            assert!(!settings.last_error.is_empty());
            assert!(settings.exported > 0);
            let response = common::form_post(&client, &policy_url)
                .header("accept", "application/json")
                .body(format!("csrf={token}&mode=search"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let sync: serde_json::Value = response.json().await.unwrap();
            assert_eq!(sync["enabled"], false);
            assert!(!sync["last_error"].as_str().unwrap().is_empty());
            let warning = "同期が停止しています。保存した設定は同期先へまだ反映されていません。以前の候補や自動選択が残っている可能性があります。";
            // 設定画面は同期先ごとの警告を表示し、一覧・詳細画面は従来の警告を表示する。
            assert!(body.contains(
                "同期が停止しています。保存した設定はこの同期先へまだ反映されていません。以前の候補や自動選択が残っている可能性があります。"
            ));
            assert!(body.contains("同期エラー:"));
            let detail = client
                .get(&detail_url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(detail.contains(warning));
            assert!(detail.contains("unknown.txt"));
            assert_eq!(
                fs::read_to_string(&unknown_file).unwrap(),
                "User-owned file"
            );
        }
    }
    assert_eq!(
        fs::read_to_string(source.join("example/SKILL.md")).unwrap(),
        "---\nname: example\ndescription: Example skill\n---\nOriginal body\n"
    );
}

/// 設定画面の同期先チェックボックス（複数選択）が、CSRF境界を保ったまま各クライアントへ保存されること。
#[tokio::test]
async fn sync_target_form_selects_multiple_clients() {
    use skilvella::model::SkillClient;
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-http")
        .join(uuid::Uuid::new_v4().to_string());
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let base = server.base.clone();
    let client = common::no_redirect_client();
    let token = state.csrf.to_string();
    let url = format!("{base}/settings/codex");
    let post = |body: String| common::form_post(&client, &url).body(body).send();
    // CSRFなし・同期先の指定なしは拒否し、設定を変えない。
    assert_eq!(
        post("csrf=wrong&targets=true&claude=true".into())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(format!("csrf={token}")).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(!state.library.sync_summary().unwrap().enabled);
    assert_eq!(
        post(format!("csrf={token}&targets=true&claude=true&grok=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::SEE_OTHER
    );
    let enabled = |client| state.library.client_settings(client).unwrap().enabled;
    assert!(!enabled(SkillClient::Codex));
    assert!(enabled(SkillClient::Claude));
    assert!(enabled(SkillClient::Grok));
    assert!(
        home.join(".grok/skills/skilvella/skilvella-search/SKILL.md")
            .is_file()
    );
    assert!(
        home.join(".claude/skills/skilvella-search/SKILL.md")
            .is_file()
    );
    assert!(!home.join(".agents/skills/skilvella").exists());
    let body = client
        .get(format!("{base}/settings"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("name=\"claude\" value=\"true\" checked"));
    assert!(body.contains("name=\"grok\" value=\"true\" checked"));
    assert!(!body.contains("name=\"codex\" value=\"true\" checked"));
    assert!(body.contains("data-client-status"));
    assert!(body.contains("id=\"sync-claude\"") && body.contains("id=\"sync-grok\""));
    assert!(!body.contains("id=\"sync-codex\""));
    // 旧形式のPOSTはCodexだけを切り替え、Claude Code・Grokの選択を保つ。
    assert_eq!(
        post(format!("csrf={token}&enabled=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::SEE_OTHER
    );
    assert!(enabled(SkillClient::Codex));
    assert!(enabled(SkillClient::Claude));
    // 全て外すと、各クライアントの入口とリンクを探索先から外す。
    assert_eq!(
        post(format!("csrf={token}&targets=true"))
            .await
            .unwrap()
            .status(),
        StatusCode::SEE_OTHER
    );
    assert!(!state.library.sync_summary().unwrap().enabled);
    assert!(state.library.sync_summary().unwrap().last_error.is_empty());
    assert!(!home.join(".claude/skills/skilvella-search").exists());
    assert!(
        fs::symlink_metadata(home.join(".claude/skills/skilvella-search")).is_err(),
        "link itself must be removed"
    );
    assert!(!home.join(".grok/skills/skilvella").exists());
}

/// 強制上書きのボタンはリンク方式で有効なクライアントがあるときだけ出し、POSTはCSRFを要求して
/// 成功時は設定画面へ戻す。入口と衝突する実フォルダーは置き換える。
#[tokio::test]
async fn force_overwrite_requires_csrf_and_shows_only_for_enabled_link_clients() {
    use skilvella::model::SkillClient;
    let root = common::isolated_root("force-overwrite");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let base = server.base.clone();
    let client = common::no_redirect_client();
    let token = state.csrf.to_string();
    let page = || async {
        client
            .get(format!("{base}/settings"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let action = "action=\"/settings/entries/overwrite\"";
    assert!(!page().await.contains(action));
    // Codexだけ有効なときも、リンク方式ではないので出さない。
    state
        .library
        .set_clients_enabled(&[(SkillClient::Codex, true)])
        .unwrap();
    assert!(!page().await.contains(action));
    state
        .library
        .set_clients_enabled(&[(SkillClient::Claude, true)])
        .unwrap();
    assert!(page().await.contains(action));

    let conflict = home.join(".claude/skills/skilvella-search");
    // 同期で作られたリンク（ジャンクション）だけを外す。
    fs::remove_dir(&conflict)
        .or_else(|_| fs::remove_file(&conflict))
        .unwrap();
    fs::create_dir_all(&conflict).unwrap();
    fs::write(conflict.join("SKILL.md"), "mine").unwrap();
    let url = format!("{base}/settings/entries/overwrite");
    let post = |body: String| common::form_post(&client, &url).body(body).send();
    assert_eq!(
        post("csrf=wrong".into()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fs::read_to_string(conflict.join("SKILL.md")).unwrap(),
        "mine"
    );
    let response = post(format!("csrf={token}")).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()["location"].to_str().unwrap(),
        "/settings#codex"
    );
    assert!(
        fs::read_to_string(conflict.join("SKILL.md"))
            .unwrap()
            .contains("skilvella-search")
    );
    assert!(
        fs::symlink_metadata(&conflict)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// 画面からの強制上書きで削除に失敗した名前は、直後の通常同期の「上書きしません」で
/// 隠れず、失敗の理由が last_error に残る。
#[cfg(windows)]
#[tokio::test]
async fn force_overwrite_over_http_keeps_the_deletion_failure_in_last_error() {
    use skilvella::model::SkillClient;
    use std::os::windows::fs::OpenOptionsExt;
    let root = common::isolated_root("force-overwrite-fail");
    let home = root.join("home");
    let conflict = home.join(".claude/skills/skilvella-search");
    fs::create_dir_all(&conflict).unwrap();
    fs::write(conflict.join("notes.txt"), "mine").unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    let state = AppState::new(library);
    state
        .library
        .set_clients_enabled(&[(SkillClient::Claude, true)])
        .unwrap();
    let server = common::HttpServer::start(state.clone()).await;
    let client = common::no_redirect_client();
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(conflict.join("notes.txt"))
        .unwrap();
    let response = common::form_post(
        &client,
        format!("{}/settings/entries/overwrite", server.base),
    )
    .body(format!("csrf={}", state.csrf))
    .send()
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let error = state
        .library
        .client_settings(SkillClient::Claude)
        .unwrap()
        .last_error;
    assert!(error.contains("skilvella-search"), "{error}");
    assert!(!error.contains("上書きしません"), "{error}");
    assert!(conflict.join("notes.txt").is_file());
}

/// 設定画面の同期先は、このPCで検出したクライアントを通常表示し、それ以外を同じフォーム内の
/// 折りたたみへ入れる。有効・生成済み・同期エラーありのクライアントは検出の有無にかかわらず
/// 折りたたまない（`targets=true` の保存で黙って無効化されるのを防ぐ）。折りたたみ内の
/// チェックボックスも送信され、6クライアントそれぞれを保存できる。
#[tokio::test]
async fn sync_targets_collapse_undetected_clients_but_never_active_ones() {
    use skilvella::model::SkillClient;
    let root = common::isolated_root("clients");
    let home = root.join("home");
    // Claude Codeだけが「検出済み」（設定フォルダーがある）。
    fs::create_dir_all(home.join(".claude")).unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let base = server.base.clone();
    let client = common::no_redirect_client();
    let token = state.csrf.to_string();
    let page = || {
        let client = client.clone();
        let url = format!("{base}/settings");
        async move { client.get(url).send().await.unwrap().text().await.unwrap() }
    };
    // 折りたたみの外（通常表示）にあるか、内側にあるか。
    let placement = |body: &str, key: &str| -> Option<bool> {
        let at = body.find(&format!("name=\"{key}\" value=\"true\""))?;
        let details = body.find("data-client-more").unwrap_or(usize::MAX);
        Some(at < details)
    };
    let body = page().await;
    assert_eq!(placement(&body, "claude"), Some(true));
    for key in ["codex", "grok", "cursor", "copilot", "devin"] {
        assert_eq!(placement(&body, key), Some(false), "{key}");
    }
    assert!(body.contains("その他のクライアント（5件）"));
    // 折りたたみと中のチェックボックスは、同期先を保存するフォームの内側にある（同じPOSTで送信される）。
    let form_start = body.find("action=\"/settings/codex\"").unwrap();
    let form = &body[form_start..form_start + body[form_start..].find("</form>").unwrap()];
    assert!(form.contains("data-save-on-change"));
    let save_button = form.find("<button type=\"submit\"").unwrap();
    assert!(
        form.find("<noscript>").unwrap() < save_button
            && form[save_button..].contains("</noscript>")
    );
    assert!(form.contains("data-client-more"));
    for key in ["codex", "grok", "cursor", "copilot", "devin"] {
        assert!(
            form.contains(&format!("name=\"{key}\" value=\"true\"")),
            "{key}"
        );
    }
    // 有効なクライアントがなければ状態の表は出さない（無効の「件数0」を並べない）。
    assert!(!body.contains("data-client-status"));
    assert!(body.contains("~/.copilot/skills"));

    // 折りたたみ内のチェックボックスも同じフォームで送信され、保存できる。
    let response = common::form_post(&client, format!("{base}/settings/codex"))
        .body(format!(
            "csrf={token}&targets=true&claude=true&cursor=true&copilot=true&devin=true"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let enabled = |client| state.library.client_settings(client).unwrap().enabled;
    assert!(!enabled(SkillClient::Codex) && !enabled(SkillClient::Grok));
    for client in [
        SkillClient::Claude,
        SkillClient::Cursor,
        SkillClient::Copilot,
        SkillClient::Devin,
    ] {
        assert!(enabled(client), "{client:?}");
    }
    assert!(state.library.sync_summary().unwrap().last_error.is_empty());
    let body = page().await;
    for key in ["claude", "cursor", "copilot", "devin"] {
        assert_eq!(placement(&body, key), Some(true), "{key}");
        assert!(body.contains(&format!("name=\"{key}\" value=\"true\" checked")));
        assert!(body.contains(&format!("id=\"sync-{key}\"")), "{key}");
    }
    assert!(!body.contains("id=\"sync-codex\"") && !body.contains("id=\"sync-grok\""));
    assert!(body.contains("その他のクライアント（2件）"));
    // 全て外して、以降は保存値を直接書き換えて不変条件を確かめる（読み取りは同期を誘発しない）。
    let response = common::form_post(&client, format!("{base}/settings/codex"))
        .body(format!("csrf={token}&targets=true"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    // 設定フォルダーのない新しいホームで、有効・生成済み・エラーありの各状態を作る。
    let fresh = common::isolated_root("clients-invariant");
    let fresh_home = fresh.join("home");
    fs::create_dir_all(&fresh_home).unwrap();
    let library = Library::open_for_user(&fresh.join("data"), &fresh_home, None).unwrap();
    assert!(library.detected_clients().unwrap().is_empty());
    let db = rusqlite::Connection::open(fresh.join("data/library.sqlite3")).unwrap();
    let put = |key: &str, value: &str| {
        db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value],
        )
        .unwrap();
    };
    put(
        "copilot_sync",
        r#"{"enabled":true,"path":"","last_error":"","exported":0}"#,
    );
    put(
        "cursor_sync",
        r#"{"enabled":false,"path":"","last_error":"","exported":3}"#,
    );
    put(
        "devin_sync",
        r#"{"enabled":false,"path":"","last_error":"boom","exported":0}"#,
    );
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let body = client
        .get(format!("{}/settings", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for key in ["copilot", "cursor", "devin"] {
        assert_eq!(placement(&body, key), Some(true), "{key}");
    }
    for key in ["codex", "claude", "grok"] {
        assert_eq!(placement(&body, key), Some(false), "{key}");
    }
    // 状態の表は有効またはエラーありだけ（生成済みでも無効なCursorは出さない）。
    assert!(body.contains("id=\"sync-copilot\"") && body.contains("id=\"sync-devin\""));
    assert!(!body.contains("id=\"sync-cursor\""));
    assert!(body.contains("boom"));
}

/// 一覧・詳細に出す呼び出しコマンドが、実際に生成した入口のフォルダー名と一致することを確かめる。
/// 名前をそのまま使える場合・使えない名前（`skill-<id>`）・同名の重複（`-<id>`）を網羅し、
/// 「検索のみ」と非公開のスキルにはコマンドを出さない（理由の案内を出す）ことも検証する。
#[tokio::test]
async fn skill_pages_show_invocation_commands_matching_exported_entries() {
    use skilvella::model::SkillClient;
    let root = common::isolated_root("commands");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let skills = [
        ("alpha", "alpha"),
        ("bad", "Bad Name"),
        ("dup1", "dup"),
        ("dup2", "dup"),
        ("quiet", "quiet"),
        ("hidden", "hidden"),
    ];
    // 同じ取得元の同名は階層の浅い1件だけが読み込まれるため、重複は別の取得元に置く。
    for (dir, name) in skills {
        let folder = if dir == "dup2" { "source2" } else { "source" };
        fs::create_dir_all(root.join(folder).join(dir)).unwrap();
        fs::write(
            root.join(folder).join(dir).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test {dir}\n---\nBody\n"),
        )
        .unwrap();
    }
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    library.add_source("test", &root.join("source")).unwrap();
    library.add_source("test2", &root.join("source2")).unwrap();
    let found = library.search(Default::default(), false).unwrap().skills;
    let id_of = |dir: &str| {
        found
            .iter()
            .find(|s| s.relative_path.starts_with(dir))
            .unwrap()
            .id
            .clone()
    };
    for (dir, _) in skills {
        let id = id_of(dir);
        library.set_published(&id, dir != "hidden").unwrap();
        // 「検索のみ」は既定値なので、quiet以外をコマンド候補にする。
        if dir != "quiet" {
            library.set_codex_policy(&id, false, true).unwrap();
        }
    }
    library
        .set_clients_enabled(&[(SkillClient::Codex, true), (SkillClient::Claude, true)])
        .unwrap();
    assert!(library.sync_summary().unwrap().last_error.is_empty());
    let exported = |name: &str| {
        home.join(".agents/skills/skilvella")
            .join(name)
            .join("SKILL.md")
            .is_file()
    };
    let suffix = |dir: &str| id_of(dir)[..8].to_owned();
    let expected = [
        ("alpha", "alpha".to_owned()),
        ("bad", format!("skill-{}", suffix("bad"))),
        ("dup1", format!("dup-{}", suffix("dup1"))),
        ("dup2", format!("dup-{}", suffix("dup2"))),
    ];
    for (_, name) in &expected {
        assert!(exported(name), "entry {name} was not exported");
    }
    assert!(!exported("quiet") && !exported("hidden"));

    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    let get = |path: String| {
        let client = client.clone();
        let url = format!("{}{path}", server.base);
        async move { client.get(url).send().await.unwrap().text().await.unwrap() }
    };
    let list = get("/".into()).await;
    for (dir, name) in &expected {
        // Codexは `$name`、Claude Codeは `/name`。一覧と詳細の両方に出す。
        assert!(list.contains(&format!(">${name}</code>")), "{dir}: {list}");
        assert!(list.contains(&format!(">/{name}</code>")), "{dir}");
        let detail = get(format!("/skills/{}", id_of(dir))).await;
        assert!(detail.contains(&format!(">${name}</code>")), "{dir}");
        assert!(detail.contains(&format!(">/{name}</code>")), "{dir}");
    }
    // 検索のみの行は名前を持つが隠し、非公開の行には名前自体を出さない。
    let quiet_row = list
        .split("id=\"skill-")
        .find(|row| row.starts_with(&id_of("quiet")))
        .unwrap();
    assert!(quiet_row.contains("data-skill-commands hidden"));
    assert!(!list.contains(">$hidden</code>") && !list.contains(">/hidden</code>"));
    let quiet = get(format!("/skills/{}", id_of("quiet"))).await;
    assert!(!quiet.contains("class=\"command\""));
    assert!(quiet.contains("「検索のみ」のため、コマンドはありません。"));
    let hidden = get(format!("/skills/{}", id_of("hidden"))).await;
    assert!(!hidden.contains("class=\"command\""));
    assert!(hidden.contains("公開中で読み取れるスキルだけがコマンドになります。"));

    // 同期先をすべて外すと、コマンドは出さず設定への案内を出す。
    state
        .library
        .set_clients_enabled(&[(SkillClient::Codex, false), (SkillClient::Claude, false)])
        .unwrap();
    let alpha = get(format!("/skills/{}", id_of("alpha"))).await;
    assert!(!alpha.contains("class=\"command\""));
    assert!(alpha.contains("同期先が選ばれていないため、コマンドはありません。"));
    assert!(!get("/".into()).await.contains("data-skill-commands"));

    // 「自動選択のみ」は、コマンドを隠せるClaude Codeの `/name` を一覧・詳細に出さない。
    let alpha_id = id_of("alpha");
    state
        .library
        .set_codex_policy(&alpha_id, true, false)
        .unwrap();
    state
        .library
        .set_clients_enabled(&[(SkillClient::Codex, true), (SkillClient::Claude, true)])
        .unwrap();
    let list = get("/".into()).await;
    let alpha_row = list
        .split("id=\"skill-")
        .find(|row| row.starts_with(&alpha_id))
        .unwrap();
    assert!(alpha_row.contains("data-skill-commands hidden"));
    let automatic_only = alpha_row
        .split("data-skill-commands-automatic-only")
        .nth(1)
        .and_then(|rest| rest.split("</div>").next())
        .unwrap();
    assert!(!automatic_only.starts_with(" hidden"));
    assert!(automatic_only.contains(">$alpha</code>"));
    assert!(!automatic_only.contains(">/alpha</code>"));
    let detail = get(format!("/skills/{alpha_id}")).await;
    assert!(detail.contains(">$alpha</code>"));
    assert!(!detail.contains(">/alpha</code>"));
    state
        .library
        .set_clients_enabled(&[(SkillClient::Codex, false), (SkillClient::Claude, true)])
        .unwrap();
    let detail = get(format!("/skills/{alpha_id}")).await;
    assert!(!detail.contains("class=\"command\""));
    assert!(detail.contains("「自動選択のみ」のため、選んだ同期先にはコマンドがありません。"));

    // 同じコマンドになるクライアント名は、表示言語の区切りで並べる。
    state
        .library
        .set_codex_policy(&alpha_id, true, true)
        .unwrap();
    state
        .library
        .set_clients_enabled(&[(SkillClient::Claude, true), (SkillClient::Grok, true)])
        .unwrap();
    let detail = get(format!("/skills/{alpha_id}")).await;
    let joined = format!(
        "{}、{}",
        SkillClient::Claude.label(),
        SkillClient::Grok.label()
    );
    assert!(detail.contains(&joined), "{detail}");
}

/// 原本のコマンド表から見つけたサブコマンドが、コマンド候補のスキルの詳細にだけ出ることを確かめる。
#[tokio::test]
async fn detail_page_shows_subcommand_shortcuts_only_for_command_policy() {
    use skilvella::model::SkillClient;
    let root = common::isolated_root("subcommands");
    let home = root.join("home");
    let skill = root.join("source/x");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(skill.join("reference")).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: x\ndescription: Test x\n---\n## Commands\n\n| Command | Description | Reference |\n| --- | --- | --- |\n| `polish [target]` | Polish it | [reference/polish.md](reference/polish.md) |\n| `audit` | Audit it | [reference/audit.md](reference/audit.md) |\n",
    )
    .unwrap();
    for name in ["polish", "audit"] {
        fs::write(skill.join(format!("reference/{name}.md")), "Reference\n").unwrap();
    }
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    library.add_source("test", &root.join("source")).unwrap();
    let id = library
        .search(Default::default(), false)
        .unwrap()
        .skills
        .first()
        .unwrap()
        .id
        .clone();
    library.set_published(&id, true).unwrap();
    library.set_codex_policy(&id, false, true).unwrap();
    library
        .set_clients_enabled(&[(SkillClient::Codex, true), (SkillClient::Claude, true)])
        .unwrap();
    assert!(library.sync_summary().unwrap().last_error.is_empty());

    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let client = Client::new();
    let get = || {
        let client = client.clone();
        let url = format!("{}/skills/{id}", server.base);
        async move { client.get(url).send().await.unwrap().text().await.unwrap() }
    };
    let detail = get().await;
    for name in ["x-polish", "x-audit"] {
        assert!(detail.contains(&format!(">/{name}</code>")), "{name}");
        assert!(detail.contains(&format!(">${name}</code>")), "{name}");
    }
    assert!(detail.contains("サブコマンドの呼び出し"));

    state.library.set_codex_policy(&id, false, false).unwrap();
    let detail = get().await;
    assert!(!detail.contains("x-polish") && !detail.contains("サブコマンドの呼び出し"));
}

#[tokio::test]
async fn library_shows_filter_fold_and_bulk_bar_after_the_list() {
    let root = common::isolated_root("library-tabs");
    let home = root.join("home");
    let source = root.join("source");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(source.join("example")).unwrap();
    fs::write(
        source.join("example/SKILL.md"),
        "---\nname: example\ndescription: Example skill\n---\nBody\n",
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    library.add_source("test", &source).unwrap();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state).await;
    let client = common::no_redirect_client();
    let get = |path: &str| {
        let url = format!("{}{path}", server.base);
        let client = client.clone();
        async move { client.get(url).send().await.unwrap().text().await.unwrap() }
    };

    let body = get("/").await;
    // タブは使わない。絞り込みは開いた状態の折りたたみ欄で、一括変更は一覧の後ろの操作バーに置く。
    assert!(!body.contains("role=\"tablist\"") && !body.contains("role=\"tabpanel\""));
    assert!(body.contains("<details class=\"disclosure filter-fold\" data-filter-fold open>"));
    let table_end = body.find("</table>").unwrap();
    let search_form = body.find("class=\"search-panel\"").unwrap();
    let bulk_form = body.find("id=\"bulk-form\"").unwrap();
    assert!(search_form < table_end && table_end < bulk_form);
    // action の一覧条件は、適用後に同じ一覧へ戻すために使う。
    assert!(body.contains("action=\"/bulk?"));
    assert!(body.contains("\" id=\"bulk-form\" class=\"bulk-bar\""));
    assert!(body.contains("id=\"selected-ids\"") && body.contains("name=\"codex_mode\""));
    // 見出しは文書の先頭から h1 の順に並べ、フォルダーのメニューの名前は見出し要素にしない。
    assert!(body.find("<h1>").unwrap() < body.find("<h2").unwrap_or(usize::MAX));
    assert!(body.contains("<nav class=\"folder-nav\" aria-label=\"フォルダー\">"));
    // 即時絞り込みは入力欄の属性と状態欄で有効になる。JavaScriptが無くても従来の検索フォームのまま送信できる。
    assert!(body.contains("data-filter-input>"));
    assert!(body.contains("data-filter-status role=\"status\" aria-live=\"polite\" hidden>"));
    assert!(body.contains("method=\"get\" action=\"/\" id=\"search-form\" class=\"search-panel\""));

    // 該当するスキルがないときは一括変更がないため、タブも出さない。
    let empty = get("/?q=no-such-skill-keyword").await;
    assert!(empty.contains("class=\"search-panel\""));
    assert!(!empty.contains("role=\"tablist\"") && !empty.contains("id=\"bulk-form\""));
}

#[tokio::test]
async fn bulk_change_returns_to_the_list_and_can_be_undone_once() {
    let root = common::isolated_root("bulk-undo");
    let home = root.join("home");
    let source = root.join("source");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(source.join("example")).unwrap();
    fs::write(
        source.join("example/SKILL.md"),
        "---\nname: example\ndescription: Example skill\n---\nBody\n",
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &home, None).unwrap();
    library.add_source("test", &source).unwrap();
    let id = library.search(Default::default(), false).unwrap().skills[0]
        .id
        .clone();
    let state = AppState::new(library);
    let server = common::HttpServer::start(state.clone()).await;
    let client = common::no_redirect_client();
    let token = state.csrf.to_string();
    let base = server.base.clone();
    let tags = || state.library.detail(&id, false).unwrap().summary.tags;

    let response = common::post_form(
        &client,
        &format!("{base}/bulk?source=test&status=present"),
        &[
            ("csrf", &token),
            ("scope", "all"),
            ("expected", "1"),
            ("tags", "added"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    assert!(location.contains("source=test") && location.contains("message=skills-updated"));
    assert_eq!(tags(), ["added"]);
    let page = client
        .get(format!("{base}{location}"))
        .send()
        .await
        .unwrap();
    let page = page.text().await.unwrap();
    assert!(page.contains("action=\"/bulk/undo?"));
    let operation = location.split("&undo=").nth(1).unwrap();

    let undo_url = format!("{base}/bulk/undo?source=test");
    let refused = common::post_form(
        &client,
        &undo_url,
        &[("csrf", "wrong"), ("operation", operation)],
    )
    .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(tags(), ["added"]);
    for expected in [
        "message=bulk-undone&restored=1&kept=0",
        "message=bulk-undo-expired",
    ] {
        let response = common::post_form(
            &client,
            &undo_url,
            &[("csrf", &token), ("operation", operation)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response.headers()["location"].to_str().unwrap();
        assert!(location.contains(expected), "{location}");
        assert!(tags().is_empty());
    }
}
