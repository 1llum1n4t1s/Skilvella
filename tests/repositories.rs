use reqwest::Client;
use skilvella::{
    AppState,
    library::Library,
    model::{SearchQuery, SkillMetadata},
};
use std::fs;

mod common;

#[tokio::test]
async fn scan_errors_link_to_global_list_editor_and_disappear_after_fix() {
    let root = common::isolated_root("error-flow");
    let source = root.join("source");
    fs::create_dir_all(source.join("broken")).unwrap();
    fs::write(source.join("broken/SKILL.md"), "---\nname: [\n---\nBody").unwrap();
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    let broken = library
        .search(
            SearchQuery {
                status: "error".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills
        .remove(0);
    let revision = library.detail(&broken.id, false).unwrap().revision;
    let state = AppState::new(library);
    let csrf = state.csrf.to_string();
    let server = common::HttpServer::start(state.clone()).await;
    let client = common::no_redirect_client();
    let scan = common::form_post(&client, format!("{}/scan", server.base))
        .body(format!("csrf={csrf}"))
        .send()
        .await
        .unwrap();
    let landing = client
        .get(format!(
            "{}{}",
            server.base,
            scan.headers()["location"].to_str().unwrap()
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(landing.contains("エラー1件"));
    assert!(landing.contains("href=\"/?status=error\""));
    let errors = client
        .get(format!("{}/?status=error", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(errors.contains(&format!("href=\"/skills/{}\"", broken.id)));
    assert!(errors.contains("broken/SKILL.md"));
    assert!(errors.contains("構文の誤りは本文を修正して保存してください。"));
    assert!(!errors.contains("id=\"repository-bulk-form\""));
    let detail = client
        .get(format!("{}/skills/{}", server.base, broken.id))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(detail.contains("読み取りエラー:"));
    assert!(detail.contains("id=\"content\""));
    let saved = common::form_post(&client, format!("{}/skills/{}/content", server.base, broken.id))
        .body(format!("csrf={csrf}&revision={revision}&content=---%0Aname%3A%20repaired%0Adescription%3A%20repaired%20skill%0A---%0ABody"))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), reqwest::StatusCode::SEE_OTHER);
    let home = client
        .get(&server.base)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!home.contains("読み取りエラーを確認・修正"));
    let errors = client
        .get(format!("{}/?status=error", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(errors.contains("読み取りエラーはありません"));

    // 消失した正常行はエラーに含めず、消失したエラー行と別ソースのエラーは含める。
    for (alias, folders) in [
        ("mixed", vec![("invalid", false), ("valid", true)]),
        ("other", vec![("invalid", false)]),
        ("inactive", vec![("invalid", false)]),
    ] {
        let source = root.join(alias);
        for (folder, valid) in folders {
            fs::create_dir_all(source.join(folder)).unwrap();
            fs::write(
                source.join(folder).join("SKILL.md"),
                if valid {
                    "---\nname: normal\ndescription: Normal skill\n---\nBody"
                } else {
                    "---\nname: [\n---\nBody"
                },
            )
            .unwrap();
        }
        state.library.add_source(alias, &source).unwrap();
    }
    state.library.remove_source("inactive").unwrap();
    for folder in ["invalid", "valid"] {
        fs::rename(
            root.join("mixed").join(folder).join("SKILL.md"),
            root.join("mixed").join(folder).join("saved.md"),
        )
        .unwrap();
    }
    state.library.scan().unwrap();
    let errors = state
        .library
        .search(
            SearchQuery {
                status: "error".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(errors.total, 2);
    assert!(errors.skills.iter().any(|skill| skill.source == "mixed"
        && skill.relative_path == "invalid/SKILL.md"
        && skill.missing
        && skill.error.is_some()));
    assert!(errors.skills.iter().any(|skill| skill.source == "other"
        && skill.relative_path == "invalid/SKILL.md"
        && !skill.missing
        && skill.error.is_some()));
    assert!(errors.skills.iter().all(|skill| skill.source != "inactive"));
    let missing = state
        .library
        .search(
            SearchQuery {
                status: "missing".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert!(missing.skills.iter().any(|skill| skill.source == "mixed"
        && skill.relative_path == "valid/SKILL.md"
        && skill.missing
        && skill.error.is_none()));
    let home = client
        .get(&server.base)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(home.contains(&format!("読み取りエラーを確認・修正 ({})", errors.total)));
    let error_page = client
        .get(format!("{}/?status=error", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(error_page.contains(&format!("class=\"count\">{}</span>", errors.total)));
}

#[tokio::test]
async fn forget_missing_checks_paths_and_deletes_filtered_records_across_pages() {
    let root = common::isolated_root("forget-missing");
    let source = root.join("source");
    for i in 0..101 {
        let dir = source.join(format!("repo/old-{i:03}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: old-{i:03}\ndescription: old\n---\nBody"),
        )
        .unwrap();
    }
    fs::create_dir_all(source.join("repo/.git")).unwrap();
    fs::create_dir_all(source.join("keep")).unwrap();
    fs::write(
        source.join("keep/SKILL.md"),
        "---\nname: keep\ndescription: keep\n---\nBody",
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    let old_id = library
        .search(
            SearchQuery {
                q: "old-000".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills[0]
        .id
        .clone();
    library.set_codex_policy(&old_id, false, true).unwrap();
    let db = rusqlite::Connection::open(root.join("data/library.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO history(skill_id,content,reason) VALUES(?1,'before','test')",
        [&old_id],
    )
    .unwrap();
    fs::rename(source.join("repo"), root.join("retired")).unwrap();
    fs::create_dir_all(source.join("repo/.git")).unwrap();
    library.scan().unwrap();
    let state = AppState::new(library.clone());
    let token = state.csrf.to_string();
    let server = common::HttpServer::start(state).await;
    let client = common::no_redirect_client();
    let post = |csrf: &str, count: usize| {
        common::form_post(&client, format!("{}/missing/forget", server.base))
        .body(format!("csrf={csrf}&expected={count}&repository_source=test&repository=repo&q=old&tag=&category="))
    };
    let page = client
        .get(format!("{}/?status=missing", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("action=\"/missing/forget\""));
    assert!(page.contains("name=\"expected\" value=\"101\""));
    assert_eq!(post("invalid", 101).send().await.unwrap().status(), 403);
    assert!(
        !post(&token, 100)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    // 索引が不在でもファイルが復活していたら、全件を保持する。
    fs::create_dir_all(source.join("repo/old-000")).unwrap();
    fs::rename(
        root.join("retired/old-000/SKILL.md"),
        source.join("repo/old-000/SKILL.md"),
    )
    .unwrap();
    assert!(
        !post(&token, 101)
            .send()
            .await
            .unwrap()
            .status()
            .is_redirection()
    );
    fs::rename(
        source.join("repo/old-000/SKILL.md"),
        root.join("restored.md"),
    )
    .unwrap();
    fs::rename(&source, root.join("offline")).unwrap();
    assert!(
        !post(&token, 101)
            .send()
            .await
            .unwrap()
            .status()
            .is_redirection()
    );
    fs::rename(root.join("offline"), &source).unwrap();
    assert_eq!(
        library
            .search(
                SearchQuery {
                    status: "missing".into(),
                    ..Default::default()
                },
                false
            )
            .unwrap()
            .total,
        101
    );
    let deleted = post(&token, 101).send().await.unwrap();
    assert!(deleted.status().is_redirection());
    let location = deleted.headers()["location"].to_str().unwrap();
    assert!(location.contains("status=missing&message="));
    let completed = client
        .get(format!("{}{location}", server.base))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(completed.contains("不在スキルの登録情報と履歴を削除しました。"));
    assert!(!completed.contains("action=\"/missing/forget\""));
    assert_eq!(
        library.search(SearchQuery::default(), false).unwrap().total,
        1
    );
    assert!(source.join("keep/SKILL.md").is_file());
    assert!(root.join("retired/old-001/SKILL.md").is_file());
    let histories: i64 = db
        .query_row(
            "SELECT count(*) FROM history WHERE skill_id=?1",
            [&old_id],
            |r| r.get(0),
        )
        .unwrap();
    let policies: i64 = db
        .query_row(
            "SELECT count(*) FROM settings WHERE key=?1",
            [format!("codex_policy:{old_id}")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((histories, policies), (0, 0));
    assert_eq!(
        library
            .search(
                SearchQuery {
                    q: "old".into(),
                    ..Default::default()
                },
                false
            )
            .unwrap()
            .total,
        0
    );
    assert!(
        !post(&token, 101)
            .send()
            .await
            .unwrap()
            .status()
            .is_redirection()
    );
}

#[tokio::test]
async fn repository_bulk_form_validates_input_and_updates_all_selected_pages() {
    let root = common::isolated_root("repository-bulk-http");
    let source = root.join("source");
    let special = "repo & 日本語 + %";
    for repository in ["repo", special, "unselected"] {
        fs::create_dir_all(source.join(repository).join(".git")).unwrap();
    }
    for folder in (0..4)
        .map(|i| format!("repo/skill-{i:02}"))
        .chain([format!("{special}/one"), "unselected/one".into()])
    {
        fs::create_dir_all(source.join(&folder)).unwrap();
        fs::write(
            source.join(&folder).join("SKILL.md"),
            format!(
                "---\nname: {}\ndescription: Bulk form fixture\n---\nOriginal body\n",
                folder.replace('/', "-")
            ),
        )
        .unwrap();
    }
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("local", &source).unwrap();
    fs::rename(
        source.join("repo/skill-02/SKILL.md"),
        source.join("repo/skill-02/retired.txt"),
    )
    .unwrap();
    fs::write(
        source.join("repo/skill-03/SKILL.md"),
        "---\nname: [broken\n---\ninvalid",
    )
    .unwrap();
    library.scan().unwrap();
    // 新規スキルは走査で公開状態になる。この検証は一括設定の前後の公開状態を比べるため、
    // 準備段階で全件を明示的に未公開へ戻す。
    let ids: Vec<String> = library
        .search(
            SearchQuery {
                limit: 100,
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills
        .into_iter()
        .map(|skill| skill.id)
        .collect();
    assert_eq!(ids.len(), 6);
    for id in &ids {
        library.set_published(id, false).unwrap();
    }
    library.set_codex_enabled(true).unwrap();
    let control = library.clone();
    let state = AppState::new(library);
    let token = state.csrf.to_string();
    let server = common::HttpServer::start(state).await;
    let client = Client::new();
    let post = |fields: &[(String, String)]| {
        let encode = |value: &str| {
            value
                .bytes()
                .map(|byte| format!("%{byte:02X}"))
                .collect::<String>()
        };
        let body = fields
            .iter()
            .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        common::form_post(&client, format!("{}/repositories/bulk", server.base)).body(body)
    };
    let scope = |repository: &str| {
        serde_json::json!({
            "repository_source": "local", "repository": repository
        })
        .to_string()
    };
    let valid = vec![
        ("csrf".to_owned(), token),
        ("published".into(), "true".into()),
        ("codex_mode".into(), "automatic".into()),
        ("selected".into(), scope("repo")),
        ("selected".into(), scope(special)),
        ("selected".into(), scope("repo")),
    ];
    let top = client
        .get(&server.base)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(top.contains("action=\"/repositories/bulk\""));
    assert!(top.contains("data-count=\"2\""));
    // 取得元の絞り込みリンクが、特殊文字を含むリポジトリ名をバイト単位で符号化する。
    assert!(top.contains("repository=repo%20%26%20%E6%97%A5%E6%9C%AC%E8%AA%9E%20%2B%20%25"));
    assert!(top.contains("対象件数はスキャン索引に基づきます。"));
    for (key, replacement) in [
        ("csrf", "invalid"),
        ("published", "yes"),
        ("codex_mode", "invalid"),
        ("selected", "not-json"),
    ] {
        let mut fields = valid.clone();
        fields.iter_mut().find(|(name, _)| name == key).unwrap().1 = replacement.into();
        let response = post(&fields).send().await.unwrap();
        assert_eq!(
            response.status().as_u16(),
            if key == "csrf" { 403 } else { 400 }
        );
    }
    for key in ["csrf", "published", "codex_mode"] {
        let mut fields = valid.clone();
        fields.push(fields.iter().find(|(name, _)| name == key).unwrap().clone());
        assert_eq!(post(&fields).send().await.unwrap().status().as_u16(), 400);
        fields.retain(|(name, _)| name != key);
        assert_eq!(post(&fields).send().await.unwrap().status().as_u16(), 400);
    }
    for (has_selection, published, mode, message) in [
        (
            false,
            "invalid",
            "invalid",
            "取得元を1件以上選んでください。",
        ),
        (true, "invalid", "invalid", "公開状態が不正です。"),
        (true, "", "invalid", "呼び出し方式を選択してください。"),
        (
            true,
            "",
            "",
            "変更する公開状態・呼び出し方式を指定してください。",
        ),
    ] {
        let mut fields = valid.clone();
        fields
            .iter_mut()
            .find(|(name, _)| name == "published")
            .unwrap()
            .1 = published.into();
        fields
            .iter_mut()
            .find(|(name, _)| name == "codex_mode")
            .unwrap()
            .1 = mode.into();
        if !has_selection {
            fields.retain(|(name, _)| name != "selected");
        }
        let response = post(&fields).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 400);
        assert!(response.text().await.unwrap().contains(message));
    }
    let mut unknown = valid.clone();
    unknown.push(("selected".into(), scope("unknown")));
    assert_eq!(post(&unknown).send().await.unwrap().status().as_u16(), 400);
    assert!(
        control
            .search(SearchQuery::default(), true)
            .unwrap()
            .skills
            .is_empty()
    );
    let result = post(&valid).send().await.unwrap();
    assert!(result.status().is_success());
    assert_eq!(result.url().path(), "/");
    let body = result.text().await.unwrap();
    assert!(body.contains("3件を変更しました: "));
    assert!(body.contains("2件は対象外でした。"));
    let all = control
        .search(
            SearchQuery {
                limit: 100,
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills;
    assert_eq!(all.len(), 6);
    assert_eq!(all.iter().filter(|skill| skill.published).count(), 3);
    for skill in all {
        let selected = !skill.relative_path.starts_with("unselected/")
            && !skill.missing
            && skill.error.is_none();
        assert_eq!(skill.published, selected);
        let policy = control.codex_policy(&skill.id).unwrap();
        assert_eq!((policy.automatic, policy.command), (selected, selected));
    }
    let codex = control.codex_settings().unwrap();
    assert!(codex.last_error.is_empty(), "{}", codex.last_error);
    assert_eq!(codex.exported, 3);
    assert_eq!(
        fs::read_to_string(source.join("repo/skill-00/SKILL.md")).unwrap(),
        "---\nname: repo-skill-00\ndescription: Bulk form fixture\n---\nOriginal body\n"
    );

    // 取得元が未確認なら、古い索引に有効な行が残っていても対象件数を表示しない。
    fs::rename(&source, root.join("offline-source")).unwrap();
    rusqlite::Connection::open(root.join("data/library.sqlite3"))
        .unwrap()
        .execute("DELETE FROM settings WHERE key LIKE 'repositories:%'", [])
        .unwrap();
    let group = control.repository_groups().unwrap().remove(0);
    assert!(group.unknown && group.available > 0);
    let unknown = client
        .get(&server.base)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let card = unknown
        .split("<div class=\"repository-card\">")
        .nth(1)
        .unwrap();
    assert!(card.contains("取得元を確認できません"));
    assert!(card.contains("disabled"));
    assert!(!card.contains("<span>対象:"));
}

#[tokio::test]
async fn repository_selection_scopes_search_counts_and_pagination() {
    let root = common::isolated_root("repositories");
    let source = root.join("source");
    fs::create_dir_all(source.join("repo/.git")).unwrap();
    fs::create_dir_all(source.join("empty/.git")).unwrap();
    fs::create_dir_all(source.join(".git")).unwrap();
    fs::create_dir_all(source.join("repo-extra")).unwrap();
    fs::write(
        source.join("repo-extra/.git"),
        "gitdir: ../../unread-target",
    )
    .unwrap();
    for (folder, name) in (0..52)
        .map(|i| (format!("repo/skill-{i:02}"), format!("skill-{i:02}")))
        .chain([
            ("repo-extra/other".into(), "other-repository".into()),
            ("personal".into(), "personal-only".into()),
        ])
    {
        fs::create_dir_all(source.join(&folder)).unwrap();
        fs::write(
            source.join(folder).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Searchable example\n---\nBody\n"),
        )
        .unwrap();
    }
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    for skill in library
        .search(
            SearchQuery {
                limit: 100,
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills
    {
        library
            .set_metadata(
                &skill.id,
                SkillMetadata {
                    tags: vec!["chosen".into()],
                    category: "tools".into(),
                    published: false,
                },
            )
            .unwrap();
    }
    // 移動前の索引を残し、カードと状態フィルターに不在を含める。
    fs::rename(
        source.join("repo/skill-00/SKILL.md"),
        source.join("repo/skill-00/retired.txt"),
    )
    .unwrap();
    library.scan().unwrap();
    let standalone = root.join("standalone");
    fs::create_dir_all(standalone.join(".git")).unwrap();
    fs::create_dir_all(standalone.join("one")).unwrap();
    fs::write(
        standalone.join("one/SKILL.md"),
        "---\nname: standalone-skill\ndescription: Standalone repository\n---\nBody\n",
    )
    .unwrap();
    library.add_source("standalone", &standalone).unwrap();
    // 旧DBのアップグレードを再現する。手動走査なしで起動時に種別を保存する。
    rusqlite::Connection::open(root.join("data/library.sqlite3"))
        .unwrap()
        .execute("DELETE FROM settings WHERE key LIKE 'repositories:%'", [])
        .unwrap();
    drop(library);
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    assert!(
        rusqlite::Connection::open(root.join("data/library.sqlite3"))
            .unwrap()
            .query_row(
                "SELECT count(*) FROM settings WHERE key LIKE 'repositories:%'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap()
            >= 2
    );
    let control = library.clone();
    let state = AppState::new(library);
    let token = state.csrf.to_string();
    let selected_id = state
        .library
        .search(
            SearchQuery {
                q: "skill-01".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills[0]
        .id
        .clone();
    let server = common::HttpServer::start(state).await;
    let client = Client::new();
    let base = server.base.clone();
    let get = |query: &str| client.get(format!("{base}/{query}"));
    let top = get("").send().await.unwrap().text().await.unwrap();
    // 最初の画面から全スキルを一覧し、取得元ごとの一括設定は折りたたんで併置する。
    assert!(top.contains("<table>") && top.contains("id=\"repository-bulk-form\""));
    fs::create_dir_all(root.join("standalone").join("empty/.git")).unwrap();
    control.scan().unwrap();
    assert!(
        control
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.source == "standalone"
                && group.repository == "empty"
                && group.count == 0)
    );
    assert!(
        !control
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.source == "standalone" && group.repository == ".")
    );
    fs::rename(
        root.join("standalone").join("empty"),
        root.join("retired-empty"),
    )
    .unwrap();
    control.scan().unwrap();
    assert!(
        control
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.source == "standalone" && group.repository == ".")
    );
    assert!(
        !control
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.source == "standalone" && group.repository == "empty")
    );
    // 最初の画面でもスキルを一覧し、取得元への入口はフォルダーのメニューと一括設定に残す。
    assert!(top.contains("skill-name"));
    assert!(top.contains("repository=repo-extra"));
    assert!(top.contains("repository=empty"));
    assert!(!top.contains("repository_source=test&#38;repository=."));
    assert!(top.contains("repository=repo\""));
    assert!(top.contains("repository=\""));
    assert!(top.contains("現在のファイル: 51 · 見つからない: 1</span>"));
    // 検索語や条件で絞り込んだ一覧には、取得元ごとの一括設定を出さない。
    for narrowed in ["?q=skill", "?tag=chosen"] {
        let body = get(narrowed).send().await.unwrap().text().await.unwrap();
        assert!(!body.contains("id=\"repository-bulk-form\""), "{narrowed}");
    }
    // 登録のないフォルダーの指定は、全体の一覧ではなく「見つからない」画面にする。
    let unknown_source = get("?source=nope").send().await.unwrap();
    assert_eq!(unknown_source.status(), reqwest::StatusCode::NOT_FOUND);
    let body = unknown_source.text().await.unwrap();
    assert!(body.contains("この取得元（フォルダー）は見つかりません。"));
    assert!(!body.contains("skill-name"));
    // 操作は完了しているため、通知を付けた戻り先は全体の一覧にする。
    for gone in [
        "?source=nope&status=missing&message=skills-updated",
        "?repository_source=nope&repository=x&message=skills-updated",
    ] {
        let response = get(gone).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{gone}");
        assert_eq!(response.url().query(), Some("message=skills-updated"));
    }
    // フォルダーの一覧は設定画面にも出し、ライブラリでは表示中の項目だけを選択中にする。
    let folder_nav = |body: &str| {
        let start = body.find("<nav class=\"folder-nav\"").unwrap();
        body[start..start + body[start..].find("</nav>").unwrap()].to_owned()
    };
    let settings = folder_nav(&get("settings").send().await.unwrap().text().await.unwrap());
    assert!(settings.contains("href=\"/?source=test\""));
    assert!(settings.contains("repository=repo\""));
    assert!(!settings.contains("aria-current"));
    let page = get("?repository_source=test&repository=repo")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let page_nav = folder_nav(&page);
    assert_eq!(page_nav.matches("aria-current").count(), 1);
    assert!(page_nav.contains("repository=repo\" title=\"repo\" aria-current=\"page\""));
    assert!(page.contains("<table>"));
    assert!(!page.contains("skill-00"));
    assert!(page.contains("skill-01"));
    let all = get("?repository_source=test&repository=repo&status=all")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(all.contains("skill-00"));
    assert!(all.contains("skill-01"));
    assert!(!page.contains("other-repository"));
    assert!(!page.contains("personal-only"));
    assert!(page.contains("repository_source=test&#38;repository=repo&#38;q="));
    assert!(page.contains("offset=50"));
    let filtered = get("?repository_source=test&repository=repo&q=skill&tag=chosen&category=tools&status=unpublished").send().await.unwrap().text().await.unwrap();
    assert!(filtered.contains("q=skill&#38;source=test&#38;tag=chosen&#38;category=tools&#38;status=unpublished&#38;offset=50"));
    let next = get("?repository_source=test&repository=repo&offset=50")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(next.contains("skill-51"));
    assert!(!next.contains("skill-00"));
    let personal = get("?repository_source=test&repository=")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(personal.contains("personal-only"));
    assert!(!personal.contains("skill-00"));
    assert!(!personal.contains("other-repository"));
    let missing = get("?repository_source=test&repository=repo&status=missing&q=skill&tag=chosen&category=tools&source=wrong").send().await.unwrap().text().await.unwrap();
    assert!(missing.contains("skill-00"));
    assert!(!missing.contains("skill-01"));
    let empty = get("?repository_source=test&repository=unknown")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(empty.contains("該当するスキルはありません"));
    assert!(!empty.contains("<table>"));
    let unselected = get("?q=skill&category=tools")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // 取得元を選ばない検索は、全フォルダーを対象に条件を保ったまま表示する。
    assert!(unselected.contains("すべてのスキル") && unselected.contains("value=\"tools\""));
    let standalone = get("?repository_source=standalone&repository=.")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(standalone.contains("standalone-skill"));
    assert!(!standalone.contains("personal-only"));
    let detail = get(&format!("skills/{selected_id}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // 戻る入口は全体の一覧（JavaScriptが条件を復元する）。取得元への移動はパンくずにする。
    assert!(detail.contains("class=\"back\" href=\"/\" data-library-link"));
    assert!(breadcrumb(&detail).contains("href=\"/?repository_source=test&#38;repository=repo\""));
    let folder_nav = detail.split("class=\"folder-nav\"").nth(1).unwrap();
    let folder_nav = folder_nav.split("</nav>").next().unwrap();
    assert_eq!(folder_nav.matches("aria-current=\"location\"").count(), 1);
    for action in ["scan", "bulk"] {
        let response = common::form_post(&client, format!("{base}/{action}"))
            .body(format!("csrf={token}&repository_source=test&repository=repo&selected={selected_id}&published=true&tags="))
            .send().await.unwrap();
        assert!(response.status().is_success());
        assert!(
            response
                .url()
                .query()
                .unwrap()
                .contains("repository_source=test&repository=repo&")
        );
        let body = response.text().await.unwrap();
        assert!(body.contains("<table>"));
        assert!(body.contains("skill-01"));
        assert!(!body.contains("personal-only"));
    }
    let top = common::form_post(&client, format!("{base}/scan"))
        .body(format!("csrf={token}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(top.contains("<table>"));
    fs::rename(source.join("repo"), root.join("offline-repo")).unwrap();
    control.scan().unwrap();
    let groups = control.repository_groups().unwrap();
    let repository = groups
        .iter()
        .find(|group| group.source == "test" && group.repository == "repo")
        .unwrap();
    assert_eq!((repository.count, repository.missing), (52, 52));
    assert_eq!(
        groups
            .iter()
            .find(|group| group.source == "test" && group.repository.is_empty())
            .unwrap()
            .count,
        1
    );
    fs::rename(&source, root.join("offline-source")).unwrap();
    control.scan().unwrap();
    let reopened = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    assert!(
        reopened
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.source == "test" && group.repository == "empty" && group.count == 0)
    );
    assert!(
        reopened
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.source == "test" && group.repository == "repo" && group.count == 52)
    );
    let offline = get("?repository_source=test&repository=repo&status=missing")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(offline.contains("skill-00"));
    assert!(!offline.contains("personal-only"));
    fs::create_dir_all(root.join("standalone/old-child/.git")).unwrap();
    fs::write(
        root.join("standalone/old-child/SKILL.md"),
        "---\nname: retired-child\ndescription: Previous child repository\n---\nBody\n",
    )
    .unwrap();
    control.scan().unwrap();
    fs::rename(
        root.join("standalone/old-child"),
        root.join("offline-old-child"),
    )
    .unwrap();
    control.scan().unwrap();
    let groups = control.repository_groups().unwrap();
    assert!(
        groups.iter().any(|group| group.source == "standalone"
            && group.repository == "."
            && group.count == 1)
    );
    assert!(groups.iter().any(|group| group.source == "standalone"
        && group.repository == "old-child"
        && group.count == 1
        && group.missing == 1));
    let current = get("?repository_source=standalone&repository=.")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(current.contains("standalone-skill"));
    assert!(!current.contains("retired-child"));
    let previous = get("?repository_source=standalone&repository=old-child&status=missing")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(previous.contains("retired-child"));
    assert!(!previous.contains("standalone-skill"));
    // 初回から取得元を確認できない場合、個人スキルと誤分類せず明示する。
    rusqlite::Connection::open(root.join("data/library.sqlite3"))
        .unwrap()
        .execute("DELETE FROM settings WHERE key LIKE 'repositories:%'", [])
        .unwrap();
    let unknown = get("").send().await.unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::OK);
    assert!(
        unknown
            .text()
            .await
            .unwrap()
            .contains("取得元を確認できません")
    );
    let unknown = get("?repository_source=test&repository=repo")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::BAD_REQUEST);
    let unavailable_detail = get(&format!("skills/{selected_id}")).send().await.unwrap();
    assert_eq!(unavailable_detail.status(), reqwest::StatusCode::OK);
    // 取得元を確認できない場合、パンくずは警告を表示するフォルダー全体の表示を指す。
    let unavailable_detail = unavailable_detail.text().await.unwrap();
    assert!(breadcrumb(&unavailable_detail).contains("href=\"/?source=test\""));
    let normal = get("?repository_source=standalone&repository=.")
        .send()
        .await
        .unwrap();
    assert_eq!(normal.status(), reqwest::StatusCode::OK);
    assert!(normal.text().await.unwrap().contains("standalone-skill"));
    let normal_id = control
        .search(
            SearchQuery {
                q: "standalone-skill".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills[0]
        .id
        .clone();
    let normal = get(&format!("skills/{normal_id}")).send().await.unwrap();
    assert_eq!(normal.status(), reqwest::StatusCode::OK);
}

fn write_skill(dir: std::path::PathBuf, name: &str) {
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name} skill\n---\nBody"),
    )
    .unwrap();
}

#[tokio::test]
async fn repository_link_comes_from_gitmodules_or_origin_and_is_hidden_without_url() {
    let root = common::isolated_root("repository-link");
    let source = root.join("source");
    write_skill(source.join("sub/s"), "sub-skill");
    write_skill(source.join("plain/s"), "plain-skill");
    write_skill(source.join("nourl/s"), "nourl-skill");
    write_skill(source.join("local/s"), "local-skill");
    fs::write(source.join("sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();
    fs::write(
        source.join(".gitmodules"),
        "[submodule \"sub\"]\n\tpath = sub\n\turl = git@github.com:owner/sub.git\n",
    )
    .unwrap();
    fs::create_dir_all(source.join("plain/.git")).unwrap();
    fs::write(
        source.join("plain/.git/config"),
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://user:secret@example.com/o/plain.git\n",
    )
    .unwrap();
    fs::create_dir_all(source.join("nourl/.git")).unwrap();
    fs::create_dir_all(source.join("local/.git")).unwrap();
    fs::write(
        source.join("local/.git/config"),
        "[remote \"origin\"]\n\turl = ../elsewhere.git\n",
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    let id = |q: &str| {
        library
            .search(
                SearchQuery {
                    q: q.into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap()
            .skills[0]
            .id
            .clone()
    };
    let (sub, plain, nourl, local) = (
        id("sub-skill"),
        id("plain-skill"),
        id("nourl-skill"),
        id("local-skill"),
    );
    let state = AppState::new(library);
    let server = common::HttpServer::start(state).await;
    let client = Client::new();
    let page = |path: String| {
        let client = client.clone();
        let url = format!("{}/{path}", server.base);
        async move { client.get(url).send().await.unwrap().text().await.unwrap() }
    };
    let link = |url: &str| {
        format!("href=\"{url}\" target=\"_blank\" rel=\"noopener noreferrer\">リポジトリを開く")
    };
    let all = page(String::new()).await;
    assert!(all.contains(&link("https://github.com/owner/sub")));
    assert!(all.contains(&link("https://example.com/o/plain")));
    assert!(!all.contains("secret"));
    for (repository, url) in [
        ("sub", "https://github.com/owner/sub"),
        ("plain", "https://example.com/o/plain"),
    ] {
        let filtered = page(format!("?repository_source=test&repository={repository}")).await;
        assert!(filtered.contains(&link(url)), "{repository}");
    }
    for (skill, url) in [
        (&sub, "https://github.com/owner/sub"),
        (&plain, "https://example.com/o/plain"),
    ] {
        assert!(page(format!("skills/{skill}")).await.contains(&link(url)));
    }
    for (repository, skill) in [("nourl", &nourl), ("local", &local)] {
        let filtered = page(format!("?repository_source=test&repository={repository}")).await;
        assert!(filtered.contains("repository=") && !filtered.contains("リポジトリを開く"));
        assert!(
            !page(format!("skills/{skill}"))
                .await
                .contains("リポジトリを開く")
        );
    }
}

fn file_link(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(target, link);
}

fn origin_config(url: &str) -> String {
    format!("[remote \"origin\"]\n\turl = {url}\n")
}

fn submodule_config(url: &str) -> String {
    format!("[submodule \"sub\"]\n\tpath = sub\n\turl = {url}\n")
}

#[test]
fn repository_url_ignores_linked_config_and_gitdir_outside_the_source() {
    let root = common::isolated_root("repository-url-unsafe");
    let source = root.join("source");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("config"),
        origin_config("https://example.com/o/outside"),
    )
    .unwrap();
    fs::write(
        outside.join("modules"),
        submodule_config("https://example.com/o/linked"),
    )
    .unwrap();
    for name in ["sub", "cfg"] {
        write_skill(source.join(name).join("s"), &format!("{name}-skill"));
    }
    fs::create_dir_all(source.join("sub/.git")).unwrap();
    fs::write(
        source.join("sub/.git/config"),
        origin_config("https://example.com/o/real"),
    )
    .unwrap();
    fs::create_dir_all(source.join("cfg/.git")).unwrap();
    let linked = file_link(&outside.join("modules"), &source.join(".gitmodules"))
        .and_then(|()| file_link(&outside.join("config"), &source.join("cfg/.git/config")));
    if linked.is_err() {
        eprintln!("skipped: cannot create file symlinks in this environment");
        return;
    }
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    assert_eq!(
        library.repository_url("test", "sub").as_deref(),
        Some("https://example.com/o/real")
    );
    assert_eq!(library.repository_url("test", "cfg"), None);
}

#[test]
fn repository_url_ignores_gitdir_outside_the_source() {
    let root = common::isolated_root("repository-url-escape");
    let source = root.join("source");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("config"),
        origin_config("https://example.com/o/outside"),
    )
    .unwrap();
    write_skill(source.join("escape/s"), "escape-skill");
    fs::write(source.join("escape/.git"), "gitdir: ../../outside\n").unwrap();
    write_skill(source.join("inside/s"), "inside-skill");
    fs::write(source.join("inside/.git"), "gitdir: ../.modules/inside\n").unwrap();
    fs::create_dir_all(source.join(".modules/inside")).unwrap();
    fs::write(
        source.join(".modules/inside/config"),
        origin_config("https://example.com/o/inside"),
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    assert_eq!(library.repository_url("test", "escape"), None);
    assert_eq!(
        library.repository_url("test", "inside").as_deref(),
        Some("https://example.com/o/inside")
    );
}

#[test]
fn repository_url_is_kept_while_detection_fails_and_refreshed_after_reconnect() {
    let root = common::isolated_root("repository-url-offline");
    let source = root.join("source");
    write_skill(source.join("sub/s"), "sub-skill");
    fs::create_dir_all(source.join("sub/.git")).unwrap();
    fs::write(
        source.join(".gitmodules"),
        submodule_config("https://example.com/o/first"),
    )
    .unwrap();
    let library = Library::open_for_user(&root.join("data"), &root.join("home"), None).unwrap();
    library.add_source("test", &source).unwrap();
    let url = || library.repository_url("test", "sub");
    assert_eq!(url().as_deref(), Some("https://example.com/o/first"));
    fs::rename(&source, root.join("offline")).unwrap();
    let _ = library.scan();
    assert_eq!(url().as_deref(), Some("https://example.com/o/first"));
    fs::rename(root.join("offline"), &source).unwrap();
    fs::write(
        source.join(".gitmodules"),
        submodule_config("https://example.com/o/second"),
    )
    .unwrap();
    library.scan().unwrap();
    assert_eq!(url().as_deref(), Some("https://example.com/o/second"));
}

fn breadcrumb(page: &str) -> &str {
    let after = page.split("class=\"breadcrumb\"").nth(1).unwrap();
    after.split("</nav>").next().unwrap()
}
