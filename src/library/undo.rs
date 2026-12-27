//! 一括変更の取り消し。変えた値はサーバーのメモリにだけ持ち、再起動で失効する。

use super::{
    CONTENT_LIMIT, Library, delete_setting, index_snapshot, normalize_tags, parse, put, read_text,
    refresh_valid_deferred, setting, update_fts,
};
use crate::model::CodexSkillPolicy;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// 取り消せる期間。
const UNDO_TTL: Duration = Duration::from_secs(600);
/// 保持する記録の上限。超えた分は古い順に破棄する。
const UNDO_LIMIT: usize = 16;

/// 一括変更1回分の記録。指定した変更内容と、実際に値が変わったスキルの前後の値を持つ。
#[derive(Clone, Debug, Default)]
pub struct BulkRecord {
    pub published: Option<bool>,
    pub add_tags: Vec<String>,
    pub codex: Option<CodexSkillPolicy>,
    pub(super) items: Vec<BulkChange>,
}

impl BulkRecord {
    /// 実際に値が変わったスキルの数。
    pub fn changed(&self) -> usize {
        self.items.len()
    }
}

/// 1件分の前後の値（前, 後）。方式は設定の生値で、未設定は `None`。
#[derive(Clone, Debug)]
pub(super) struct BulkChange {
    pub(super) id: String,
    pub(super) published: (bool, bool),
    pub(super) tags: (Vec<String>, Vec<String>),
    pub(super) policy: (Option<String>, Option<String>),
}

impl BulkChange {
    pub(super) fn changed(&self) -> bool {
        self.published.0 != self.published.1
            || self.tags.0 != self.tags.1
            || self.policy.0 != self.policy.1
    }
}

type Entry = (Uuid, Instant, Arc<BulkRecord>);

/// 取り消しの記録置き場。`AppState` ごとに持つ。
#[derive(Clone, Default)]
pub struct BulkUndoStore(Arc<Mutex<Vec<Entry>>>);

impl BulkUndoStore {
    fn entries(&self) -> MutexGuard<'_, Vec<Entry>> {
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|(_, time, _)| time.elapsed() < UNDO_TTL);
        entries
    }

    /// 何も変わらなかった操作は取り消すものがないため記録しない。
    pub fn insert(&self, id: Uuid, record: BulkRecord) {
        if record.changed() > 0 {
            self.put_back((id, Instant::now(), Arc::new(record)));
        }
    }

    pub fn get(&self, id: Uuid) -> Option<Arc<BulkRecord>> {
        self.entries()
            .iter()
            .find(|entry| entry.0 == id)
            .map(|entry| entry.2.clone())
    }

    /// 記録を取り出す。二重に押しても2回目は失効扱いになる。
    pub fn take(&self, id: Uuid) -> Option<Entry> {
        let mut entries = self.entries();
        let index = entries.iter().position(|entry| entry.0 == id)?;
        Some(entries.remove(index))
    }

    /// 取り消しに失敗したときに、期限を変えずに戻す。
    pub fn put_back(&self, entry: Entry) {
        let mut entries = self.entries();
        entries.push(entry);
        entries.sort_by_key(|entry| entry.1);
        let excess = entries.len().saturating_sub(UNDO_LIMIT);
        entries.drain(..excess);
    }
}

impl Library {
    /// 一括変更を項目ごとに取り消し、(戻したスキル数, 戻せない項目があったスキル数) を返す。
    ///
    /// 現在の値が一括変更後の値と同じ項目だけを戻し、後から変えられた項目には触らない。
    /// 公開へ戻すときは公開操作と同じ再検証を行い、通らないスキルは公開だけを飛ばす。
    /// それ以外は、重複で不採用になった行や外されたフォルダーの行も、行があれば戻す
    /// （公開のまま残すと、後で採用されたときに公開される）。
    pub fn undo_bulk(&self, record: &BulkRecord) -> Result<(usize, usize)> {
        let _guard = self.write_guard()?;
        self.ensure_no_pending_migration()?;
        let c = self.connection()?;
        let tx = c.unchecked_transaction()?;
        let before = index_snapshot(&tx)?;
        let mut touched = HashSet::new();
        let (mut restored, mut kept) = (0, 0);
        for change in &record.items {
            if self.undo_change(&tx, change, &mut touched)? {
                restored += 1;
            } else {
                kept += 1;
            }
        }
        for source in touched {
            Self::resolve_duplicates(&tx, &source)?;
        }
        update_fts(&tx, &before)?;
        tx.commit()?;
        Ok((restored, kept))
    }

    /// 1件を戻し、変えた項目がすべて元の値になれば `true`。
    fn undo_change(
        &self,
        c: &Connection,
        change: &BulkChange,
        touched: &mut HashSet<String>,
    ) -> Result<bool> {
        let id = change.id.as_str();
        // 削除されたIDには戻す先がない。
        let row: Option<(String, bool)> = c
            .prepare_cached("SELECT tags,published FROM skills WHERE id=?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((raw, published)) = row else {
            return Ok(false);
        };
        let mut complete = true;

        let (before, after) = change.published;
        if before != after && published != before {
            // 2値なので、前の値と違えば一括変更後の値のまま。
            let mut apply = true;
            if before {
                // 読み取り・解析の失敗はこのスキルの公開だけを飛ばし、DBの失敗は全体を取り消す。
                match self.locate(c, id) {
                    Ok((_, path))
                        if read_text(&path, CONTENT_LIMIT)
                            .and_then(|content| parse(&content))
                            .is_ok() =>
                    {
                        touched.extend(refresh_valid_deferred(c, id, &path)?);
                    }
                    _ => apply = false,
                }
            }
            if apply {
                c.prepare_cached("UPDATE skills SET published=?2 WHERE id=?1")?
                    .execute(rusqlite::params![id, before])?;
            } else {
                complete = false;
            }
        }

        let (before, after) = &change.tags;
        if before != after {
            let current = normalize_tags(&serde_json::from_str::<Vec<String>>(&raw)?)?;
            if current == *after {
                c.prepare_cached("UPDATE skills SET tags=?2 WHERE id=?1")?
                    .execute(rusqlite::params![id, serde_json::to_string(before)?])?;
            } else if current != *before {
                complete = false;
            }
        }

        let (before, after) = &change.policy;
        if before != after {
            let key = format!("codex_policy:{id}");
            let current = setting(c, &key)?;
            if current == *after {
                match before {
                    Some(value) => put(c, &key, value)?,
                    None => delete_setting(c, &key)?,
                }
            } else if current != *before {
                complete = false;
            }
        }
        Ok(complete)
    }
}
