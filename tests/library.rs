use skilvella::{
    library::Library,
    model::{CodexSkillPolicy, RepositorySelection, SearchQuery, SkillMetadata},
};
use std::{fs, path::PathBuf};

fn fixture() -> (PathBuf, Library, PathBuf) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-library")
        .join(format!("library-test-{}", uuid::Uuid::new_v4()));
    let source = base.join("source");
    fs::create_dir_all(source.join("alpha")).unwrap();
    fs::write(source.join("alpha/SKILL.md"), skill("日本語検索", "初版")).unwrap();
    fs::write(source.join("alpha/reference.txt"), "one\ntwo\nthree\n").unwrap();
    let library = Library::open(&base.join("data")).unwrap();
    library.add_source("local", &source).unwrap();
    unpublish_all(&library);
    (base, library, source)
}
fn skill(name: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: Description for a skill\ncustom: preserved\n---\n{body}\n"
    )
}
/// 新規スキルは走査で公開状態になる。未公開スキルの扱いを検証するテストは、準備段階で全件を明示的に未公開へ戻す。
fn unpublish_all(l: &Library) {
    // 検索は1回あたり最大100件のため、全件を取り切るまでoffsetを進める。
    let mut ids = Vec::new();
    loop {
        let page = l
            .search(
                SearchQuery {
                    limit: 100,
                    offset: ids.len(),
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        if page.skills.is_empty() {
            break;
        }
        ids.extend(page.skills.into_iter().map(|skill| skill.id));
    }
    // 1件ずつのトランザクションを避け、一括設定で1回にまとめる。
    l.bulk_settings(&ids, Some(false), &[], None).unwrap();
}
fn id(l: &Library) -> String {
    l.search(SearchQuery::default(), false).unwrap().skills[0]
        .id
        .clone()
}
fn publish(l: &Library, id: &str) {
    l.set_metadata(
        id,
        SkillMetadata {
            tags: vec!["仕事".into(), "rust".into()],
            category: "development".into(),
            published: true,
        },
    )
    .unwrap();
}

fn repository_bulk_fixture() -> (PathBuf, Library, PathBuf) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-library")
        .join(format!("repository-bulk-{}", uuid::Uuid::new_v4()));
    let source = base.join("source");
    for repo in ["repo", "repo-extra", "peer", "empty"] {
        fs::create_dir_all(source.join(repo).join(".git")).unwrap();
    }
    for folder in (0..103).map(|i| format!("repo/skill-{i:03}")).chain([
        "repo-extra/one".into(),
        "peer/one".into(),
        "personal".into(),
    ]) {
        fs::create_dir_all(source.join(&folder)).unwrap();
        fs::write(
            source.join(&folder).join("SKILL.md"),
            skill(&folder.replace('/', "-"), "original"),
        )
        .unwrap();
    }
    let library = Library::open_for_user(&base.join("data"), &base.join("home"), None).unwrap();
    library.add_source("local", &source).unwrap();
    unpublish_all(&library);
    (base, library, source)
}

fn repository_scope(source: &str, repository: &str) -> RepositorySelection {
    RepositorySelection {
        repository_source: source.into(),
        repository: repository.into(),
    }
}

#[test]
fn repository_bulk_updates_all_selected_skills_and_preserves_files_and_history() {
    let (base, library, source) = repository_bulk_fixture();
    fs::rename(
        source.join("repo/skill-101/SKILL.md"),
        source.join("repo/skill-101/retired.txt"),
    )
    .unwrap();
    fs::write(
        source.join("repo/skill-102/SKILL.md"),
        "---\nname: [broken\n---\ninvalid",
    )
    .unwrap();
    library.scan().unwrap();
    let groups = library.repository_groups().unwrap();
    let repo = groups
        .iter()
        .find(|group| group.repository == "repo")
        .unwrap();
    assert_eq!((repo.count, repo.missing, repo.available), (103, 1, 101));
    // カード取得後に増えたスキルもPOST時点の対象へ含める。
    let added = library
        .create_skill("local", "repo/new", &skill("new", "new file"))
        .unwrap();
    let before = library.detail(&added, false).unwrap();
    library
        .save_content(&added, &before.revision, &skill("new", "edited file"))
        .unwrap();
    let before = library.detail(&added, false).unwrap();
    let snapshots: Vec<_> = (0..101)
        .map(|i| {
            let path = source.join(format!("repo/skill-{i:03}/SKILL.md"));
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    let policy = CodexSkillPolicy {
        automatic: true,
        command: true,
    };
    assert_eq!(
        library
            .bulk_repository_settings(
                &[
                    repository_scope("local", "repo"),
                    repository_scope("local", "peer"),
                    repository_scope("local", "repo"),
                ],
                Some(true),
                Some(policy.clone())
            )
            .unwrap(),
        (103, 2)
    );
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    let count = |sql: &str| db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT count(*) FROM skills WHERE published=1"), 103);
    assert_eq!(
        count("SELECT count(*) FROM skills WHERE published=1 AND (missing=1 OR error IS NOT NULL)"),
        0
    );
    assert_eq!(
        count("SELECT count(*) FROM settings WHERE key LIKE 'codex_policy:%'"),
        103
    );
    for repository in ["repo-extra", ""] {
        let unselected = library
            .search_repository(
                SearchQuery::default(),
                repository_scope("local", repository),
            )
            .unwrap();
        assert_eq!(unselected.total, 1);
        assert!(!unselected.skills[0].published);
        assert_eq!(
            library.codex_policy(&unselected.skills[0].id).unwrap(),
            CodexSkillPolicy::default()
        );
    }
    assert_eq!(library.codex_policy(&added).unwrap(), policy);
    let after = library.detail(&added, false).unwrap();
    assert_eq!(after.content, before.content);
    assert_eq!(
        after.history.iter().map(|h| h.id).collect::<Vec<_>>(),
        before.history.iter().map(|h| h.id).collect::<Vec<_>>()
    );
    for (path, bytes) in snapshots {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(
        fs::read(source.join("repo/new/SKILL.md")).unwrap(),
        before.content.as_bytes()
    );
    assert_eq!(
        library
            .bulk_repository_settings(
                &[repository_scope("local", "")],
                None,
                Some(CodexSkillPolicy {
                    automatic: false,
                    command: true
                })
            )
            .unwrap(),
        (1, 0)
    );
    let standalone = base.join("standalone");
    fs::create_dir_all(standalone.join(".git")).unwrap();
    fs::create_dir_all(standalone.join("one")).unwrap();
    fs::write(standalone.join("one/SKILL.md"), skill("standalone", "body")).unwrap();
    library.add_source("standalone", &standalone).unwrap();
    assert_eq!(
        library
            .bulk_repository_settings(&[repository_scope("standalone", ".")], Some(true), None)
            .unwrap(),
        (1, 0)
    );
    // 一括設定の結果は新規スキルへ継承しない。公開状態は一括設定ではなく走査の既定（公開）で決まり、
    // Codex同期方針は一括設定の値を引き継がず既定値のままになる。
    let later = library
        .create_skill("local", "repo/later", &skill("later", "body"))
        .unwrap();
    assert!(library.detail(&later, false).unwrap().summary.published);
    assert_eq!(
        library.codex_policy(&later).unwrap(),
        CodexSkillPolicy::default()
    );
}

#[test]
fn repository_bulk_rejects_invalid_scopes_and_rolls_back_stale_publication() {
    let (base, library, source) = repository_bulk_fixture();
    let selected = repository_scope("local", "repo");
    let policy = CodexSkillPolicy {
        automatic: true,
        command: true,
    };
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    let unchanged = || {
        assert_eq!(
            db.query_row("SELECT count(*) FROM skills WHERE published=1", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM settings WHERE key LIKE 'codex_policy:%'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    };
    assert!(
        library
            .bulk_repository_settings(&[], Some(true), None)
            .is_err()
    );
    assert!(
        library
            .bulk_repository_settings(std::slice::from_ref(&selected), None, None)
            .is_err()
    );
    for invalid in [
        repository_scope("unknown", "repo"),
        repository_scope("local", "unknown"),
        repository_scope("local", "empty"),
    ] {
        assert!(
            library
                .bulk_repository_settings(
                    &[selected.clone(), invalid],
                    Some(true),
                    Some(policy.clone())
                )
                .is_err()
        );
        unchanged();
    }
    // 索引が正常でも、公開直前のファイル再検査で失敗すれば他の対象も戻る。
    let stale = source.join("repo/skill-102/SKILL.md");
    let original = fs::read(&stale).unwrap();
    fs::write(&stale, "---\nname: [broken\n---\nstale").unwrap();
    assert!(
        library
            .bulk_repository_settings(
                std::slice::from_ref(&selected),
                Some(true),
                Some(policy.clone())
            )
            .is_err()
    );
    unchanged();
    fs::write(&stale, original).unwrap();
    fs::write(
        source.join("peer/one/SKILL.md"),
        "---\nname: [broken\n---\ninvalid",
    )
    .unwrap();
    library.scan().unwrap();
    assert!(
        library
            .bulk_repository_settings(
                &[repository_scope("local", "peer")],
                Some(false),
                Some(policy.clone())
            )
            .is_err()
    );
    unchanged();
    // 切断中にキャッシュからカードを表示できても設定は変更しない。
    let disconnected = base.join("disconnected-source");
    fs::rename(&source, &disconnected).unwrap();
    assert!(
        library
            .bulk_repository_settings(
                std::slice::from_ref(&selected),
                Some(false),
                Some(policy.clone())
            )
            .is_err()
    );
    unchanged();
    db.execute(
        "UPDATE settings SET key='test-unknown:' || key WHERE key LIKE 'repositories:%'",
        [],
    )
    .unwrap();
    assert!(
        library
            .repository_groups()
            .unwrap()
            .iter()
            .any(|group| group.unknown)
    );
    assert!(
        library
            .bulk_repository_settings(&[repository_scope("local", "")], Some(true), None)
            .is_err()
    );
    unchanged();
    fs::rename(&disconnected, &source).unwrap();
    library.remove_source("local").unwrap();
    assert!(
        library
            .bulk_repository_settings(&[selected], Some(true), Some(policy))
            .is_err()
    );
    unchanged();

    // 自動選択のみ（automatic=true, command=false）は有効な設定として保存される。
    let (base, library, _source) = repository_bulk_fixture();
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    library
        .bulk_repository_settings(
            &[repository_scope("local", "repo")],
            None,
            Some(CodexSkillPolicy {
                automatic: true,
                command: false,
            }),
        )
        .unwrap();
    assert!(
        db.query_row(
            "SELECT count(*) FROM settings WHERE key LIKE 'codex_policy:%'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap()
            > 0
    );
}

#[test]
fn publication_metadata_history_and_restore_survive_rescan_and_reopen() {
    let (base, library, source) = fixture();
    assert_eq!(library.sources().unwrap()[0].display_name, "local");
    library
        .set_source_display_name("local", "仕事用 🌸")
        .unwrap();
    let id = id(&library);
    // Python hashlibで算出した既知値。依存更新でも既存IDと本文revisionを維持する。
    assert_eq!(
        id,
        "8ca3b665c809f41fd8a3d10fe0d70b0bca0389822cfd888922784f87a4c99556"
    );
    assert_eq!(
        library.detail(&id, false).unwrap().revision,
        "7adc13176e6bbaafac0f0bfc1441aa92bda64f489958c4c9fb42bf946226de6a"
    );
    assert_eq!(
        library.search(SearchQuery::default(), true).unwrap().total,
        0
    );
    assert!(library.detail(&id, true).is_err());
    assert!(library.read_file(&id, "reference.txt", 1, 10).is_err());
    publish(&library, &id);
    let before = library.detail(&id, true).unwrap();
    let updated = skill("日本語検索", "second revision");
    library
        .save_content(&id, &before.revision, &updated)
        .unwrap();
    let edited = library.detail(&id, false).unwrap();
    assert_eq!(edited.history.len(), 1);
    assert_eq!(edited.content, updated);
    library.scan().unwrap();
    library.remove_source("local").unwrap();
    assert_eq!(
        library.search(SearchQuery::default(), false).unwrap().total,
        0
    );
    assert!(source.join("alpha/SKILL.md").is_file());
    library.add_source("local", &source).unwrap();
    drop(library);
    let library = Library::open(&base.join("data")).unwrap();
    assert_eq!(library.sources().unwrap()[0].display_name, "仕事用 🌸");
    let detail = library.detail(&id, true).unwrap();
    assert_eq!(detail.summary.tags, vec!["仕事", "rust"]);
    assert_eq!(detail.summary.category, "development");
    library
        .restore(&id, detail.history[0].id, &detail.revision)
        .unwrap();
    let restored = library.detail(&id, true).unwrap();
    assert_eq!(restored.content, before.content);
    assert_eq!(restored.history.len(), 2);
    let file = library.read_file(&id, "reference.txt", 2, 1).unwrap();
    assert_eq!(file.text, "two");
    assert_eq!(file.total_lines, 3);
    for (content, start, limit, expected, total) in [
        ("", 0, 0, "", 0),
        ("one\r\n\r\nthree\r\n", 0, 0, "one", 3),
        ("one\r\n\r\nthree", 2, 10, "\nthree", 3),
        ("one\n", 2, 1, "", 1),
        ("one\ntwo", usize::MAX, 1, "", 2),
    ] {
        fs::write(source.join("alpha/reference.txt"), content).unwrap();
        let file = library
            .read_file(&id, "reference.txt", start, limit)
            .unwrap();
        assert_eq!(file.text, expected);
        assert_eq!(file.total_lines, total);
        assert_eq!(file.start_line, start.max(1));
    }
    fs::write(source.join("alpha/reference.txt"), "line\n".repeat(1001)).unwrap();
    let file = library
        .read_file(&id, "reference.txt", 1, usize::MAX)
        .unwrap();
    assert_eq!(file.total_lines, 1001);
    assert_eq!(file.text.lines().count(), 1000);
}

#[test]
fn source_counts_preserve_invalid_missing_empty_and_inactive_sources() {
    let (base, library, source) = fixture();
    fs::create_dir_all(source.join("invalid")).unwrap();
    fs::write(source.join("invalid/SKILL.md"), "invalid frontmatter").unwrap();
    library.scan().unwrap();
    let sources = library.sources().unwrap();
    assert_eq!((sources[0].skill_count, sources[0].error_count), (2, 1));
    fs::rename(source.join("invalid"), base.join("retired-invalid")).unwrap();
    library.scan().unwrap();
    let empty = base.join("empty");
    fs::create_dir_all(&empty).unwrap();
    library.add_source("empty", &empty).unwrap();
    let inactive = base.join("inactive");
    fs::create_dir_all(&inactive).unwrap();
    fs::write(inactive.join("SKILL.md"), skill("inactive", "body")).unwrap();
    library.add_source("inactive", &inactive).unwrap();
    library.remove_source("inactive").unwrap();
    let sources = library.sources().unwrap();
    assert_eq!(
        sources
            .iter()
            .map(|s| (s.alias.as_str(), s.skill_count, s.error_count))
            .collect::<Vec<_>>(),
        vec![("empty", 0, 0), ("local", 1, 1)]
    );
}

#[test]
fn forget_missing_preserves_search_filters_and_ignores_page_bounds() {
    let (_base, library, source) = fixture();
    let alpha = id(&library);
    let before = library.detail(&alpha, false).unwrap();
    library
        .save_content(&alpha, &before.revision, &skill("日本語検索", "İSTANBUL"))
        .unwrap();
    let mut ids = vec![alpha.clone()];
    for (folder, body) in [
        ("category", "İSTANBUL"),
        ("tag", "İSTANBUL"),
        ("query", "別の本文"),
    ] {
        ids.push(
            library
                .create_skill(
                    "local",
                    folder,
                    &skill(&format!("日本語検索 {folder}"), body),
                )
                .unwrap(),
        );
    }
    for (index, id) in ids.iter().enumerate() {
        library
            .set_metadata(
                id,
                SkillMetadata {
                    tags: vec![if index == 2 { "別タグ" } else { "絞込" }.into()],
                    category: if index == 1 { "別分類" } else { "分類" }.into(),
                    published: false,
                },
            )
            .unwrap();
    }
    for folder in ["alpha", "category", "tag", "query"] {
        fs::rename(
            source.join(folder).join("SKILL.md"),
            source.join(folder).join("retired.txt"),
        )
        .unwrap();
    }
    library.scan().unwrap();
    let query = SearchQuery {
        q: "日本語 İSTANBUL".into(),
        tag: "絞込".into(),
        category: "分類".into(),
        status: "missing".into(),
        ..Default::default()
    };
    let matching = library.search(query.clone(), false).unwrap();
    assert_eq!(matching.total, 1);
    assert_eq!(matching.skills[0].id, alpha);
    assert_eq!(
        library
            .forget_missing(
                SearchQuery {
                    offset: usize::MAX,
                    limit: 1,
                    ..query
                },
                repository_scope("local", ""),
                1,
            )
            .unwrap(),
        1
    );
    assert!(library.detail(&alpha, false).is_err());
    for id in &ids[1..] {
        assert!(library.detail(id, false).unwrap().summary.missing);
    }
}

#[test]
fn search_matches_stored_category_with_surrounding_whitespace() {
    let (base, library, _source) = fixture();
    let alpha = id(&library);
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    let stored = "\u{a0}\u{3000}分類 A ";
    db.execute(
        "UPDATE skills SET category=?2 WHERE id=?1",
        [&alpha, stored],
    )
    .unwrap();
    for (category, total) in [("分類 A", 1), (stored, 1), ("分類", 0)] {
        let query = SearchQuery {
            category: category.into(),
            ..Default::default()
        };
        assert_eq!(library.search(query, false).unwrap().total, total);
    }
}

#[test]
fn single_updates_keep_unicode_search_and_other_skills_and_scan_repairs_index() {
    let (base, library, _source) = fixture();
    let alpha = id(&library);
    let peer = library
        .create_skill("local", "peer", &skill("別スキル", "保持する検索本文"))
        .unwrap();
    let before = library.detail(&alpha, false).unwrap();
    library
        .save_content(
            &alpha,
            &before.revision,
            &skill("İSTANBUL", "更新した日本語本文"),
        )
        .unwrap();
    library
        .set_metadata(
            &alpha,
            SkillMetadata {
                tags: vec!["İSTANBULタグ".into(), "日本語タグ".into()],
                category: "日本語分類".into(),
                published: true,
            },
        )
        .unwrap();
    for term in [
        "İSTANBUL",
        "更新した日本語本文",
        "İSTANBULタグ",
        "日本語タグ",
        "日本語分類",
    ] {
        let results = library
            .search(
                SearchQuery {
                    q: term.into(),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        assert_eq!(results.total, 1, "{term}");
        assert_eq!(results.skills[0].id, alpha, "{term}");
    }
    let peer_search = || {
        library
            .search(
                SearchQuery {
                    q: "保持する検索本文".into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap()
    };
    assert_eq!(peer_search().skills[0].id, peer);
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    db.execute("DELETE FROM skill_fts WHERE id=?1", [&peer])
        .unwrap();
    assert_eq!(peer_search().total, 0);
    library.scan().unwrap();
    assert_eq!(peer_search().skills[0].id, peer);
}

#[test]
fn metadata_and_refreshed_content_roll_back_if_index_update_fails() {
    let (base, library, source) = fixture();
    let alpha = id(&library);
    let before = library.detail(&alpha, false).unwrap();
    fs::write(
        source.join("alpha/SKILL.md"),
        skill("外部更新", "公開前の再読込"),
    )
    .unwrap();
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    db.execute("ALTER TABLE skill_fts RENAME TO saved_skill_fts", [])
        .unwrap();
    assert!(
        library
            .set_metadata(
                &alpha,
                SkillMetadata {
                    tags: vec!["保存失敗".into()],
                    category: "保存失敗".into(),
                    published: true,
                }
            )
            .is_err()
    );
    let stored: (String, String, String, bool) = db
        .query_row(
            "SELECT content,tags,category,published FROM skills WHERE id=?1",
            [&alpha],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(stored, (before.content, "[]".into(), String::new(), false));
    db.execute("ALTER TABLE saved_skill_fts RENAME TO skill_fts", [])
        .unwrap();
    library.scan().unwrap();
    let refreshed = library
        .search(
            SearchQuery {
                q: "外部更新".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(refreshed.total, 1);
    assert_eq!(refreshed.skills[0].id, alpha);
}

#[test]
fn search_pages_preserve_score_name_id_order_and_extreme_offsets() {
    let (_, library, source) = fixture();
    for (dir, name, body) in [
        ("b", "same", "needle"),
        ("c", "same", "needle"),
        ("d", "needle", "body"),
        ("e", "last", "needle"),
    ] {
        fs::create_dir_all(source.join(dir)).unwrap();
        fs::write(source.join(dir).join("SKILL.md"), skill(name, body)).unwrap();
    }
    // タグだけが一致するスキル（名前・本文には含まない）。
    fs::create_dir_all(source.join("t")).unwrap();
    fs::write(source.join("t/SKILL.md"), skill("tagged", "body")).unwrap();
    library.scan().unwrap();
    // relative_path は「<フォルダー>/SKILL.md」なので先頭のフォルダー名で識別する。
    let dir_of = |s: &skilvella::model::SkillSummary| {
        s.relative_path
            .split(['/', '\\'])
            .next()
            .unwrap()
            .to_owned()
    };
    let everything = library.search(SearchQuery::default(), false).unwrap();
    let tagged = everything
        .skills
        .iter()
        .find(|s| dir_of(s) == "t")
        .unwrap()
        .id
        .clone();
    library
        .set_metadata(
            &tagged,
            SkillMetadata {
                tags: vec!["needle".into()],
                category: String::new(),
                published: false,
            },
        )
        .unwrap();
    // 同じ深さの同名 same（b・c）は1件だけが検索に出る（同名の採用規則）。どちらかは規則側で決まる。
    let same = {
        let mut same: Vec<_> = everything
            .skills
            .iter()
            .filter(|s| s.name == "same")
            .map(|s| (s.id.clone(), dir_of(s)))
            .collect();
        same.sort();
        same.into_iter().map(|(_, dir)| dir).collect::<Vec<_>>()
    };
    assert_eq!(same.len(), 1, "{same:?}");
    assert!(same[0] == "b" || same[0] == "c", "{same:?}");
    for q in ["", "needle"] {
        let all = library
            .search(
                SearchQuery {
                    q: q.into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        let dirs: Vec<String> = all.skills.iter().map(dir_of).collect();
        if q.is_empty() {
            // 検索語なしは名前順（同名はID順）。
            let mut by_name: Vec<_> = all
                .skills
                .iter()
                .map(|s| (s.name.clone(), s.id.clone(), dir_of(s)))
                .collect();
            by_name.sort();
            assert_eq!(
                dirs,
                by_name
                    .into_iter()
                    .map(|(_, _, dir)| dir)
                    .collect::<Vec<_>>()
            );
            assert_eq!(all.total, 5, "{dirs:?}");
        } else {
            // 名前・タグの一致が本文だけの一致より前（docs/design/data-flow.md）。
            // 名前一致とタグ一致の相対順は文書にないため、集合だけを確かめる。
            let mut head = dirs[..2].to_vec();
            head.sort();
            assert_eq!(head, ["d", "t"], "{dirs:?}");
            let mut rest = vec!["e".to_owned()];
            rest.extend(same.iter().cloned());
            assert_eq!(dirs[2..], rest[..], "{dirs:?}");
            assert_eq!(all.total, 4, "{dirs:?}");
        }
        let expected = all.skills.clone();
        for offset in 0..=all.total {
            let page = library
                .search(
                    SearchQuery {
                        q: q.into(),
                        offset,
                        limit: 1,
                        ..Default::default()
                    },
                    false,
                )
                .unwrap();
            assert_eq!(page.total, all.total);
            assert_eq!(
                page.skills.iter().map(|s| &s.id).collect::<Vec<_>>(),
                expected
                    .iter()
                    .skip(offset)
                    .take(1)
                    .map(|s| &s.id)
                    .collect::<Vec<_>>()
            );
        }
        let page = library
            .search(
                SearchQuery {
                    q: q.into(),
                    offset: usize::MAX,
                    limit: 100,
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        assert_eq!(page.total, all.total);
        assert!(page.skills.is_empty());
    }
}

#[test]
fn source_display_names_validate_without_changing_identity_or_files() {
    let (base, library, source) = fixture();
    let original_id = id(&library);
    let path = library.sources().unwrap()[0].path.clone();
    for invalid in [
        "a\nb".to_owned(),
        "a\0b".into(),
        "a".repeat(101),
        "🌸".repeat(101),
    ] {
        assert!(library.set_source_display_name("local", &invalid).is_err());
    }
    assert!(library.set_source_display_name("unknown", "name").is_err());
    library
        .set_source_display_name("local", &"🌸".repeat(100))
        .unwrap();
    assert_eq!(library.sources().unwrap()[0].display_name, "🌸".repeat(100));
    library
        .set_source_display_name("local", "  <仕事> & \"🌸\"  ")
        .unwrap();
    assert_eq!(
        library.sources().unwrap()[0].display_name,
        "<仕事> & \"🌸\""
    );
    library.scan().unwrap();
    assert_eq!(id(&library), original_id);
    assert_eq!(library.sources().unwrap()[0].path, path);
    assert!(source.join("alpha/SKILL.md").is_file());
    let second_source = base.join("second-source");
    fs::create_dir_all(&second_source).unwrap();
    library.add_source("second", &second_source).unwrap();
    library
        .set_source_display_name("second", "<仕事> & \"🌸\"")
        .unwrap();
    let sources = library.sources().unwrap();
    assert_eq!(sources[0].display_name, sources[1].display_name);
    assert_ne!(sources[0].label(), sources[1].label());
    library.set_source_display_name("local", "   ").unwrap();
    assert_eq!(library.sources().unwrap()[0].display_name, "local");
    library.remove_source("local").unwrap();
    assert!(library.set_source_display_name("local", "hidden").is_err());
}
#[test]
fn yaml_errors_show_file_location_and_cause_without_exposing_invalid_skills() {
    let (_base, library, source) = fixture();
    let id = id(&library);
    publish(&library, &id);
    let duplicate = "---\r\nname: broken\r\ndescription: duplicate\r\nmetadata:\r\n  role: specialist\r\n  role: orchestrator\r\n---\r\n";
    fs::write(source.join("alpha/SKILL.md"), duplicate).unwrap();
    assert_eq!(library.scan().unwrap().errors, 1);
    let indexed = library.search(SearchQuery::default(), false).unwrap();
    let error = indexed.skills[0].error.as_ref().unwrap();
    assert!(error.contains("SKILL.md の6行目・3列目"), "{error}");
    assert_eq!(skilvella::library::yaml_error_line(error), Some(6));
    assert!(error.contains("項目名が重複") && error.contains("role: orchestrator"));
    assert_eq!(
        library.detail(&id, false).unwrap().summary.error.as_ref(),
        Some(error)
    );
    assert_eq!(
        library.search(SearchQuery::default(), true).unwrap().total,
        0
    );
    assert!(library.detail(&id, true).is_err());
    assert!(library.read_file(&id, "reference.txt", 1, 3).is_err());

    let malformed = "---\nname: broken\ndescription: [unclosed\n---\n";
    let current = library.detail(&id, false).unwrap();
    let error = library
        .save_content(&id, &current.revision, malformed)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("行目・") && error.contains("列目"),
        "{error}"
    );
    assert!(error.contains("YAMLヘッダーのエラー"));
    assert!(!error.ends_with("列目）: "));
    assert_eq!(
        fs::read_to_string(source.join("alpha/SKILL.md")).unwrap(),
        duplicate
    );
}

#[test]
fn invalid_missing_and_external_edit_conflicts_do_not_expose_content() {
    let (_base, library, source) = fixture();
    let id = id(&library);
    publish(&library, &id);
    let detail = library.detail(&id, false).unwrap();
    fs::write(
        source.join("alpha/SKILL.md"),
        skill("External change", "new externally"),
    )
    .unwrap();
    assert!(
        library
            .save_content(&id, &detail.revision, &skill("Overwrite", "bad"))
            .unwrap_err()
            .to_string()
            .contains("Conflict")
    );
    assert!(
        fs::read_to_string(source.join("alpha/SKILL.md"))
            .unwrap()
            .contains("External change")
    );
    assert!(
        library
            .save_content(&id, &detail.revision, "---\nname: [invalid\n---\n")
            .is_err()
    );
    fs::write(
        source.join("alpha/SKILL.md"),
        "---\nname: 42\ndescription: invalid\n---\n",
    )
    .unwrap();
    assert!(library.detail(&id, true).is_err());
    assert!(library.read_file(&id, "reference.txt", 1, 3).is_err());
    assert_eq!(library.scan().unwrap().errors, 1);
    assert_eq!(
        library.search(SearchQuery::default(), true).unwrap().total,
        0
    );
    let invalid = library.detail(&id, false).unwrap();
    assert!(invalid.summary.error.is_some());
    fs::rename(source.join("alpha/SKILL.md"), source.join("alpha/OFF.md")).unwrap();
    assert_eq!(library.scan().unwrap().missing, 1);
    let missing = library
        .search(
            SearchQuery {
                status: "missing".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(missing.total, 1);
    assert!(missing.skills[0].published);
    fs::write(source.join("alpha/SKILL.md"), skill("Restored", "body")).unwrap();
    let returned = library.detail(&id, false).unwrap();
    assert!(!returned.summary.missing && returned.needs_rescan);
    assert_ne!(returned.revision, "missing");
    assert!(library.detail(&id, true).is_err());
    library.scan().unwrap();
    assert_eq!(
        library.detail(&id, true).unwrap().summary.tags,
        vec!["仕事", "rust"]
    );
}
#[test]
fn fuzzy_search_tolerates_typos_abbreviations_and_separators_behind_exact_matches() {
    let (_, library, source) = fixture();
    for (dir, name, body) in [
        ("e", "chrome-extensions", "body"),
        ("s", "screenshot", "body"),
        ("m", "mention", "see screnshot"),
    ] {
        fs::create_dir_all(source.join(dir)).unwrap();
        fs::write(source.join(dir).join("SKILL.md"), skill(name, body)).unwrap();
    }
    library.scan().unwrap();
    let names = |q: &str| {
        library
            .search(
                SearchQuery {
                    q: q.into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap()
            .skills
            .into_iter()
            .map(|s| s.name)
            .collect::<Vec<_>>()
    };
    for q in [
        "chromeextensions",
        "chrome_extensions",
        "extentions",
        "chrmoe",
        "chrext",
        "descriptoin chrome",
    ] {
        assert_eq!(names(q), ["chrome-extensions"], "{q}");
    }
    assert_eq!(names("日本語の要約"), Vec::<String>::new());
    assert_eq!(names("日本語検作"), ["日本語検索"]);
    // 本文の部分一致が、名前の打ち間違いより上。
    assert_eq!(names("screnshot"), ["mention", "screenshot"]);
    // 曖昧一致した語がある結果は、全語が部分一致する結果より下。
    assert_eq!(names("chrome screnshot"), Vec::<String>::new());
    assert_eq!(names("body screnshot"), ["screenshot"]);
    fs::create_dir_all(source.join("p")).unwrap();
    fs::write(
        source.join("p/SKILL.md"),
        skill("body-screenshot-tool", "screnshot"),
    )
    .unwrap();
    fs::create_dir_all(source.join("d")).unwrap();
    fs::write(source.join("d/SKILL.md"), skill("data-pipeline", "body")).unwrap();
    library.scan().unwrap();
    // p は body が名前、screnshot が本文の部分一致。screenshot は名前が打ち間違い。
    assert_eq!(
        names("body screnshot"),
        ["body-screenshot-tool", "screenshot"]
    );
    // 単語の境目をまたぐ一致はしない。
    assert_eq!(names("api"), Vec::<String>::new());
    // 不在の一覧は一括削除の対象になるため、曖昧一致を使わない。
    fs::remove_file(source.join("s/SKILL.md")).unwrap();
    library.scan().unwrap();
    for (q, total) in [("screnshot", 0), ("screenshot", 1)] {
        let missing = SearchQuery {
            q: q.into(),
            status: "missing".into(),
            ..Default::default()
        };
        assert_eq!(library.search(missing, false).unwrap().total, total, "{q}");
    }
    // 短い語は曖昧にせず、本文の部分一致は残る。
    assert_eq!(names("chmo"), Vec::<String>::new());
    assert_eq!(names("初版"), ["日本語検索"]);
}

#[test]
fn literal_unicode_search_filters_and_path_boundaries() {
    let (base, library, source) = fixture();
    let id = id(&library);
    publish(&library, &id);
    for term in ["日本語", "日本", "仕事", "日本語検索 Description"] {
        assert_eq!(
            library
                .search(
                    SearchQuery {
                        q: term.into(),
                        ..Default::default()
                    },
                    true
                )
                .unwrap()
                .total,
            1,
            "{term}"
        );
    }
    assert_eq!(
        library
            .search(
                SearchQuery {
                    q: "NOT OR \" *".into(),
                    ..Default::default()
                },
                false
            )
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        library
            .search(
                SearchQuery {
                    tag: "rust".into(),
                    category: "development".into(),
                    source: "local".into(),
                    ..Default::default()
                },
                true
            )
            .unwrap()
            .total,
        1
    );
    for path in ["../outside", "/absolute", "reference.txt/../../outside"]
        .into_iter()
        .chain(cfg!(windows).then_some("C:/windows"))
        .chain(cfg!(windows).then_some("..\\outside"))
    {
        assert!(library.read_file(&id, path, 1, 10).is_err(), "{path}");
        assert!(
            library
                .create_skill("local", path, &skill("New", "body"))
                .is_err(),
            "{path}"
        );
    }
    assert!(library.add_source("nested", &source.join("alpha")).is_err());
    // 同じ取得元の同名スキルは作成を拒否し、別の取得元の同名は両方読み込む。
    assert!(
        library
            .create_skill("local", "beta", &skill("日本語検索", "second"))
            .is_err()
    );
    let other = base.join("other-source");
    fs::create_dir_all(&other).unwrap();
    library.add_source("other", &other).unwrap();
    let second = library
        .create_skill("other", "beta", &skill("日本語検索", "second"))
        .unwrap();
    // 新規スキルは走査で公開状態になる（以前は未公開で始まっていた）。
    assert!(library.detail(&second, false).unwrap().summary.published);
    let duplicate = library
        .search(
            SearchQuery {
                status: "duplicate".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(duplicate.total, 2);
    // 同名が複数あるときは名前では解決せず、候補のIDを返す。実IDはそのまま通る。
    let duplicate_name = library.detail(&second, false).unwrap().summary.name;
    let error = library
        .resolve_published_key(&duplicate_name)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Ambiguous") && error.contains(&second),
        "{error}"
    );
    assert_eq!(library.resolve_published_key(&second).unwrap(), second);
    library
        .create_skill("local", "alpha/child", &skill("nested", "yes"))
        .unwrap();
    let child = library
        .create_skill("local", "group/child", &skill("Child", "preserve"))
        .unwrap();
    library
        .create_skill("local", "group", &skill("Parent", "preserve child"))
        .unwrap();
    assert!(
        library
            .create_skill("local", "group", &skill("Duplicate", "no"))
            .is_err()
    );
    assert!(library.detail(&child, false).is_ok());
}
#[test]
fn cloned_writers_serialize_creates_and_bulk_updates_are_atomic() {
    let (_base, library, _source) = fixture();
    let first = id(&library);
    let threads: Vec<_> = (0..4)
        .map(|n| {
            let l = library.clone();
            std::thread::spawn(move || {
                l.create_skill(
                    "local",
                    &format!("parallel-{n}"),
                    &skill(&format!("Parallel {n}"), "body"),
                )
                .unwrap()
            })
        })
        .collect();
    let ids: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(
        library.search(SearchQuery::default(), false).unwrap().total,
        5
    );
    assert!(
        library
            .bulk_metadata(
                &[first.clone(), "not-found".into()],
                Some(true),
                &["atomic".into()]
            )
            .is_err()
    );
    assert!(!library.detail(&first, false).unwrap().summary.published);
    library
        .bulk_metadata(&ids, Some(true), &["parallel".into()])
        .unwrap();
    assert_eq!(
        library
            .search(
                SearchQuery {
                    tag: "parallel".into(),
                    ..Default::default()
                },
                true
            )
            .unwrap()
            .total,
        4
    );
}

#[test]
fn unicode_casefold_search_and_missing_file_recovery() {
    let (_base, library, source) = fixture();
    let unicode = library
        .create_skill(
            "local",
            "unicode",
            &skill("İSTANBUL", "casefold fixture abİ"),
        )
        .unwrap();
    publish(&library, &unicode);
    library
        .set_metadata(
            &unicode,
            SkillMetadata {
                tags: vec!["foo\"bar".into()],
                category: String::new(),
                published: true,
            },
        )
        .unwrap();
    for term in ["İSTANBUL", "İ", "abi", "i", "foo\"bar", "o\""] {
        let results = library
            .search(
                SearchQuery {
                    q: term.into(),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        assert_eq!(
            results
                .skills
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec![unicode.as_str()],
            "{term}"
        );
    }

    let id = library
        .search(
            SearchQuery {
                source: "local".into(),
                q: "日本語検索".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap()
        .skills[0]
        .id
        .clone();
    publish(&library, &id);
    let original = library.detail(&id, false).unwrap();
    let edited = skill("日本語検索", "cached edited instructions");
    library
        .save_content(&id, &original.revision, &edited)
        .unwrap();
    let history_id = library.detail(&id, false).unwrap().history[0].id;
    fs::rename(
        source.join("alpha/SKILL.md"),
        source.join("alpha/first.off"),
    )
    .unwrap();
    library.scan().unwrap();
    let missing = library.detail(&id, false).unwrap();
    assert!(missing.summary.missing);
    assert_eq!(missing.revision, "missing");
    assert_eq!(missing.content, edited);
    assert!(library.detail(&id, true).is_err());
    assert!(library.read_file(&id, "reference.txt", 1, 5).is_err());

    library.restore(&id, history_id, &missing.revision).unwrap();
    assert_eq!(
        fs::read_to_string(source.join("alpha/SKILL.md")).unwrap(),
        original.content
    );
    fs::rename(
        source.join("alpha/SKILL.md"),
        source.join("alpha/restored.off"),
    )
    .unwrap();
    let missing = library.detail(&id, false).unwrap();
    assert_eq!(missing.revision, "missing");
    let external = skill("External owner", "must survive missing-revision conflict");
    fs::write(source.join("alpha/SKILL.md"), &external).unwrap();
    assert!(library.save_content(&id, "missing", &edited).is_err());
    assert_eq!(
        fs::read_to_string(source.join("alpha/SKILL.md")).unwrap(),
        external
    );
    fs::rename(
        source.join("alpha/SKILL.md"),
        source.join("alpha/external.off"),
    )
    .unwrap();
    library.save_content(&id, "missing", &edited).unwrap();
    assert_eq!(
        fs::read_to_string(source.join("alpha/SKILL.md")).unwrap(),
        edited
    );

    fs::rename(source.join("alpha"), source.join("alpha-away")).unwrap();
    assert_eq!(library.detail(&id, false).unwrap().revision, "missing");
    assert!(
        library
            .save_content(&id, "missing", &original.content)
            .is_err()
    );
    assert!(
        !source.join("alpha").exists(),
        "Recovery must not recreate a missing parent directory"
    );
}

#[cfg(unix)]
#[test]
fn unreadable_subtree_keeps_readable_siblings_and_blocks_its_published_rows() {
    use std::os::unix::fs::PermissionsExt;
    let (_base, library, source) = fixture();
    let alpha = id(&library);
    publish(&library, &alpha);
    let restricted = library
        .create_skill(
            "local",
            "restricted/group/child",
            &skill("Restricted", "private"),
        )
        .unwrap();
    publish(&library, &restricted);
    let path = source.join("restricted");
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    let _restore = Restore(path.clone());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&path).is_ok() {
        return;
    } // root 実行では EACCES を再現できない。
    let report = library.scan().unwrap();
    assert!(report.errors > 0);
    assert!(library.detail(&alpha, true).is_ok());
    let all = library.search(Default::default(), false).unwrap();
    let blocked = all
        .skills
        .iter()
        .find(|skill| skill.id == restricted)
        .unwrap();
    assert!(!blocked.missing && blocked.error.is_some());
    let published = library.search(Default::default(), true).unwrap();
    assert_eq!(
        published
            .skills
            .iter()
            .map(|skill| skill.id.as_str())
            .collect::<Vec<_>>(),
        vec![alpha.as_str()]
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    library.scan().unwrap();
    assert!(library.detail(&restricted, true).is_ok());
}

#[test]
fn new_skills_are_published_by_default_except_unreadable_and_user_unpublished_ones() {
    let (base, library, source) = fixture();
    // fixtureは既存のalphaを明示的に未公開へ戻してあり、再スキャンで公開へ戻らないことも併せて確認する。
    let alpha = id(&library);
    assert!(!library.detail(&alpha, false).unwrap().summary.published);
    // 新規の正常なスキルは走査で公開状態になる。
    fs::create_dir_all(source.join("fresh")).unwrap();
    fs::write(source.join("fresh/SKILL.md"), skill("fresh", "body")).unwrap();
    // 不正なfrontmatterのスキルは読み取りエラーのため、新規でも未公開のまま。
    fs::create_dir_all(source.join("broken")).unwrap();
    fs::write(
        source.join("broken/SKILL.md"),
        "---
name: [broken
---
invalid",
    )
    .unwrap();
    library.scan().unwrap();
    let find = |name: &str| {
        library
            .search(
                SearchQuery {
                    q: name.into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap()
            .skills
    };
    let fresh = find("fresh");
    assert_eq!(fresh.len(), 1);
    assert!(fresh[0].published && fresh[0].error.is_none());
    let broken: Vec<_> = library
        .search(SearchQuery::default(), false)
        .unwrap()
        .skills
        .into_iter()
        .filter(|skill| skill.relative_path == "broken/SKILL.md")
        .collect();
    assert_eq!(broken.len(), 1);
    assert!(broken[0].error.is_some() && !broken[0].published);
    // 公開検索にも読み取りエラーのスキルは現れない。
    let visible = library.search(SearchQuery::default(), true).unwrap();
    assert_eq!(visible.total, 1);
    assert_eq!(visible.skills[0].id, fresh[0].id);
    // 利用者が未公開にした既存スキルは、再スキャンしても公開へ戻らない。
    library.set_published(&fresh[0].id, false).unwrap();
    library.scan().unwrap();
    library.scan().unwrap();
    assert!(
        !library
            .detail(&fresh[0].id, false)
            .unwrap()
            .summary
            .published
    );
    assert!(!library.detail(&alpha, false).unwrap().summary.published);
    // 内容更新を伴う再スキャンでも公開状態は変わらない。
    fs::write(source.join("fresh/SKILL.md"), skill("fresh", "edited")).unwrap();
    library.scan().unwrap();
    assert!(
        !library
            .detail(&fresh[0].id, false)
            .unwrap()
            .summary
            .published
    );
    // 閉じて開き直しても保たれる。
    drop(library);
    let reopened = Library::open(&base.join("data")).unwrap();
    assert_eq!(
        reopened.search(SearchQuery::default(), true).unwrap().total,
        0
    );
}

#[cfg(unix)]
#[test]
fn unix_permissions_and_distinct_backslash_paths() {
    use std::os::unix::fs::PermissionsExt;
    let (base, library, source) = fixture();
    assert_eq!(
        fs::metadata(base.join("data/library.sqlite3"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let id = id(&library);
    let path = source.join("alpha/SKILL.md");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let before = library.detail(&id, false).unwrap();
    library
        .save_content(&id, &before.revision, &skill("日本語検索", "private edit"))
        .unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let backslash = library
        .create_skill(
            "local",
            "a\\b",
            &skill("Backslash folder", "literal backslash"),
        )
        .unwrap();
    let nested = library
        .create_skill("local", "a/b", &skill("Nested folders", "slash separators"))
        .unwrap();
    assert_ne!(backslash, nested);
    library.scan().unwrap();
    let literal = library.detail(&backslash, false).unwrap();
    let hierarchical = library.detail(&nested, false).unwrap();
    assert_eq!(literal.summary.relative_path, "a\\b/SKILL.md");
    assert_eq!(hierarchical.summary.relative_path, "a/b/SKILL.md");
    assert!(literal.content.contains("literal backslash"));
    assert!(hierarchical.content.contains("slash separators"));
    assert!(source.join("a\\b/SKILL.md").is_file());
    assert!(source.join("a/b/SKILL.md").is_file());
}

/// 相対パスから索引行を取り出す（不在・エラー行も含める）。
fn row(l: &Library, relative: &str) -> skilvella::model::SkillSummary {
    l.search(
        SearchQuery {
            limit: 100,
            status: "all".into(),
            ..Default::default()
        },
        false,
    )
    .unwrap()
    .skills
    .into_iter()
    .find(|skill| skill.relative_path == relative)
    .unwrap_or_else(|| panic!("row not found: {relative}"))
}

#[test]
fn frontmatter_without_required_keys_or_mapping_is_an_unpublished_error_without_panicking() {
    let (_base, library, source) = fixture();
    let alpha = id(&library);
    // saphyr の添字参照はキー欠落・非マッピングで panic するため、本体は非panicの参照を使う。
    let cases = [
        ("name-only", "---\nname: only\n---\nbody\n"),
        ("description-only", "---\ndescription: only\n---\nbody\n"),
        ("sequence", "---\n- name\n- description\n---\nbody\n"),
        ("scalar", "---\njust text\n---\nbody\n"),
        ("flow-empty", "---\n{}\n---\nbody\n"),
    ];
    for (dir, content) in cases {
        fs::create_dir_all(source.join(dir)).unwrap();
        fs::write(source.join(dir).join("SKILL.md"), content).unwrap();
    }
    let report = library.scan().unwrap();
    assert_eq!(report.errors, cases.len());
    for (dir, _) in cases {
        let found = row(&library, &format!("{dir}/SKILL.md"));
        assert!(found.error.is_some() && !found.published, "{dir}");
        // 詳細は読めるが、公開としては返さず、公開化も拒否する。
        assert!(library.detail(&found.id, true).is_err(), "{dir}");
        assert!(
            library
                .detail(&found.id, false)
                .unwrap()
                .summary
                .error
                .is_some()
        );
        assert!(library.set_published(&found.id, true).is_err(), "{dir}");
    }
    // 保存・新規作成も、プロセスを落とさずエラーを返す。
    let current = library.detail(&alpha, false).unwrap();
    for (_, content) in cases {
        assert!(
            library
                .save_content(&alpha, &current.revision, content)
                .is_err()
        );
        assert!(library.create_skill("local", "created", content).is_err());
    }
    assert!(!source.join("created").exists());
    assert_eq!(
        fs::read_to_string(source.join("alpha/SKILL.md")).unwrap(),
        skill("日本語検索", "初版")
    );
}

#[test]
fn deeply_nested_frontmatter_is_an_error_row_and_ordinary_nesting_still_publishes() {
    let (_base, library, source) = fixture();
    let alpha = id(&library);
    // 本文上限（2 MiB）に収まる小さな入力でも、深い入れ子は解析前に拒否する。
    let nested = |depth: usize| {
        format!(
            "---\nname: deep\ndescription: nested\nlist:\n{}x\n---\nbody\n",
            "- ".repeat(depth)
        )
    };
    fs::create_dir_all(source.join("deep")).unwrap();
    fs::write(source.join("deep/SKILL.md"), nested(20_000)).unwrap();
    fs::create_dir_all(source.join("ordinary")).unwrap();
    fs::write(
        source.join("ordinary/SKILL.md"),
        "---\nname: ordinary\ndescription: fine\nmetadata:\n  author: me\n  tags: [a, b]\n  nested:\n    items:\n      - one\n      - two: [x, {y: z}]\n---\nbody\n",
    )
    .unwrap();
    assert_eq!(library.scan().unwrap().errors, 1);
    let deep = row(&library, "deep/SKILL.md");
    assert!(deep.error.as_deref().is_some_and(|e| e.contains("入れ子")));
    assert!(!deep.published);
    let ordinary = row(&library, "ordinary/SKILL.md");
    assert!(ordinary.error.is_none() && ordinary.published);
    let current = library.detail(&alpha, false).unwrap();
    assert!(
        library
            .save_content(&alpha, &current.revision, &nested(20_000))
            .is_err()
    );
    assert!(
        library
            .create_skill("local", "made", &nested(20_000))
            .is_err()
    );
}

/// Windows の `\?\` 形式だけが作れる、末尾が `.` や空白の名前は、`safe_join` が拒否するため読めない。
/// 公開のまま登録せず、未公開のエラー行にする。既に公開済みの行（旧版で登録）は非公開へ戻せる。
#[cfg(windows)]
#[test]
fn windows_alias_names_are_unpublished_error_rows_and_can_be_unpublished() {
    let (base, library, source) = fixture();
    let extended = source.canonicalize().unwrap();
    let names = ["trail.", "spaced "];
    // Win32では通常の手段で消せない名前なので、`\\?\` 形式で終了時に片付ける（失敗しても無視）。
    struct Cleanup(Vec<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for dir in &self.0 {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }
    let _cleanup = Cleanup(names.iter().map(|name| extended.join(name)).collect());
    for name in names {
        let dir = extended.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            skill(&format!("alias {name}"), "body"),
        )
        .unwrap();
    }
    let report = library.scan().unwrap();
    assert_eq!(report.errors, names.len());
    let mut ids = Vec::new();
    for name in names {
        let found = row(&library, &format!("{name}/SKILL.md"));
        assert!(found.error.is_some() && !found.published, "{name}");
        ids.push(found.id);
    }
    // MCP検索へは現れない。
    assert_eq!(
        library.search(SearchQuery::default(), true).unwrap().total,
        0
    );
    // 旧版が公開で登録した行を直接DBで再現し、実パスを検査できなくても非公開へ戻せる。
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    db.execute("UPDATE skills SET published=1,error=NULL", [])
        .unwrap();
    drop(db);
    assert!(library.set_published(&ids[0], true).is_err());
    library.set_published(&ids[0], false).unwrap();
    assert!(!row(&library, "trail./SKILL.md").published);
    library
        .set_metadata(
            &ids[1],
            SkillMetadata {
                tags: vec!["t".into()],
                category: String::new(),
                published: false,
            },
        )
        .unwrap();
    assert!(!row(&library, "spaced /SKILL.md").published);
    // 一括の非公開化は全件を処理でき、公開化は従来どおり検証で全件を取り消す。
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    db.execute("UPDATE skills SET published=1", []).unwrap();
    drop(db);
    assert!(library.bulk_settings(&ids, Some(true), &[], None).is_err());
    library.bulk_settings(&ids, Some(false), &[], None).unwrap();
    for name in names {
        assert!(!row(&library, &format!("{name}/SKILL.md")).published);
    }
    // 再スキャンしても、エラー行のまま公開へ戻らない。
    assert_eq!(library.scan().unwrap().errors, names.len());
    assert!(library.set_published(&ids[0], true).is_err());
}

/// 非UTF-8名のファイルが1件あっても、同じスキルの詳細表示（参照ファイル一覧）が失敗しない。
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_non_utf8_file_name_does_not_break_the_skill_detail() {
    use std::os::unix::ffi::OsStrExt;
    let (_base, library, source) = fixture();
    let odd = std::ffi::OsStr::from_bytes(b"bad-\xff-name.txt");
    fs::write(source.join("alpha").join(odd), "odd").unwrap();
    library.scan().unwrap();
    let alpha = id(&library);
    publish(&library, &alpha);
    let detail = library.detail(&alpha, true).unwrap();
    assert_eq!(
        detail.files,
        vec!["SKILL.md".to_string(), "reference.txt".to_string()]
    );
}

/// 子の `SKILL.md` が消えても、親の参照取得は子の領域へ入らない。大文字小文字を区別しない
/// ファイルシステム（Windows・macOS）では、表記違いでも同じ境界として扱う。
/// Linux では別のディレクトリなので、従来どおり別パスとして読める。
#[test]
fn parent_boundary_holds_for_a_missing_child_marker_regardless_of_letter_case() {
    let (_base, library, source) = fixture();
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    fs::create_dir_all(source.join("alpha/child")).unwrap();
    fs::write(source.join("alpha/child/SKILL.md"), skill("child", "child")).unwrap();
    fs::write(source.join("alpha/child/ref.txt"), "child secret\n").unwrap();
    library.scan().unwrap();
    let alpha = row(&library, "alpha/SKILL.md").id;
    publish(&library, &alpha);
    // 子のマーカーを消失させる（境界は消失扱いの子の行から保持される）。
    fs::rename(
        source.join("alpha/child/SKILL.md"),
        source.join("alpha/child/OFF.md"),
    )
    .unwrap();
    library.scan().unwrap();
    assert!(row(&library, "alpha/child/SKILL.md").missing);
    assert!(library.read_file(&alpha, "child/ref.txt", 1, 5).is_err());
    assert!(
        !library
            .detail(&alpha, true)
            .unwrap()
            .files
            .iter()
            .any(|file| file.starts_with("child"))
    );
    if case_insensitive {
        for spelled in ["CHILD/ref.txt", "Child/REF.txt"] {
            let error = library
                .read_file(&alpha, spelled, 1, 5)
                .unwrap_err()
                .to_string();
            assert!(error.contains("nested skill"), "{spelled}: {error}");
        }
    } else {
        // 別ディレクトリ `CHILD` は子の領域ではないため、従来どおり読める。
        fs::create_dir_all(source.join("alpha/CHILD")).unwrap();
        fs::write(source.join("alpha/CHILD/ref.txt"), "other\n").unwrap();
        assert_eq!(
            library
                .read_file(&alpha, "CHILD/ref.txt", 1, 5)
                .unwrap()
                .text,
            "other"
        );
    }
}

/// 大文字小文字を区別しないファイルシステム（Windows・macOS）では、フォルダー名の大文字小文字だけの
/// 変更を同じスキルとして扱う。非公開のスキルを公開へ戻さず、旧行も残さない。
/// Linux では別のパスなので、従来どおり旧行が不在になり別の新規行が作られる。
#[test]
fn letter_case_only_folder_rename_keeps_one_row_and_its_unpublished_state() {
    let (base, library, source) = fixture();
    let original = row(&library, "alpha/SKILL.md");
    assert!(!original.published);
    fs::rename(source.join("alpha"), source.join("tmp-alpha")).unwrap();
    fs::rename(source.join("tmp-alpha"), source.join("ALPHA")).unwrap();
    let report = library.scan().unwrap();
    let rows = |library: &Library| {
        library
            .search(
                SearchQuery {
                    limit: 100,
                    status: "all".into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap()
            .skills
    };
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(report.missing, 0);
        let all = rows(&library);
        assert_eq!(all.len(), 1);
        // IDは最初の登録のまま、綴りだけが実パスへ追随し、非公開のまま保たれる。
        assert_eq!(all[0].id, original.id);
        assert_eq!(all[0].relative_path, "ALPHA/SKILL.md");
        assert!(!all[0].published && !all[0].missing && all[0].error.is_none());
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
            0
        );
        // 繰り返しの走査・綴りの往復でも、行は増えず同じIDを保つ。
        library.scan().unwrap();
        fs::rename(source.join("ALPHA"), source.join("tmp-alpha")).unwrap();
        fs::rename(source.join("tmp-alpha"), source.join("Alpha")).unwrap();
        library.scan().unwrap();
        let all = rows(&library);
        assert_eq!(all.len(), 1);
        assert_eq!(
            (all[0].id.as_str(), all[0].relative_path.as_str()),
            (original.id.as_str(), "Alpha/SKILL.md")
        );
        assert!(!all[0].published);
        // 旧データに大小違いの行が両方ある場合も、行は増えず、割り当ては安定する。
        let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
        db.execute(
            "INSERT INTO skills(id,source,relative_path,name,description,content,revision,missing,published) VALUES('legacy-row','local','alpha/SKILL.md','','','','',1,0)",
            [],
        )
        .unwrap();
        drop(db);
        library.scan().unwrap();
        let first: Vec<_> = rows(&library)
            .into_iter()
            .map(|s| (s.id, s.relative_path, s.missing))
            .collect();
        library.scan().unwrap();
        let second: Vec<_> = rows(&library)
            .into_iter()
            .map(|s| (s.id, s.relative_path, s.missing))
            .collect();
        assert_eq!(first.len(), 2);
        assert_eq!(first.iter().filter(|r| !r.2).count(), 1);
        assert_eq!(first, second);
        // 消失した行を作り直したとき、返るIDは走査が再利用した行のIDと一致する。
        fs::remove_dir_all(source.join("Alpha")).unwrap();
        library.scan().unwrap();
        let created = library
            .create_skill("local", "ALPHA", &skill("again", "again"))
            .unwrap();
        let live = rows(&library)
            .into_iter()
            .find(|s| !s.missing)
            .expect("one live row");
        assert_eq!(created, live.id);
        assert!(library.detail(&created, false).is_ok());
    } else {
        assert_eq!(report.missing, 1);
        let all = rows(&library);
        assert_eq!(all.len(), 2);
        let old = all.iter().find(|s| s.id == original.id).unwrap();
        assert!(old.missing && !old.published);
        let new = all.iter().find(|s| s.id != original.id).unwrap();
        assert_eq!(new.relative_path, "ALPHA/SKILL.md");
        assert!(new.published && !new.missing);
    }
}

fn write_skill(source: &std::path::Path, dir: &str, name: &str) {
    fs::create_dir_all(source.join(dir)).unwrap();
    fs::write(source.join(dir).join("SKILL.md"), skill(name, "body")).unwrap();
}
/// 指定した名前で一覧に出る行の相対パス（昇順）。
fn paths_named(l: &Library, name: &str, published_only: bool) -> Vec<String> {
    let mut paths: Vec<_> = l
        .search(
            SearchQuery {
                limit: 100,
                ..Default::default()
            },
            published_only,
        )
        .unwrap()
        .skills
        .into_iter()
        .filter(|s| s.name == name)
        .map(|s| s.relative_path)
        .collect();
    paths.sort();
    paths
}
/// 不採用（`ignored`）の行のIDをDBから直接読む。
fn ignored_ids(base: &std::path::Path) -> Vec<String> {
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    let mut statement = db
        .prepare("SELECT id FROM skills WHERE ignored IS NOT NULL ORDER BY id")
        .unwrap();
    statement
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
const SIBLINGS: [&str; 3] = [
    "pack/skills/rust-anything",
    "pack/plugin/skills/rust-anything",
    "pack/directory/skills/rust-anything",
];

#[test]
fn same_name_siblings_load_only_the_shallowest_and_stay_hidden() {
    let (base, library, source) = fixture();
    for dir in SIBLINGS {
        write_skill(&source, dir, "rust-anything");
    }
    assert_eq!(library.scan().unwrap().missing, 0);
    let shallow = vec!["pack/skills/rust-anything/SKILL.md".to_owned()];
    for published_only in [false, true] {
        assert_eq!(
            paths_named(&library, "rust-anything", published_only),
            shallow
        );
    }
    assert_eq!(ignored_ids(&base).len(), 2);
    let sources = library.sources().unwrap();
    assert_eq!((sources[0].skill_count, sources[0].error_count), (2, 0));
    for status in ["missing", "duplicate", "error"] {
        let query = SearchQuery {
            status: status.into(),
            ..Default::default()
        };
        assert_eq!(library.search(query, false).unwrap().total, 0, "{status}");
    }
    // 不採用の行は、公開切替・一括設定・読み取りのどれでも読み込まれない。
    for id in ignored_ids(&base) {
        assert!(library.set_published(&id, true).is_err());
        assert!(library.detail(&id, false).is_err());
        assert!(library.read_file(&id, "SKILL.md", 1, 10).is_err());
        assert!(
            library
                .bulk_metadata(std::slice::from_ref(&id), Some(true), &[])
                .is_err()
        );
        assert!(library.resolve_published_key(&id).is_err());
    }
    let winner = library
        .search(SearchQuery::default(), true)
        .unwrap()
        .skills
        .into_iter()
        .find(|s| s.name == "rust-anything")
        .unwrap();
    library.set_published(&winner.id, false).unwrap();
    library.set_published(&winner.id, true).unwrap();
    library
        .bulk_metadata(std::slice::from_ref(&winner.id), Some(true), &["t".into()])
        .unwrap();
    let revision = library.detail(&winner.id, false).unwrap().revision;
    library
        .save_content(&winner.id, &revision, &skill("rust-anything", "edited"))
        .unwrap();
    assert_eq!(paths_named(&library, "rust-anything", true), shallow);
    assert_eq!(ignored_ids(&base).len(), 2);
    // 同じ取得元に同名を作る操作は拒否する。
    assert!(
        library
            .create_skill("local", "again", &skill("rust-anything", "x"))
            .is_err()
    );
}

#[test]
fn same_depth_siblings_prefer_the_lexicographically_first_path() {
    let (_base, library, source) = fixture();
    write_skill(&source, "zeta", "twin");
    write_skill(&source, "B", "twin");
    write_skill(&source, "a", "twin");
    library.scan().unwrap();
    assert_eq!(paths_named(&library, "twin", false), ["a/SKILL.md"]);
}

#[test]
fn removing_the_adopted_sibling_promotes_the_next_and_keeps_its_state() {
    let (base, library, source) = fixture();
    write_skill(&source, "deep/inner", "twin");
    library.scan().unwrap();
    let deep = library
        .search(SearchQuery::default(), false)
        .unwrap()
        .skills
        .into_iter()
        .find(|s| s.name == "twin")
        .unwrap();
    library
        .set_metadata(
            &deep.id,
            SkillMetadata {
                tags: vec!["keep".into()],
                category: "kept".into(),
                published: false,
            },
        )
        .unwrap();
    write_skill(&source, "top", "twin");
    library.scan().unwrap();
    assert_eq!(paths_named(&library, "twin", false), ["top/SKILL.md"]);
    assert_eq!(ignored_ids(&base), std::slice::from_ref(&deep.id));
    fs::remove_dir_all(source.join("top")).unwrap();
    // 削除した採用側だけが「見つからない」に数えられ、昇格した行は数えられない。
    let report = library.scan().unwrap();
    assert_eq!(report.missing, 1);
    assert!(ignored_ids(&base).is_empty());
    let promoted = library.detail(&deep.id, false).unwrap().summary;
    assert!(!promoted.published && !promoted.missing);
    assert_eq!(
        (promoted.tags, promoted.category),
        (vec!["keep".to_owned()], "kept".to_owned())
    );
    let present = library
        .search(
            SearchQuery {
                status: "present".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let present: Vec<_> = present.skills.iter().filter(|s| s.name == "twin").collect();
    assert_eq!(present.len(), 1);
    assert_eq!(present[0].relative_path, "deep/inner/SKILL.md");
}

#[test]
fn bulk_publish_survives_a_rename_that_demotes_a_later_id() {
    let (_base, library, source) = fixture();
    write_skill(&source, "deep/inner", "first");
    write_skill(&source, "top", "second");
    library.scan().unwrap();
    let id_of = |relative: &str| {
        library
            .search(SearchQuery::default(), false)
            .unwrap()
            .skills
            .into_iter()
            .find(|s| s.relative_path == relative)
            .unwrap()
            .id
    };
    let (top, deep) = (id_of("top/SKILL.md"), id_of("deep/inner/SKILL.md"));
    // 外部の編集で浅い側が同じ名前になる。一括公開は先に浅い側を検証するが、全体は失敗しない。
    fs::write(source.join("top/SKILL.md"), skill("first", "renamed")).unwrap();
    library
        .bulk_metadata(&[top, deep], Some(true), &[])
        .unwrap();
    assert_eq!(paths_named(&library, "first", false), ["top/SKILL.md"]);
}

/// 読めなかった範囲にある浅い採用行は、部分走査で深い同名の行に取って代わられない。
#[test]
fn unreadable_adopted_sibling_is_not_replaced_by_a_deeper_one() {
    let (base, library, source) = fixture();
    write_skill(&source, "grp/top", "twin");
    write_skill(&source, "deep/inner/leaf", "twin");
    library.scan().unwrap();
    let hidden = ignored_ids(&base);
    assert_eq!(hidden.len(), 1);
    if !deny_listing(&source.join("grp")) {
        return;
    }
    let scanned = library.scan();
    // 凍結中の名前での作成は、作成後すぐ不採用になるため拒否する。
    let created = library.create_skill("local", "again", &skill("twin", "x"));
    allow_listing(&source.join("grp"));
    assert!(scanned.unwrap().errors > 0, "the scan must be partial");
    assert!(created.is_err());
    assert_eq!(ignored_ids(&base), hidden);
    assert_eq!(paths_named(&library, "twin", false), ["grp/top/SKILL.md"]);
    // 読めるようになった次の走査で、通常の状態に戻る。
    library.scan().unwrap();
    assert_eq!(ignored_ids(&base), hidden);
    let adopted = library
        .search(SearchQuery::default(), false)
        .unwrap()
        .skills
        .into_iter()
        .find(|s| s.relative_path == "grp/top/SKILL.md")
        .unwrap();
    assert!(adopted.error.is_none() && !adopted.missing);
}

/// 消えた凍結行は、別の読めない範囲が残っていても凍結を続けず、深い同名の行が昇格する。
#[test]
fn vanished_frozen_row_does_not_stay_frozen_behind_another_unreadable_range() {
    let (base, library, source) = fixture();
    write_skill(&source, "grp/top", "twin");
    write_skill(&source, "deep/inner/leaf", "twin");
    write_skill(&source, "zz/x", "unrelated");
    library.scan().unwrap();
    if !deny_listing(&source.join("grp")) {
        return;
    }
    let first = library.scan();
    allow_listing(&source.join("grp"));
    first.unwrap();
    fs::remove_dir_all(source.join("grp")).unwrap();
    if !deny_listing(&source.join("zz")) {
        return;
    }
    let second = library.scan();
    allow_listing(&source.join("zz"));
    assert!(second.unwrap().errors > 0, "the scan must be partial");
    assert!(ignored_ids(&base).is_empty());
    let present = library
        .search(
            SearchQuery {
                status: "present".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let twins: Vec<_> = present.skills.iter().filter(|s| s.name == "twin").collect();
    assert_eq!(twins.len(), 1);
    assert_eq!(twins[0].relative_path, "deep/inner/leaf/SKILL.md");
}

/// 一覧の読み取りを拒否し、実際に拒否されたかを返す。管理者・root・バックアップ権限で動く環境
/// （CIランナーなど）では拒否が効かないため、その場合は元に戻して理由を出力し false を返す。
fn deny_listing(path: &std::path::Path) -> bool {
    deny_listing_raw(path);
    if fs::read_dir(path).is_err() {
        return true;
    }
    allow_listing(path);
    eprintln!(
        "skipped: listing {} stays readable despite the deny (elevated or privileged runner)",
        path.display()
    );
    false
}

#[cfg(windows)]
fn deny_listing_raw(path: &std::path::Path) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(["/deny", "*S-1-1-0:(RD)"])
        .output()
        .unwrap()
        .status;
    assert!(status.success());
}
#[cfg(windows)]
fn allow_listing(path: &std::path::Path) {
    std::process::Command::new("icacls")
        .arg(path)
        .args(["/remove:d", "*S-1-1-0"])
        .output()
        .unwrap();
}
#[cfg(unix)]
fn deny_listing_raw(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
}
#[cfg(unix)]
fn allow_listing(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn invalid_shallow_sibling_does_not_suppress_a_valid_deeper_one() {
    let (_base, library, source) = fixture();
    fs::create_dir_all(source.join("top")).unwrap();
    fs::write(source.join("top/SKILL.md"), "invalid frontmatter").unwrap();
    write_skill(&source, "deep/inner", "twin");
    library.scan().unwrap();
    assert_eq!(
        paths_named(&library, "twin", false),
        ["deep/inner/SKILL.md"]
    );
    assert_eq!(library.sources().unwrap()[0].error_count, 1);
}

#[test]
fn same_name_in_different_sources_stays_loaded_in_both() {
    let (base, library, source) = fixture();
    write_skill(&source, "one", "twin");
    let other = base.join("other");
    write_skill(&other, "two", "twin");
    library.add_source("other", &other).unwrap();
    library.scan().unwrap();
    assert_eq!(paths_named(&library, "twin", false).len(), 2);
    let query = SearchQuery {
        status: "duplicate".into(),
        ..Default::default()
    };
    assert_eq!(library.search(query, false).unwrap().total, 2);
}

#[test]
fn nested_same_name_child_keeps_its_boundary_while_ignored() {
    let (base, library, source) = fixture();
    write_skill(&source, "group", "twin");
    write_skill(&source, "group/child", "twin");
    fs::write(source.join("group/child/secret.txt"), "child only").unwrap();
    library.scan().unwrap();
    assert_eq!(ignored_ids(&base).len(), 1);
    let parent = library
        .search(SearchQuery::default(), false)
        .unwrap()
        .skills
        .into_iter()
        .find(|s| s.name == "twin")
        .unwrap();
    assert!(
        library
            .read_file(&parent.id, "child/secret.txt", 1, 10)
            .is_err()
    );
}

#[test]
fn opening_an_old_database_adds_the_column_and_resolves_existing_duplicates() {
    let (base, library, source) = fixture();
    for dir in SIBLINGS {
        write_skill(&source, dir, "rust-anything");
    }
    library.scan().unwrap();
    drop(library);
    let path = base.join("data/library.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("ALTER TABLE skills DROP COLUMN ignored; UPDATE skills SET missing=0;")
        .unwrap();
    drop(db);
    let reopened = Library::open(&base.join("data")).unwrap();
    assert_eq!(
        paths_named(&reopened, "rust-anything", false),
        ["pack/skills/rust-anything/SKILL.md"]
    );
    assert_eq!(ignored_ids(&base).len(), 2);
}

/// `alpha` と `beta` の2件を未公開で持つ環境。
fn two_skills() -> (PathBuf, Library, PathBuf, String, String) {
    let (base, library, source) = fixture();
    let alpha = id(&library);
    let beta = library
        .create_skill("local", "beta", &skill("beta", "本文"))
        .unwrap();
    unpublish_all(&library);
    (base, library, source, alpha, beta)
}
fn published_and_tags(l: &Library, id: &str) -> (bool, Vec<String>) {
    let summary = l.detail(id, false).unwrap().summary;
    (summary.published, summary.tags)
}

#[test]
fn bulk_undo_restores_changed_items_and_keeps_later_edits() {
    let (_base, library, _source, alpha, beta) = two_skills();
    let command = CodexSkillPolicy::from_mode("command").unwrap();
    let query = SearchQuery::default();
    let (record, skipped) = library
        .bulk_matching(
            query,
            RepositorySelection::default(),
            2,
            Some(true),
            &["x".into()],
            Some(command),
        )
        .unwrap();
    assert_eq!((record.changed(), skipped), (2, 0));
    library
        .set_metadata(
            &beta,
            SkillMetadata {
                tags: vec!["mine".into()],
                category: String::new(),
                published: true,
            },
        )
        .unwrap();

    assert_eq!(library.undo_bulk(&record).unwrap(), (1, 1));
    assert_eq!(published_and_tags(&library, &alpha), (false, vec![]));
    assert_eq!(
        published_and_tags(&library, &beta),
        (false, vec!["mine".to_owned()])
    );
    for id in [&alpha, &beta] {
        assert_eq!(library.codex_policy(id).unwrap(), Default::default());
    }
}

#[test]
fn bulk_undo_skips_only_republication_of_unreadable_skills() {
    let (_base, library, source, alpha, beta) = two_skills();
    publish(&library, &alpha);
    publish(&library, &beta);
    let (record, _) = library
        .bulk_matching(
            SearchQuery::default(),
            RepositorySelection::default(),
            2,
            Some(false),
            &["y".into()],
            None,
        )
        .unwrap();
    fs::write(source.join("alpha/SKILL.md"), "no frontmatter\n").unwrap();

    assert_eq!(library.undo_bulk(&record).unwrap(), (1, 1));
    let (published, tags) = published_and_tags(&library, &alpha);
    assert!(!published && !tags.contains(&"y".to_owned()));
    let (published, tags) = published_and_tags(&library, &beta);
    assert!(published && !tags.contains(&"y".to_owned()));
}

#[test]
fn matching_bulk_cancels_on_stale_totals_or_failed_revalidation_and_filters_by_policy() {
    let (base, library, source, alpha, beta) = two_skills();
    // 1件でも公開の再検証に失敗すれば、全件を取り消す。
    let original = fs::read_to_string(source.join("beta/SKILL.md")).unwrap();
    fs::write(source.join("beta/SKILL.md"), "no frontmatter\n").unwrap();
    let failed = library.bulk_matching(
        SearchQuery::default(),
        RepositorySelection::default(),
        2,
        Some(true),
        &["x".into()],
        None,
    );
    assert!(failed.is_err());
    for id in [&alpha, &beta] {
        assert_eq!(published_and_tags(&library, id), (false, vec![]));
    }
    fs::write(source.join("beta/SKILL.md"), original).unwrap();
    let command = CodexSkillPolicy::from_mode("command").unwrap();
    let all = RepositorySelection::default;
    let stale = library.bulk_matching(
        SearchQuery::default(),
        all(),
        1,
        Some(true),
        &["x".into()],
        None,
    );
    assert!(stale.is_err());
    for id in [&alpha, &beta] {
        assert_eq!(published_and_tags(&library, id), (false, vec![]));
    }

    library
        .bulk_settings(std::slice::from_ref(&alpha), None, &[], Some(command))
        .unwrap();
    let only = |policy: &str| {
        library
            .search(
                SearchQuery {
                    policy: policy.into(),
                    ..Default::default()
                },
                false,
            )
            .unwrap()
    };
    let filtered = only("command");
    assert_eq!(filtered.total, 1);
    assert_eq!(filtered.skills[0].id, alpha);
    assert_eq!(
        (
            filtered.policy_counts.command,
            filtered.policy_counts.search
        ),
        (1, 1)
    );
    let (record, _) = library
        .bulk_matching(
            SearchQuery {
                policy: "command".into(),
                ..Default::default()
            },
            all(),
            1,
            Some(true),
            &[],
            None,
        )
        .unwrap();
    assert_eq!(record.changed(), 1);
    assert!(published_and_tags(&library, &alpha).0);
    assert!(!published_and_tags(&library, &beta).0);

    // 壊れた方式の値は、どの方式の件数にも絞り込みにも入れない。
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    db.execute(
        "UPDATE settings SET value='broken' WHERE key=?1",
        [format!("codex_policy:{alpha}")],
    )
    .unwrap();
    drop(db);
    let counts = only("").policy_counts;
    assert_eq!(
        (counts.command, counts.search, only("command").total),
        (0, 1, 0)
    );
}

#[test]
fn bulk_undo_unpublishes_rows_that_became_ignored_duplicates() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-library")
        .join(format!("undo-ignored-{}", uuid::Uuid::new_v4()));
    let source = base.join("source");
    let shallow = source.join("copy");
    fs::create_dir_all(source.join("nested/alpha")).unwrap();
    fs::write(
        source.join("nested/alpha/SKILL.md"),
        skill("alpha", "深い側"),
    )
    .unwrap();
    let library = Library::open(&base.join("data")).unwrap();
    library.add_source("local", &source).unwrap();
    unpublish_all(&library);
    let nested = id(&library);
    let (record, _) = library
        .bulk_matching(
            SearchQuery::default(),
            RepositorySelection::default(),
            1,
            Some(true),
            &[],
            None,
        )
        .unwrap();
    fs::create_dir_all(&shallow).unwrap();
    fs::write(shallow.join("SKILL.md"), skill("alpha", "浅い側")).unwrap();
    library.scan().unwrap();
    assert!(library.detail(&nested, false).is_err());

    assert_eq!(library.undo_bulk(&record).unwrap(), (1, 0));
    fs::remove_dir_all(&shallow).unwrap();
    library.scan().unwrap();
    assert!(!published_and_tags(&library, &nested).0);
}

#[test]
fn forget_missing_from_one_folder_keeps_other_folders() {
    let (base, library, source) = fixture();
    let other = base.join("other");
    fs::create_dir_all(other.join("beta")).unwrap();
    fs::write(other.join("beta/SKILL.md"), skill("beta", "本文")).unwrap();
    library.add_source("other", &other).unwrap();
    fs::remove_file(source.join("alpha/SKILL.md")).unwrap();
    fs::remove_file(other.join("beta/SKILL.md")).unwrap();
    library.scan().unwrap();
    let missing = |source: &str| SearchQuery {
        source: source.into(),
        status: "missing".into(),
        ..Default::default()
    };
    let deleted = library
        .forget_missing(missing("local"), RepositorySelection::default(), 1)
        .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(library.search(missing("other"), false).unwrap().total, 1);
}

#[test]
fn search_only_is_cleared_by_sync_targets() {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-library")
        .join(format!("search-only-{}", uuid::Uuid::new_v4()));
    let library = Library::open_for_user(&base.join("data"), &base.join("home"), None).unwrap();
    library.set_search_only(true).unwrap();
    assert!(library.search_only().unwrap());
    library.set_search_only(false).unwrap();
    assert!(!library.search_only().unwrap());

    library.set_search_only(true).unwrap();
    library.set_codex_enabled(true).unwrap();
    assert!(!library.search_only().unwrap());
    assert!(library.set_search_only(true).is_err());
    library.set_codex_enabled(false).unwrap();
    assert!(!library.search_only().unwrap());
}

/// 画面の入力欄は改行をCRLFで送るため、保存層が原本の改行へ合わせる。
#[test]
fn saving_follows_the_original_line_endings_and_restore_keeps_history_bytes() {
    let (_base, library, source) = fixture();
    let alpha = id(&library);
    let file = source.join("alpha/SKILL.md");
    let save = |content: &str| {
        let revision = library.detail(&alpha, false).unwrap().revision;
        library.save_content(&alpha, &revision, content)
    };
    let history = || library.detail(&alpha, false).unwrap().history;
    let crlf = |text: &str| text.replace('\n', "\r\n");

    // LF原本の無変更保存はバイト列も履歴も変えない。
    let lf = fs::read_to_string(&file).unwrap();
    save(&crlf(&lf)).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), lf);
    assert!(history().is_empty());

    // 混在の原本は、改行をそろえて同じ内容なら変えない。
    let mixed = lf.replacen('\n', "\r\n", 2);
    fs::write(&file, &mixed).unwrap();
    save(&crlf(&lf)).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), mixed);
    assert!(history().is_empty());

    // 単独のCRを含む原本も、入力欄がCRをLFにしただけの保存では変えない。
    let lone = lf.clone() + "a\rb\r\n";
    fs::write(&file, &lone).unwrap();
    save(&lone.replace("\r\n", "\n").replace('\r', "\n")).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), lone);
    assert!(history().is_empty());

    // CRLF原本はCRLFのまま保存し、無変更では何もしない。
    let original = crlf(&lf);
    fs::write(&file, &original).unwrap();
    save(&original).unwrap();
    save(&lf).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    assert!(history().is_empty());
    let edited = lf.replace("初版", "二版");
    save(&edited).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), crlf(&edited));

    // 復元は保存時のバイト列のまま戻す（直前の原本がLFでも改行を合わせない）。
    fs::write(&file, &lf).unwrap();
    let revision = library.detail(&alpha, false).unwrap().revision;
    library.restore(&alpha, history()[0].id, &revision).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), original);

    // 2 MiBの境界は、改行を合わせた後の長さで判定する。
    fs::write(&file, &lf).unwrap();
    let limit = 2 * 1024 * 1024;
    let mut exact = lf.clone();
    exact.push_str(&"a\n".repeat((limit - lf.len()) / 2));
    exact.push_str(&"a".repeat(limit - exact.len()));
    assert!(save(&crlf(&format!("{exact}a"))).is_err());
    save(&crlf(&exact)).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), exact);

    // 新しく作るスキルはLF。
    library
        .create_skill("local", "fresh", &crlf(&skill("fresh", "本文")))
        .unwrap();
    assert_eq!(
        fs::read_to_string(source.join("fresh/SKILL.md")).unwrap(),
        skill("fresh", "本文")
    );

    // 単独のCRでヘッダーを読めない原本は、入力欄の内容をそのまま保存すれば直る。
    for broken in [lf.replacen('\n', "\r", 1), lf.replace('\n', "\r")] {
        fs::write(&file, &broken).unwrap();
        library.scan().unwrap();
        assert!(
            library
                .detail(&alpha, false)
                .unwrap()
                .summary
                .error
                .is_some()
        );
        save(&crlf(&lf)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), lf);
        assert!(
            library
                .detail(&alpha, false)
                .unwrap()
                .summary
                .error
                .is_none()
        );
    }
}

#[test]
fn creating_a_skill_does_not_rebuild_a_missing_folder() {
    let (base, library, source) = fixture();
    fs::rename(&source, base.join("parked")).unwrap();
    let error = library
        .create_skill("local", "new", &skill("new", "本文"))
        .unwrap_err();
    assert_eq!(error.to_string(), "Cannot read source directory");
    assert!(!source.exists());
}

#[test]
fn forget_missing_failures_name_the_folder_and_relative_path() {
    let (base, library, source) = fixture();
    fs::remove_dir_all(source.join("alpha")).unwrap();
    library.scan().unwrap();
    fs::create_dir_all(base.join("elsewhere")).unwrap();
    skilvella::library::create_directory_link(&base.join("elsewhere"), &source.join("alpha"))
        .unwrap();
    library.set_source_display_name("local", "手元").unwrap();
    let error = library
        .forget_missing(SearchQuery::default(), RepositorySelection::default(), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("手元/alpha/SKILL.md"), "{error}");

    // フォルダーごと読めない場合は、OSの原因も詳細に残す。
    fs::rename(&source, base.join("parked")).unwrap();
    let error = library
        .forget_missing(SearchQuery::default(), RepositorySelection::default(), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("権限を確認してください。: "), "{error}");
}

#[test]
fn index_updates_touch_only_changed_rows_and_skip_ignored_duplicates() {
    let (base, library, source, alpha, beta) = two_skills();
    let db = rusqlite::Connection::open(base.join("data/library.sqlite3")).unwrap();
    let indexed = |id: &str| -> Vec<String> {
        let mut statement = db
            .prepare("SELECT content FROM skill_fts WHERE id=?1")
            .unwrap();
        statement
            .query_map([id], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let mark = || {
        db.execute(
            "UPDATE skill_fts SET content='sentinel' WHERE id=?1",
            [&alpha],
        )
        .unwrap();
    };
    mark();
    let one = std::slice::from_ref(&beta);
    let command = CodexSkillPolicy::from_mode("command").unwrap();
    library
        .bulk_settings(one, None, &[], Some(command))
        .unwrap();
    library
        .bulk_settings(one, None, &["tag".into()], None)
        .unwrap();
    assert_eq!(indexed(&alpha), ["sentinel"]);
    // 手動の再スキャンは全再構築する。
    library.scan().unwrap();
    assert_ne!(indexed(&alpha), ["sentinel"]);

    // 不採用の重複は索引に入れず、採用が入れ替われば索引も入れ替わる。
    write_skill(&source, "nested/deep/beta", "beta");
    library.scan().unwrap();
    let ignored = ignored_ids(&base);
    assert_eq!(ignored.len(), 1);
    assert!(indexed(&ignored[0]).is_empty());
    let revision = library.detail(&beta, false).unwrap().revision;
    library
        .save_content(&beta, &revision, &skill("renamed", "本文"))
        .unwrap();
    assert!(ignored_ids(&base).is_empty());
    assert_eq!(indexed(&ignored[0]).len(), 1);
}

/// 部分走査でも、読めない範囲の外で消えた行は不在になり、同名の深い側が昇格する。
#[test]
fn partial_scan_marks_vanished_rows_outside_the_unreadable_range_missing() {
    let (base, library, source) = fixture();
    write_skill(&source, "grp/x", "inside");
    write_skill(&source, "top", "twin");
    write_skill(&source, "deep/inner/leaf", "twin");
    library.scan().unwrap();
    assert_eq!(paths_named(&library, "twin", false), ["top/SKILL.md"]);
    if !deny_listing(&source.join("grp")) {
        return;
    }
    fs::remove_dir_all(source.join("top")).unwrap();
    let scanned = library.scan();
    allow_listing(&source.join("grp"));
    assert!(scanned.unwrap().errors > 0, "the scan must be partial");
    let present = library
        .search(
            SearchQuery {
                status: "present".into(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    let mut paths: Vec<_> = present
        .skills
        .iter()
        .map(|s| s.relative_path.as_str())
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "alpha/SKILL.md",
            "deep/inner/leaf/SKILL.md",
            "grp/x/SKILL.md"
        ]
    );
    assert!(ignored_ids(&base).is_empty());
}

/// 非ASCIIの大文字小文字だけの改名で残った不在行は削除できる。
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn forget_missing_removes_the_row_left_by_a_non_ascii_case_rename() {
    let (_base, library, source) = fixture();
    write_skill(&source, "Über", "umlaut");
    library.scan().unwrap();
    fs::rename(source.join("Über"), source.join("parked")).unwrap();
    fs::rename(source.join("parked"), source.join("über")).unwrap();
    // 改名後の行が同名の重複で不採用になっていても、古い行だけを消せる。
    write_skill(&source, "a", "umlaut");
    library.scan().unwrap();
    let query = SearchQuery {
        status: "missing".into(),
        ..Default::default()
    };
    assert_eq!(library.search(query.clone(), false).unwrap().total, 1);
    assert_eq!(
        library
            .forget_missing(query, RepositorySelection::default(), 1)
            .unwrap(),
        1
    );
    assert_eq!(paths_named(&library, "umlaut", false), ["a/SKILL.md"]);
}

/// 読めない子フォルダーがあっても、残りの参照ファイルと詳細は取得できる。
#[test]
fn unreadable_child_folder_only_drops_its_own_reference_files() {
    let (_base, library, source) = fixture();
    let alpha = id(&library);
    publish(&library, &alpha);
    for dir in ["alpha/open", "alpha/locked"] {
        fs::create_dir_all(source.join(dir)).unwrap();
        fs::write(source.join(dir).join("note.txt"), "note").unwrap();
    }
    let complete = library.detail(&alpha, true).unwrap();
    assert!(!complete.files_incomplete);
    if !deny_listing(&source.join("alpha/locked")) {
        return;
    }
    let partial = library.detail(&alpha, true);
    allow_listing(&source.join("alpha/locked"));
    let partial = partial.unwrap();
    assert!(partial.files_incomplete);
    assert_eq!(
        partial.files,
        ["SKILL.md", "open/note.txt", "reference.txt"]
    );
}
