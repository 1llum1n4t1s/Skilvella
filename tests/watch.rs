use skilvella::{AppState, library::Library, model::SearchQuery, watch};
use std::{fs, path::PathBuf, time::Duration};

struct WatchTask(tokio::task::JoinHandle<()>);
impl Drop for WatchTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn fixture() -> (AppState, PathBuf) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".work/test-watch")
        .join(uuid::Uuid::new_v4().to_string());
    let source = base.join("source");
    fs::create_dir_all(source.join("demo")).unwrap();
    fs::write(source.join("demo/SKILL.md"), content("initialwatchtoken")).unwrap();
    let library = Library::open(&base.join("data")).unwrap();
    library.add_source("fixture", &source).unwrap();
    (AppState::new(library), source)
}
fn content(word: &str) -> String {
    format!(
        "---\nname: watcher-fixture\ndescription: External file event integration\n---\n{word}\n"
    )
}

async fn indexed(state: &AppState, term: &str, missing: bool) -> bool {
    let term = term.to_owned();
    state
        .run(move |library| {
            Ok(library
                .search(
                    SearchQuery {
                        q: term,
                        status: if missing {
                            "missing".into()
                        } else {
                            String::new()
                        },
                        ..Default::default()
                    },
                    false,
                )?
                .total
                == 1)
        })
        .await
        .unwrap()
}

async fn wait_for_index(state: &AppState, term: &str, missing: bool, task: &WatchTask) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut poll = tokio::time::interval(Duration::from_millis(100));
        loop {
            assert!(!task.0.is_finished(), "File watcher exited before indexing");
            if indexed(state, term, missing).await {
                break;
            }
            poll.tick().await;
        }
    })
    .await
    .expect("Explicit watcher rescan did not update the index");
}

async fn external_edit(state: &AppState, source: &std::path::Path, term: &str, task: &WatchTask) {
    let path = source.join("demo/SKILL.md");
    let text = content(term);
    // Registration has no public readiness hook. Repeat only the external write,
    // without explicit rescans, so success requires an actual filesystem event.
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut retry = tokio::time::interval(Duration::from_millis(200));
        loop {
            assert!(
                !task.0.is_finished(),
                "File watcher exited before the external edit"
            );
            retry.tick().await;
            fs::write(&path, &text).unwrap();
            if indexed(state, term, false).await {
                break;
            }
        }
    })
    .await
    .expect("Actual external file events did not update the index");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_skill_file_changes_are_automatically_indexed() {
    let (state, source) = fixture();
    let mut task = WatchTask(watch::start(state.clone()));
    fs::write(
        source.join("demo/SKILL.md"),
        content("registrationreadytoken"),
    )
    .unwrap();
    state.rescan.notify_one();
    wait_for_index(&state, "registrationreadytoken", false, &task).await;
    external_edit(&state, &source, "externalonlineeventtoken", &task).await;
    assert!(!indexed(&state, "registrationreadytoken", false).await);
    task.0.abort();
    let _ = (&mut task.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_offline_source_is_rewatched_after_explicit_rescan() {
    let (state, source) = fixture();
    let parked = source.with_file_name("source-offline");
    fs::rename(&source, &parked).unwrap();
    let mut task = WatchTask(watch::start(state.clone()));
    state.rescan.notify_one();
    // A newly missing catalog row proves the watcher ran while the source was offline.
    wait_for_index(&state, "initialwatchtoken", true, &task).await;
    fs::rename(&parked, &source).unwrap();
    fs::write(source.join("demo/SKILL.md"), content("returnedrescantoken")).unwrap();
    state.rescan.notify_one();
    wait_for_index(&state, "returnedrescantoken", false, &task).await;
    external_edit(&state, &source, "externalreturnedeventtoken", &task).await;
    assert!(!indexed(&state, "returnedrescantoken", false).await);
    task.0.abort();
    let _ = (&mut task.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returned_source_is_rewatched_after_sync_alone() {
    let (state, source) = fixture();
    let mut task = WatchTask(watch::start(state.clone()));
    state.rescan.notify_one();
    external_edit(&state, &source, "beforeofflinetoken", &task).await;
    let parked = source.with_file_name("source-offline");
    fs::rename(&source, &parked).unwrap();
    state.rescan.notify_one();
    wait_for_index(&state, "beforeofflinetoken", true, &task).await;
    // 監視の走査（450msのまとめ待ち）と保留中の再スキャン通知を消化させ、監視が外れた状態で戻す。
    tokio::time::sleep(Duration::from_secs(2)).await;
    fs::rename(&parked, &source).unwrap();
    // 明示の再スキャンは通知せず、定期同期と同じ呼び出しだけで監視が張り直される。
    state
        .run(|library| library.sync_codex_entries())
        .await
        .unwrap();
    external_edit(&state, &source, "externalsyncreturnedtoken", &task).await;
    task.0.abort();
    let _ = (&mut task.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relocated_source_is_watched_at_its_new_location() {
    let (state, source) = fixture();
    let mut task = WatchTask(watch::start(state.clone()));
    // 利用者が元のフォルダーを移動し、登録の場所だけを付け替える（ファイルは動かさない）。
    let moved = source.with_file_name("source-moved");
    fs::rename(&source, &moved).unwrap();
    let alias = "fixture";
    state
        .run_mut(move |library| library.relocate_source(alias, &moved))
        .await
        .unwrap();
    state.rescan.notify_one();
    wait_for_index(&state, "initialwatchtoken", false, &task).await;
    // 新しい場所の外部編集が、明示再スキャンなしの実ファイルイベントで反映される。
    let moved = source.with_file_name("source-moved");
    external_edit(&state, &moved, "relocatedeventtoken", &task).await;
    assert!(!indexed(&state, "initialwatchtoken", false).await);
    task.0.abort();
    let _ = (&mut task.0).await;
}

/// 監視の走査が不在の印を外した場合も、戻ったフォルダーの監視を張り直す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returned_source_is_rewatched_after_another_folder_triggers_the_scan() {
    let (state, source) = fixture();
    let other = source.with_file_name("other");
    fs::create_dir_all(&other).unwrap();
    let path = other.clone();
    state
        .run_mut(move |library| library.add_source("other", &path))
        .await
        .unwrap();
    let mut task = WatchTask(watch::start(state.clone()));
    state.rescan.notify_one();
    external_edit(&state, &source, "beforeremovaltoken", &task).await;
    let trigger = |count: u32| fs::write(other.join("note.txt"), count.to_string()).unwrap();

    fs::remove_dir_all(&source).unwrap();
    trigger(1);
    wait_for_index(&state, "beforeremovaltoken", true, &task).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    fs::create_dir_all(source.join("demo")).unwrap();
    fs::write(source.join("demo/SKILL.md"), content("recreatedtoken")).unwrap();
    trigger(2);
    wait_for_index(&state, "recreatedtoken", false, &task).await;
    tokio::time::sleep(Duration::from_secs(2)).await;

    external_edit(&state, &source, "externalrecreatedtoken", &task).await;
    task.0.abort();
    let _ = (&mut task.0).await;
}
