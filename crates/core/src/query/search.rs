//! Hybrid search: FTS5 full text and vector neighbours, fused per message (RRF).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rusqlite::types::Value;
use rusqlite::{params_from_iter, Connection};

use crate::db::queue::{MAX_ATTEMPTS, STAGE_EMBED, STAGE_INDEX, STAGE_TEXT};
use crate::index::chunk::normalize_subject;
use crate::index::embed::{ModelState, SharedEmbedder};
use crate::index::service::blocking;
use crate::index::vectors::{VectorFilter, VectorStore};
use crate::query::fts;
use crate::query::read::parse_cursor;
use crate::{Db, Error, Result};

pub const DEFAULT_LIMIT: u32 = 10;
pub const MAX_LIMIT: u32 = 50;
pub const CANDIDATES: usize = 200;
pub const RRF_K: f64 = 60.0;

/// Embedding the query, and the vector search, may each take at most this long, else the
/// semantic part is off.
const SEMANTIC_TIMEOUT: Duration = Duration::from_secs(10);
/// Vector candidates when folder, sender or attachment filters (or the account filter or the
/// visible accounts, for mails filed under another account) drop some of them in SQL.
const FILTERED_CANDIDATES: usize = 1000;
/// Snippet of a chunk without a full-text highlight: its first chars.
const SNIPPET_CHARS: usize = 240;

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct SearchRequest {
    pub query: String,
    pub account_id: Option<i64>,
    pub folder_id: Option<i64>,
    pub sender: Option<String>,
    pub date_from: Option<i64>,
    pub date_to: Option<i64>,
    /// `Some(true)`: only mails with attachments; `Some(false)`: only those without.
    pub has_attachment: Option<bool>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    /// Only mails with a location in one of these accounts (`None`: all), in the full-text
    /// and the semantic candidates alike, before paging. Set by the caller from the agent's
    /// grants, never by the request itself.
    #[serde(skip)]
    pub visible_accounts: Option<Vec<i64>>,
}

/// The attachment whose text a hit's best chunk came from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HitAttachment {
    pub id: i64,
    pub filename: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SearchHit {
    pub message_id: i64,
    pub thread_id: Option<i64>,
    pub subject: Option<String>,
    pub from_name: Option<String>,
    pub from_addr: Option<String>,
    pub date: Option<i64>,
    pub snippet: String,
    pub has_attachments: bool,
    /// Set when the best chunk is attachment text (the snippet is attachment text then).
    pub attachment: Option<HitAttachment>,
    /// `"fulltext"`, `"semantic"`, in this order.
    pub matched: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub next_cursor: Option<String>,
    pub semantic_used: bool,
    pub index_complete: bool,
}

pub async fn search(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    req: SearchRequest,
) -> crate::Result<SearchResponse> {
    search_with(db, embedder, store, req, SEMANTIC_TIMEOUT).await
}

/// `search` with the semantic timeout as a parameter (tests use a short one).
async fn search_with(
    db: &Db,
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    req: SearchRequest,
    timeout: Duration,
) -> crate::Result<SearchResponse> {
    let limit = req.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let offset = parse_cursor(req.cursor.as_deref())?;
    let filters = Filters::of(&req)?;
    let expr = fts::match_expr(&req.query);
    let semantic = match &expr {
        Some(_) => semantic_candidates(embedder, store, &req, &filters, timeout).await,
        None => None,
    };
    let semantic_used = semantic.is_some();
    let (hits, next_cursor, index_complete) = blocking(db, move |db| {
        db.read(|c| {
            let full = match &expr {
                Some(e) => fulltext(c, e, &filters)?,
                None => Vec::new(),
            };
            let sem = match semantic {
                Some(ids) => semantic_rows(c, &ids, &filters)?,
                None => Vec::new(),
            };
            let metas = metas(c, &full.iter().chain(&sem).collect::<Vec<_>>())?;
            let mut fused = fuse(full, sem, metas);
            // only true duplicates (one mail stored twice) collapse; no hash never does
            let mut seen = HashSet::new();
            fused.retain(|f| f.meta.duplicate_key().is_none_or(|k| seen.insert(k)));
            let next_cursor = (fused.len() > offset + limit).then(|| (offset + limit).to_string());
            let page: Vec<Fused> = fused.into_iter().skip(offset).take(limit).collect();
            // snippets only for the returned page
            let snippets = snippets(c, expr.as_deref(), &page)?;
            let mut attached = hit_attachments(c, &page)?;
            let hits = page
                .into_iter()
                .zip(snippets)
                .map(|(f, s)| {
                    let a = attached.remove(&f.message_id);
                    f.into_hit(s, a)
                })
                .collect::<Vec<_>>();
            Ok((
                hits,
                next_cursor,
                index_complete(c, filters.visible.as_deref())?,
            ))
        })
    })
    .await?;
    Ok(SearchResponse {
        hits,
        next_cursor,
        semantic_used,
        index_complete,
    })
}

/// Chunk ids near the query (cosine distance at most the model's `max_distance`), nearest
/// first; `None` when the semantic part is off
/// (model not usable right now, embedding or vector search too slow, or any embed or
/// store error).
///
/// With an account filter a second search runs, prefiltered on the store's account, so a
/// small account's chunks are not crowded out of the top `n` by a large account's; without
/// one but with visible accounts, one prefiltered search per visible account runs. The
/// store files a mail under its first location's account only, so the unfiltered search
/// still runs for mails that also lie in the requested account. Remaining gap: such a mail,
/// filed under a large account and searched under a small one, can still be crowded out of
/// the unfiltered top `n` (no worse than with the unfiltered search alone).
async fn semantic_candidates(
    embedder: &SharedEmbedder,
    store: &dyn VectorStore,
    req: &SearchRequest,
    filters: &Filters,
    timeout: Duration,
) -> Option<Vec<i64>> {
    // Missing: never download from a search. Loading: the model lock is held for minutes.
    if !matches!(embedder.state(), ModelState::Ready | ModelState::Unloaded) {
        return None;
    }
    let vector = tokio::time::timeout(timeout, embedder.embed_query(&req.query))
        .await
        .ok()?
        .ok()?;
    let n = if filters.post_filters() {
        FILTERED_CANDIDATES
    } else {
        CANDIDATES
    };
    let base = VectorFilter {
        account_id: None,
        date_from: req.date_from,
        date_to: req.date_to,
    };
    // The accounts to search prefiltered as well: the requested one, else every visible one
    // (so a visible account is not crowded out by an invisible one). An account outside the
    // visible set finds nothing in SQL anyway.
    let filed: Vec<i64> = match (req.account_id, &req.visible_accounts) {
        (Some(a), _) => vec![a],
        (None, Some(v)) => v.clone(),
        (None, None) => Vec::new(),
    };
    // one timeout for all searches together
    let hits = tokio::time::timeout(timeout, async {
        let searches = std::iter::once(base).chain(filed.iter().map(|&a| VectorFilter {
            account_id: Some(a),
            ..base
        }));
        let lists =
            futures_util::future::try_join_all(searches.map(|f| store.search(&vector, n, f)))
                .await?;
        Ok::<_, crate::index::vectors::VectorError>(
            lists.into_iter().reduce(merge_nearest).unwrap_or_default(),
        )
    })
    .await
    .ok()?
    .ok()?;
    // nearest neighbours are always returned: only close ones count as related
    let max = embedder.max_distance();
    Some(
        hits.into_iter()
            .filter(|&(_, d)| d <= max)
            .map(|(id, _)| id)
            .collect(),
    )
}

/// Union of two nearest-first hit lists: each chunk once, at its smaller distance,
/// ordered by distance, then chunk id.
fn merge_nearest(a: Vec<(i64, f32)>, b: Vec<(i64, f32)>) -> Vec<(i64, f32)> {
    let mut nearest: HashMap<i64, f32> = HashMap::with_capacity(a.len() + b.len());
    for (id, d) in a.into_iter().chain(b) {
        nearest.entry(id).and_modify(|e| *e = e.min(d)).or_insert(d);
    }
    let mut merged: Vec<(i64, f32)> = nearest.into_iter().collect();
    merged.sort_by(|x, y| x.1.total_cmp(&y.1).then(x.0.cmp(&y.0)));
    merged
}

/// The SQL-side filters of a request.
struct Filters {
    account_id: Option<i64>,
    folder_id: Option<i64>,
    /// Trimmed, never empty.
    sender: Option<String>,
    date_from: Option<i64>,
    date_to: Option<i64>,
    has_attachment: Option<bool>,
    /// The visible accounts as a JSON array for `json_each`; `None`: all.
    visible: Option<String>,
}

impl Filters {
    fn of(req: &SearchRequest) -> Result<Filters> {
        Ok(Filters {
            visible: crate::query::read::visible_json(req.visible_accounts.as_deref())?,
            account_id: req.account_id,
            folder_id: req.folder_id,
            sender: req
                .sender
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            date_from: req.date_from,
            date_to: req.date_to,
            has_attachment: req.has_attachment,
        })
    }

    /// Filters the vector store cannot apply exactly (the store's account is only the first location's).
    fn post_filters(&self) -> bool {
        self.account_id.is_some()
            || self.visible.is_some()
            || self.folder_id.is_some()
            || self.sender.is_some()
            || self.has_attachment.is_some()
    }

    /// ` AND …` conditions on `m` (messages); pushes their values in placeholder order.
    /// The message must lie in some folder (of the account, the folder) in any case.
    fn sql(&self, values: &mut Vec<Value>) -> String {
        let mut sql = String::from(
            " AND EXISTS (SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id \
             WHERE l.message_id = m.id",
        );
        if let Some(a) = self.account_id {
            sql.push_str(" AND f.account_id = ?");
            values.push(a.into());
        }
        if let Some(v) = &self.visible {
            sql.push_str(" AND f.account_id IN (SELECT value FROM json_each(?))");
            values.push(v.clone().into());
        }
        if let Some(f) = self.folder_id {
            sql.push_str(" AND l.folder_id = ?");
            values.push(f.into());
        }
        sql.push(')');
        if let Some(s) = &self.sender {
            // LIKE ignores ASCII case; wildcards in the input match literally
            sql.push_str(" AND (m.from_addr LIKE ? ESCAPE '\\' OR m.from_name LIKE ? ESCAPE '\\')");
            let pattern = format!("%{}%", escape_like(s));
            values.push(pattern.clone().into());
            values.push(pattern.into());
        }
        if let Some(d) = self.date_from {
            sql.push_str(" AND m.date >= ?");
            values.push(d.into());
        }
        if let Some(d) = self.date_to {
            sql.push_str(" AND m.date < ?");
            values.push(d.into());
        }
        if let Some(has) = self.has_attachment {
            sql.push_str(if has { " AND " } else { " AND NOT " });
            sql.push_str(
                "EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id AND a.inline = 0)",
            );
        }
        sql
    }
}

/// Escapes LIKE wildcards (`%`, `_`) and the escape char `\` for `ESCAPE '\'`.
pub(crate) fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// One chunk of a candidate list; the list order is the rank.
struct Candidate {
    chunk_id: i64,
    message_id: i64,
}

/// The message fields of a hit (and what fusion and collapsing need).
struct Meta {
    thread_id: Option<i64>,
    subject: Option<String>,
    from_name: Option<String>,
    from_addr: Option<String>,
    date: Option<i64>,
    content_hash: Option<String>,
    has_attachments: bool,
}

impl Meta {
    /// Content hash, lowercased sender, normalized subject and date; `None` without a hash.
    fn duplicate_key(&self) -> Option<(String, String, String, Option<i64>)> {
        let hash = self.content_hash.clone()?;
        Some((
            hash,
            self.from_addr
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_lowercase(),
            normalize_subject(self.subject.as_deref().unwrap_or("")),
            self.date,
        ))
    }
}

fn json_ids(ids: impl IntoIterator<Item = i64>) -> Result<Value> {
    let ids: Vec<i64> = ids.into_iter().collect();
    serde_json::to_string(&ids)
        .map(Value::from)
        .map_err(|e| Error::Internal(e.to_string()))
}

fn candidates(c: &Connection, sql: &str, values: Vec<Value>) -> Result<Vec<Candidate>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(values), |r| {
        Ok(Candidate {
            chunk_id: r.get(0)?,
            message_id: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Top `CANDIDATES` chunks by bm25 (context weighted 4×; bm25 is negative, lower is better).
fn fulltext(c: &Connection, expr: &str, filters: &Filters) -> Result<Vec<Candidate>> {
    let mut values = vec![Value::from(expr.to_string())];
    let conditions = filters.sql(&mut values);
    values.push(Value::from(CANDIDATES as i64));
    let sql = format!(
        "SELECT c.id, c.message_id
         FROM chunks_fts JOIN chunks c ON c.id = chunks_fts.rowid
         JOIN messages m ON m.id = c.message_id
         WHERE chunks_fts MATCH ?{conditions}
         ORDER BY bm25(chunks_fts, 4.0, 1.0) LIMIT ?"
    );
    candidates(c, &sql, values)
}

/// The filtered chunks among `ids`, in the order of `ids`; unknown ids drop out.
fn semantic_rows(c: &Connection, ids: &[i64], filters: &Filters) -> Result<Vec<Candidate>> {
    let mut values = vec![json_ids(ids.iter().copied())?];
    let conditions = filters.sql(&mut values);
    let sql = format!(
        "SELECT c.id, c.message_id FROM chunks c JOIN messages m ON m.id = c.message_id
         WHERE c.id IN (SELECT value FROM json_each(?)){conditions}"
    );
    let mut by_chunk: HashMap<i64, Candidate> = candidates(c, &sql, values)?
        .into_iter()
        .map(|cand| (cand.chunk_id, cand))
        .collect();
    Ok(ids.iter().filter_map(|id| by_chunk.remove(id)).collect())
}

/// Message fields for the candidates' messages.
fn metas(c: &Connection, cands: &[&Candidate]) -> Result<HashMap<i64, Meta>> {
    let mut stmt = c.prepare(
        "SELECT id, thread_id, subject, from_name, from_addr, date, content_hash,
                EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = messages.id AND a.inline = 0)
         FROM messages
         WHERE id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = stmt.query_map([json_ids(cands.iter().map(|c| c.message_id))?], |r| {
        Ok((
            r.get(0)?,
            Meta {
                thread_id: r.get(1)?,
                subject: r.get(2)?,
                from_name: r.get(3)?,
                from_addr: r.get(4)?,
                date: r.get(5)?,
                content_hash: r.get(6)?,
                has_attachments: r.get(7)?,
            },
        ))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// No `text`, `index` or `embed` entry that still has attempts left.
/// `visible` (JSON array of account ids): only entries of messages (or of attachments of
/// messages) with a location in one of those accounts count, so another mailbox's backlog
/// does not show; `None` counts every entry.
fn index_complete(c: &Connection, visible: Option<&str>) -> Result<bool> {
    Ok(c.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM index_queue q
                            WHERE q.stage IN (?1, ?2, ?3) AND q.attempts < ?4
                              AND (?5 IS NULL OR EXISTS (
                                SELECT 1 FROM message_locations l
                                JOIN folders f ON f.id = l.folder_id
                                WHERE l.message_id = CASE q.object_type
                                        WHEN 'message' THEN q.object_id
                                        WHEN 'attachment' THEN (SELECT a.message_id
                                          FROM attachments a WHERE a.id = q.object_id)
                                      END
                                  AND f.account_id IN (SELECT value FROM json_each(?5)))))",
        rusqlite::params![STAGE_TEXT, STAGE_INDEX, STAGE_EMBED, MAX_ATTEMPTS, visible],
        |r| r.get(0),
    )?)
}

/// A message with its fused score and its best chunk per list.
struct Fused {
    message_id: i64,
    meta: Meta,
    score: f64,
    matched: Vec<&'static str>,
    fulltext_chunk: Option<i64>,
    semantic_chunk: Option<i64>,
}

impl Fused {
    fn into_hit(self, snippet: String, attachment: Option<HitAttachment>) -> SearchHit {
        let m = self.meta;
        SearchHit {
            message_id: self.message_id,
            thread_id: m.thread_id,
            subject: m.subject,
            from_name: m.from_name,
            from_addr: m.from_addr,
            date: m.date,
            snippet,
            has_attachments: m.has_attachments,
            attachment,
            matched: self.matched,
        }
    }
}

/// Reciprocal rank fusion per message: a message's rank in a list is the rank of its best
/// chunk (from 1). Sorted by score, then date, then id, all descending. Messages missing
/// from `metas` (deleted meanwhile) drop out.
fn fuse(full: Vec<Candidate>, sem: Vec<Candidate>, mut metas: HashMap<i64, Meta>) -> Vec<Fused> {
    let mut out: Vec<Fused> = Vec::new();
    let mut index: HashMap<i64, usize> = HashMap::new();
    for (list, label) in [(full, "fulltext"), (sem, "semantic")] {
        let semantic = label == "semantic";
        let mut seen = HashSet::new();
        for (i, cand) in list.into_iter().enumerate() {
            if !seen.insert(cand.message_id) {
                continue;
            }
            let score = 1.0 / (RRF_K + (i + 1) as f64);
            let k = match index.get(&cand.message_id) {
                Some(&k) => k,
                None => {
                    let Some(meta) = metas.remove(&cand.message_id) else {
                        continue;
                    };
                    index.insert(cand.message_id, out.len());
                    out.push(Fused {
                        message_id: cand.message_id,
                        meta,
                        score: 0.0,
                        matched: Vec::new(),
                        fulltext_chunk: None,
                        semantic_chunk: None,
                    });
                    out.len() - 1
                }
            };
            let f = &mut out[k];
            f.score += score;
            f.matched.push(label);
            if semantic {
                f.semantic_chunk = Some(cand.chunk_id);
            } else {
                f.fulltext_chunk = Some(cand.chunk_id);
            }
        }
    }
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(b.meta.date.cmp(&a.meta.date))
            .then(b.message_id.cmp(&a.message_id))
    });
    out
}

/// The attachment of each hit whose best chunk (full-text, else semantic) is attachment
/// text, by message id.
fn hit_attachments(c: &Connection, page: &[Fused]) -> Result<HashMap<i64, HitAttachment>> {
    let best = |f: &Fused| f.fulltext_chunk.or(f.semantic_chunk);
    let mut stmt = c.prepare(
        "SELECT ch.id, a.id, a.filename FROM chunks ch JOIN attachments a ON a.id = ch.attachment_id
         WHERE ch.id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut by_chunk: HashMap<i64, HitAttachment> = stmt
        .query_map([json_ids(page.iter().filter_map(best))?], |r| {
            Ok((
                r.get(0)?,
                HitAttachment {
                    id: r.get(1)?,
                    filename: r.get(2)?,
                },
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(page
        .iter()
        .filter_map(|f| Some((f.message_id, by_chunk.remove(&best(f)?)?)))
        .collect())
}

/// Snippets for one page of hits: the full-text snippet of the best full-text chunk, else
/// (empty, a hit in the context column only, or a semantic-only hit) the start of the chunk.
fn snippets(c: &Connection, expr: Option<&str>, page: &[Fused]) -> Result<Vec<String>> {
    let mut highlighted: HashMap<i64, String> = HashMap::new();
    if let Some(expr) = expr {
        let mut stmt = c.prepare(
            "SELECT rowid, snippet(chunks_fts, 1, '', '', ' … ', 24) FROM chunks_fts
             WHERE chunks_fts MATCH ?1 AND rowid IN (SELECT value FROM json_each(?2))",
        )?;
        let ids = json_ids(page.iter().filter_map(|f| f.fulltext_chunk))?;
        let rows = stmt.query_map(rusqlite::params![expr, ids], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for row in rows {
            let (id, s): (i64, String) = row?;
            if !s.is_empty() {
                highlighted.insert(id, s);
            }
        }
    }
    let plain_chunk = |f: &Fused| match f.fulltext_chunk {
        Some(id) if highlighted.contains_key(&id) => None,
        other => other.or(f.semantic_chunk),
    };
    let mut stmt = c.prepare(&format!(
        "SELECT id, substr(text, 1, {SNIPPET_CHARS}) FROM chunks
         WHERE id IN (SELECT value FROM json_each(?1))"
    ))?;
    let mut plain: HashMap<i64, String> = stmt
        .query_map([json_ids(page.iter().filter_map(plain_chunk))?], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(page
        .iter()
        .map(
            |f| match f.fulltext_chunk.and_then(|id| highlighted.get(&id)) {
                Some(s) => s.clone(),
                // a chunk deleted since the candidate query has no snippet
                None => plain_chunk(f)
                    .and_then(|id| plain.remove(&id))
                    .unwrap_or_default(),
            },
        )
        .collect())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Instant;

    use rusqlite::params;

    use super::*;
    use crate::db::queue::{self, MAX_ATTEMPTS, STAGE_INDEX};
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, attachments, chunks, folders, messages};
    use crate::index::embed::{
        EmbedError, Embedder, EmbedderProvider, FakeProvider, ModelState, SharedEmbedder,
    };
    use crate::index::service::{run_embed_stage, run_index_stage};
    use crate::index::vectors::{MemoryStore, StoreFailure, VectorError, VectorRow};
    use crate::Error;

    struct Fx {
        db: Db,
        acc: i64,
        inbox: i64,
        archive: i64,
        inbox2: i64,
        provider: Arc<FakeProvider>,
        emb: SharedEmbedder,
        store: Arc<MemoryStore>,
        next: Cell<u32>,
    }

    fn fx() -> Fx {
        let db = Db::open_in_memory().unwrap();
        let (acc, inbox, archive, inbox2) = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let b = accounts::insert(c, &new_account("b@x.de"), 1)?;
                Ok((
                    a,
                    folders::upsert(c, a, "INBOX", None)?,
                    folders::upsert(c, a, "Archiv", None)?,
                    folders::upsert(c, b, "INBOX", None)?,
                ))
            })
            .unwrap();
        let provider = Arc::new(FakeProvider::new("fake-a"));
        Fx {
            db,
            acc,
            inbox,
            archive,
            inbox2,
            emb: SharedEmbedder::new(provider.clone()),
            provider,
            store: Arc::new(MemoryStore::default()),
            next: Cell::new(1),
        }
    }

    fn req(q: &str) -> SearchRequest {
        SearchRequest {
            query: q.into(),
            ..Default::default()
        }
    }

    fn ids(r: &SearchResponse) -> Vec<i64> {
        r.hits.iter().map(|h| h.message_id).collect()
    }

    fn sorted(mut v: Vec<i64>) -> Vec<i64> {
        v.sort();
        v
    }

    fn hit(r: &SearchResponse, id: i64) -> &SearchHit {
        r.hits
            .iter()
            .find(|h| h.message_id == id)
            .unwrap_or_else(|| panic!("message {id} not in {r:?}"))
    }

    impl Fx {
        /// A mail from Eva in `folder`, queued for the index stage.
        fn mail(&self, folder: i64, date: i64, subject: &str, body: &str) -> i64 {
            let n = self.next.get();
            self.next.set(n + 1);
            self.db
                .write(|c| {
                    let id = add_msg(c, &format!("k{n}"), date, folder, n);
                    c.execute(
                        "UPDATE messages SET subject = ?1, from_name = 'Eva Muster',
                           from_addr = 'eva@x.de', body_text = ?2 WHERE id = ?3",
                        params![subject, body, id],
                    )?;
                    queue::enqueue_prio(c, "message", id, STAGE_INDEX, date)?;
                    Ok(id)
                })
                .unwrap()
        }

        fn set_sender(&self, id: i64, name: &str, addr: &str) {
            self.db
                .write(|c| {
                    c.execute(
                        "UPDATE messages SET from_name = ?1, from_addr = ?2 WHERE id = ?3",
                        params![name, addr, id],
                    )?;
                    Ok(())
                })
                .unwrap();
        }

        fn index_only(&self) {
            while run_index_stage(&self.db, 0).unwrap() > 0 {}
        }

        async fn index(&self) {
            self.index_only();
            run_embed_stage(&self.db, &self.emb, self.store.as_ref(), 1000)
                .await
                .unwrap();
        }

        async fn find(&self, r: SearchRequest) -> SearchResponse {
            search(&self.db, &self.emb, self.store.as_ref(), r)
                .await
                .unwrap()
        }

        async fn q(&self, query: &str) -> SearchResponse {
            self.find(req(query)).await
        }

        fn chunk_id(&self, id: i64) -> i64 {
            self.db.read(|c| chunks::for_message(c, id)).unwrap()[0].id
        }

        /// Replaces the stored vector of the message's first chunk.
        async fn set_vector(&self, id: i64, vector: Vec<f32>) {
            self.store
                .upsert(vec![VectorRow {
                    chunk_id: self.chunk_id(id),
                    vector,
                    account_id: self.acc,
                    date: 0,
                    sender: String::new(),
                }])
                .await
                .unwrap();
        }
    }

    /// The fake vector of `text`, pointing the other way (cosine distance 2).
    fn opposite(text: &str) -> Vec<f32> {
        FakeProvider::vector(text).into_iter().map(|x| -x).collect()
    }

    #[tokio::test]
    async fn unrelated_query_returns_no_semantic_hits() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        let b = fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index().await;
        for id in [a, b] {
            fx.set_vector(id, opposite("Zebra")).await;
        }
        let r = fx.q("Zebra").await;
        assert!(r.semantic_used);
        assert!(r.hits.is_empty(), "{r:?}");
    }

    #[tokio::test]
    async fn distant_vector_hit_is_dropped_but_fulltext_hit_stays() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        let b = fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        let near = fx.mail(fx.inbox, 300, "Urlaub", "Wir fahren nach Graz.");
        fx.index().await;
        fx.set_vector(a, opposite("Rechnung")).await;
        fx.set_vector(b, opposite("Rechnung")).await;
        // within the threshold: still a semantic hit
        fx.set_vector(near, FakeProvider::vector("Rechnung")).await;
        let r = fx.q("Rechnung").await;
        assert!(r.semantic_used);
        assert_eq!(sorted(ids(&r)), sorted(vec![a, near]), "{r:?}");
        assert_eq!(hit(&r, a).matched, vec!["fulltext"]);
        assert_eq!(hit(&r, near).matched, vec!["semantic"]);
        // a looser threshold lets the distant vectors back in
        fx.provider.set_max_distance(3.0);
        let r = fx.q("Rechnung").await;
        assert_eq!(hit(&r, a).matched, vec!["fulltext", "semantic"]);
        assert_eq!(hit(&r, b).matched, vec!["semantic"]);
    }

    #[tokio::test]
    async fn finds_by_body_word() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Die Stromrechnung ist da.");
        fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index().await;
        let r = fx.q("Stromrechnung").await;
        assert_eq!(r.hits[0].message_id, a);
        assert!(r.hits[0].matched.contains(&"fulltext"));
        assert!(r.hits[0].snippet.contains("Stromrechnung"), "{r:?}");
        assert_eq!(r.hits[0].subject.as_deref(), Some("Termin"));
        assert_eq!(r.hits[0].from_addr.as_deref(), Some("eva@x.de"));
        assert_eq!(r.hits[0].date, Some(100));
        assert!(r.hits[0].thread_id.is_some());
        assert!(r.semantic_used);
    }

    #[tokio::test]
    async fn finds_by_subject_only_when_text_is_empty() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Quartalsbericht", "");
        fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index().await;
        let r = fx.q("Quartalsbericht").await;
        assert_eq!(r.hits[0].message_id, a);
        assert!(r.hits[0].matched.contains(&"fulltext"));
        assert_eq!(r.hits[0].snippet, "");
    }

    #[tokio::test]
    async fn umlaut_and_case_insensitive() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Die Größe der Rechnung für März.");
        fx.index().await;
        for q in [
            "märz", "MARZ", "Maerz", "rechnung", "RECHNUNG", "grösse", "größe",
        ] {
            let r = fx.q(q).await;
            assert!(hit(&r, a).matched.contains(&"fulltext"), "{q}");
        }
    }

    #[tokio::test]
    async fn semantic_only_hit_is_found_and_marked() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Stromrechnung kommt bald");
        fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index().await;
        // the fake model maps the query exactly onto mail a
        fx.store
            .upsert(vec![VectorRow {
                chunk_id: fx.chunk_id(a),
                vector: FakeProvider::vector("Elektrizität"),
                account_id: fx.acc,
                date: 100,
                sender: "eva@x.de".into(),
            }])
            .await
            .unwrap();
        let r = fx.q("Elektrizität").await;
        assert!(r.semantic_used);
        assert_eq!(r.hits[0].message_id, a);
        assert_eq!(r.hits[0].matched, vec!["semantic"]);
        assert_eq!(r.hits[0].snippet, "Stromrechnung kommt bald");
    }

    #[tokio::test]
    async fn hit_in_both_lists_ranks_first_and_lists_both() {
        let fx = fx();
        // every vector counts as near: both paths see every chunk
        fx.provider.set_max_distance(3.0);
        let b = fx.mail(fx.inbox, 300, "Urlaub", "Wir fahren nach Wien.");
        let a = fx.mail(fx.inbox, 100, "Termin", "Die Rechnung ist offen.");
        fx.index().await;
        let r = fx.q("Rechnung").await;
        assert_eq!(ids(&r), vec![a, b]);
        assert_eq!(r.hits[0].matched, vec!["fulltext", "semantic"]);
        assert_eq!(r.hits[1].matched, vec!["semantic"]);
    }

    #[tokio::test]
    async fn filters_account_folder_sender_date() {
        let fx = fx();
        // every vector counts as near: both paths see every chunk
        fx.provider.set_max_distance(3.0);
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        let b = fx.mail(fx.archive, 200, "Termin", "Rechnung zwei");
        let c = fx.mail(fx.inbox2, 300, "Termin", "Rechnung drei");
        fx.set_sender(b, "Max Blau", "max@firma.at");
        fx.index().await;
        let check = |r: SearchResponse, want: Vec<i64>| {
            assert_eq!(sorted(ids(&r)), want, "{r:?}");
            // every hit came through both paths: the semantic path is filtered too
            for h in &r.hits {
                assert_eq!(h.matched, vec!["fulltext", "semantic"], "{r:?}");
            }
        };
        let with = |f: fn(&mut SearchRequest)| {
            let mut r = req("Rechnung");
            f(&mut r);
            r
        };
        check(fx.q("Rechnung").await, vec![a, b, c]);
        let mut r = req("Rechnung");
        r.account_id = Some(fx.acc);
        check(fx.find(r).await, vec![a, b]);
        let mut r = req("Rechnung");
        r.folder_id = Some(fx.archive);
        check(fx.find(r).await, vec![b]);
        let mut r = req("Rechnung");
        r.account_id = Some(fx.acc);
        r.folder_id = Some(fx.inbox2);
        check(fx.find(r).await, vec![]);
        check(
            fx.find(with(|r| r.sender = Some("MAX".into()))).await,
            vec![b],
        );
        check(
            fx.find(with(|r| r.sender = Some("firma.at".into()))).await,
            vec![b],
        );
        check(
            fx.find(with(|r| r.sender = Some("Muster".into()))).await,
            vec![a, c],
        );
        // LIKE wildcards are literal
        check(fx.find(with(|r| r.sender = Some("%".into()))).await, vec![]);
        check(fx.find(with(|r| r.sender = Some("_".into()))).await, vec![]);
        check(fx.find(with(|r| r.date_from = Some(200))).await, vec![b, c]);
        check(fx.find(with(|r| r.date_to = Some(200))).await, vec![a]);
        check(
            fx.find(with(|r| {
                r.date_from = Some(200);
                r.date_to = Some(300);
            }))
            .await,
            vec![b],
        );
    }

    #[tokio::test]
    async fn mail_in_two_folders_is_one_hit() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.db
            .write(|c| messages::upsert_location(c, a, fx.archive, 99, &[], &[]))
            .unwrap();
        fx.index().await;
        assert_eq!(ids(&fx.q("Rechnung").await), vec![a]);
        for folder in [fx.inbox, fx.archive] {
            let mut r = req("Rechnung");
            r.folder_id = Some(folder);
            assert_eq!(ids(&fx.find(r).await), vec![a]);
        }
    }

    #[tokio::test]
    async fn true_duplicates_are_collapsed() {
        let fx = fx();
        // same text, sender (case aside), normalized subject and date: one mail twice
        let a = fx.mail(fx.inbox, 100, "Termin", "Gleicher Text zur Rechnung");
        let b = fx.mail(fx.archive, 100, "AW: Termin", "Gleicher Text zur Rechnung");
        fx.set_sender(b, "Eva Muster", "EVA@x.de");
        let c = fx.mail(fx.inbox, 300, "Termin C", "Eine andere Rechnung");
        fx.index().await;
        let r = fx.q("Rechnung").await;
        let got = ids(&r);
        assert_eq!(got.len(), 2, "{r:?}");
        assert!(got.contains(&c));
        assert!(got.contains(&a) != got.contains(&b));
    }

    #[tokio::test]
    async fn distinct_mails_with_the_same_body_are_not_collapsed() {
        let fx = fx();
        let body = "Guten Tag,\n\nanbei erhalten Sie Ihre aktuelle Rechnung.";
        let jan = fx.mail(fx.inbox, 100, "Ihre Rechnung Januar 2026", body);
        let feb = fx.mail(fx.inbox, 200, "Ihre Rechnung Februar 2026", body);
        let mar = fx.mail(fx.inbox, 300, "Ihre Rechnung März 2026", body);
        // same subject and date, other sender; same everything but the date
        let other_sender = fx.mail(fx.inbox, 300, "Ihre Rechnung März 2026", body);
        fx.set_sender(other_sender, "Telekom", "billing@telekom.example");
        let other_date = fx.mail(fx.inbox, 301, "Ihre Rechnung März 2026", body);
        fx.index().await;
        let r = fx.q("Rechnung").await;
        assert_eq!(
            sorted(ids(&r)),
            sorted(vec![jan, feb, mar, other_sender, other_date]),
            "{r:?}"
        );
    }

    #[tokio::test]
    async fn mails_without_a_content_hash_never_collapse() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Quartalsbericht", "");
        let b = fx.mail(fx.archive, 100, "Quartalsbericht", "");
        fx.index().await;
        let hashes: Vec<Option<String>> = fx
            .db
            .read(|c| {
                Ok(c.prepare("SELECT content_hash FROM messages")?
                    .query_map([], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?)
            })
            .unwrap();
        assert!(hashes.iter().all(Option::is_none), "{hashes:?}");
        assert_eq!(
            sorted(ids(&fx.q("Quartalsbericht").await)),
            sorted(vec![a, b])
        );
    }

    #[tokio::test]
    async fn pagination_is_stable_and_ends() {
        let fx = fx();
        let all: Vec<i64> = (0..25)
            .map(|i| {
                fx.mail(
                    fx.inbox,
                    1000 + i,
                    "Termin",
                    &format!("Rechnung Nummer {i}"),
                )
            })
            .collect();
        fx.index().await;
        let mut seen = Vec::new();
        let mut cursor = None;
        for want in [10, 10, 5] {
            let mut r = req("Rechnung");
            r.limit = Some(10);
            r.cursor = cursor;
            let resp = fx.find(r).await;
            assert_eq!(resp.hits.len(), want);
            // snippets are computed for every page, not only the first
            for h in &resp.hits {
                assert!(h.snippet.starts_with("Rechnung Nummer"), "{h:?}");
            }
            seen.extend(ids(&resp));
            cursor = resp.next_cursor;
        }
        assert_eq!(cursor, None);
        assert_eq!(sorted(seen), sorted(all));
    }

    #[tokio::test]
    async fn limit_is_clamped() {
        let fx = fx();
        for i in 0..60 {
            fx.mail(
                fx.inbox,
                1000 + i,
                "Termin",
                &format!("Rechnung Nummer {i}"),
            );
        }
        fx.index().await;
        let with_limit = |l: Option<u32>| {
            let mut r = req("Rechnung");
            r.limit = l;
            r
        };
        let r = fx.find(with_limit(Some(1000))).await;
        assert_eq!(
            (r.hits.len(), r.next_cursor.as_deref()),
            (MAX_LIMIT as usize, Some("50"))
        );
        let r = fx.find(with_limit(Some(0))).await;
        assert_eq!((r.hits.len(), r.next_cursor.as_deref()), (1, Some("1")));
        let r = fx.find(with_limit(None)).await;
        assert_eq!(r.hits.len(), DEFAULT_LIMIT as usize);
    }

    #[tokio::test]
    async fn bad_cursor_is_invalid() {
        let fx = fx();
        for bad in ["abc", "-1", "", "1.5", "99999999999999999999"] {
            let mut r = req("Rechnung");
            r.cursor = Some(bad.into());
            let err = search(&fx.db, &fx.emb, fx.store.as_ref(), r)
                .await
                .unwrap_err();
            assert!(matches!(err, Error::Invalid(_)), "{bad}: {err}");
        }
        fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        let mut r = req("Rechnung");
        r.cursor = Some(u32::MAX.to_string());
        let resp = fx.find(r).await;
        assert_eq!((resp.hits.len(), resp.next_cursor), (0, None));
    }

    #[tokio::test]
    async fn empty_or_punctuation_query_returns_nothing() {
        let fx = fx();
        fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        for q in ["", "   ", "-- ** ()"] {
            let r = fx.q(q).await;
            assert!(r.hits.is_empty(), "{q:?}");
            assert_eq!(r.next_cursor, None);
            assert!(!r.semantic_used);
        }
    }

    #[tokio::test]
    async fn special_characters_never_error() {
        let fx = fx();
        fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        let long = "x".repeat(10_000);
        let many_words = "wort ".repeat(2_000);
        let queries = [
            "\"",
            "\"\"",
            "'; DROP TABLE messages; --",
            long.as_str(),
            many_words.as_str(),
            "😀🎉🙈",
            "NEAR(a b, 2)",
            "col:Rechnung ^Rechnung",
            "a AND OR NOT b",
            "\"unclosed phrase",
            "%_\\ ' ` ; *",
            "Rechnung* re* *",
            // U+0345 counts as alphabetic in Rust, but FTS5 folds it away
            "a\u{345}b \u{345} \u{345}\u{345}*",
            // combining marks only
            "\u{301}\u{308}\u{20DD} \u{301}*",
        ];
        assert_eq!(queries.len(), 14);
        for q in queries {
            let mut r = req(q);
            r.sender = Some(q.to_string());
            search(&fx.db, &fx.emb, fx.store.as_ref(), r)
                .await
                .unwrap_or_else(|e| panic!("{q:?}: {e}"));
            search(&fx.db, &fx.emb, fx.store.as_ref(), req(q))
                .await
                .unwrap_or_else(|e| panic!("{q:?}: {e}"));
        }
        let n: i64 = fx
            .db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn deleted_message_is_not_returned_even_with_a_stale_vector() {
        let fx = fx();
        // every vector counts as near: both paths see every chunk
        fx.provider.set_max_distance(3.0);
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        let b = fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index().await;
        assert_eq!(fx.store.count().await.unwrap(), 2);
        fx.db
            .write(|c| {
                c.execute("DELETE FROM messages WHERE id = ?1", [a])?;
                Ok(())
            })
            .unwrap();
        // the vector of a is still in the store
        assert_eq!(fx.store.count().await.unwrap(), 2);
        let r = fx.q("Rechnung").await;
        assert!(r.semantic_used);
        assert_eq!(ids(&r), vec![b]);
    }

    #[tokio::test]
    async fn works_without_model() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index_only();
        let p = Arc::new(FakeProvider::new("fake-a"));
        p.set_cached(false);
        let emb = SharedEmbedder::new(p.clone());
        assert_eq!(emb.state(), ModelState::Missing);
        let r = search(&fx.db, &emb, fx.store.as_ref(), req("Rechnung"))
            .await
            .unwrap();
        assert!(!r.semantic_used);
        assert_eq!(ids(&r), vec![a]);
        assert_eq!(r.hits[0].matched, vec!["fulltext"]);
        // search never triggers a download
        assert_eq!(p.loads(), 0);
    }

    #[tokio::test]
    async fn failed_model_is_skipped() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index_only();
        let p = Arc::new(FakeProvider::new("fake-a"));
        p.set_fail_load(true);
        let emb = SharedEmbedder::new(p.clone());
        assert!(emb.embed_query("x").await.is_err());
        assert_eq!(emb.state(), ModelState::Failed);
        p.set_fail_load(false);
        let r = search(&fx.db, &emb, fx.store.as_ref(), req("Rechnung"))
            .await
            .unwrap();
        assert!(!r.semantic_used);
        assert_eq!(ids(&r), vec![a]);
        assert_eq!(p.loads(), 0);
    }

    #[tokio::test]
    async fn store_error_only_disables_semantic() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.mail(fx.inbox, 200, "Urlaub", "Wir fahren nach Wien.");
        fx.index().await;
        for failure in [StoreFailure::Failed, StoreFailure::Unavailable] {
            fx.store.set_failure(Some(failure));
            let r = fx.q("Rechnung").await;
            assert!(!r.semantic_used);
            assert_eq!(ids(&r), vec![a]);
            assert_eq!(r.hits[0].matched, vec!["fulltext"]);
        }
        fx.store.set_failure(None);
        fx.provider.set_fail_embed(true);
        let r = fx.q("Rechnung").await;
        assert!(!r.semantic_used);
        assert_eq!(ids(&r), vec![a]);
    }

    #[tokio::test]
    async fn index_complete_reflects_the_queue() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        assert!(!fx.q("Rechnung").await.index_complete);
        fx.index_only();
        // indexed, embedding still due
        let r = fx.q("Rechnung").await;
        assert_eq!(ids(&r), vec![a]);
        assert!(!r.index_complete);
        run_embed_stage(&fx.db, &fx.emb, fx.store.as_ref(), 1000)
            .await
            .unwrap();
        assert!(fx.q("Rechnung").await.index_complete);
        // an entry that ran out of attempts is not pending any more
        fx.db
            .write(|c| {
                queue::enqueue(c, "message", a, STAGE_INDEX)?;
                queue::fail(c, "message", a, STAGE_INDEX, "e", 0)
            })
            .unwrap();
        assert!(!fx.q("Rechnung").await.index_complete);
        fx.db
            .write(|c| {
                for _ in 1..MAX_ATTEMPTS {
                    queue::fail(c, "message", a, STAGE_INDEX, "e", 0)?;
                }
                Ok(())
            })
            .unwrap();
        assert!(fx.q("Rechnung").await.index_complete);
    }

    #[tokio::test]
    async fn index_complete_waits_for_the_text_stage() {
        let fx = fx();
        let id = fx
            .db
            .write(|c| {
                let id = add_msg(c, "x", 10, fx.inbox, 1);
                queue::enqueue(c, "message", id, queue::STAGE_TEXT)?;
                Ok(id)
            })
            .unwrap();
        // text still to come: not complete
        assert!(!fx.q("Rechnung").await.index_complete);
        fx.db
            .write(|c| {
                c.execute(
                    "UPDATE index_queue SET attempts = ?1 WHERE object_id = ?2",
                    params![MAX_ATTEMPTS, id],
                )?;
                Ok(())
            })
            .unwrap();
        // the text failed for good: nothing pending any more
        assert!(fx.q("Rechnung").await.index_complete);
    }

    #[tokio::test]
    async fn index_complete_ignores_the_backlog_of_invisible_accounts() {
        let fx = fx();
        let other = account_of(&fx, fx.inbox2);
        fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        assert!(fx.q("Rechnung").await.index_complete);
        // only a mail of the other account still waits for its text
        let pending = fx
            .db
            .write(|c| {
                let id = add_msg(c, "pending", 10, fx.inbox2, 1);
                queue::enqueue(c, "message", id, queue::STAGE_TEXT)?;
                Ok(id)
            })
            .unwrap();
        let complete = |accounts: Option<Vec<i64>>| {
            fx.find(SearchRequest {
                visible_accounts: accounts,
                ..req("Rechnung")
            })
        };
        assert!(!complete(None).await.index_complete);
        assert!(complete(Some(vec![fx.acc])).await.index_complete);
        assert!(!complete(Some(vec![other])).await.index_complete);
        assert!(!complete(Some(vec![fx.acc, other])).await.index_complete);
        // an attachment of that mail waiting for the index stage counts the same way
        fx.db
            .write(|c| {
                c.execute("DELETE FROM index_queue WHERE object_id = ?1", [pending])?;
                Ok(())
            })
            .unwrap();
        assert!(complete(None).await.index_complete);
        let att = attach(&fx, pending, "a.pdf", "Text");
        fx.db
            .write(|c| {
                c.execute("DELETE FROM index_queue", [])?;
                queue::enqueue(c, "attachment", att, STAGE_INDEX)
            })
            .unwrap();
        assert!(!complete(None).await.index_complete);
        assert!(complete(Some(vec![fx.acc])).await.index_complete);
        assert!(!complete(Some(vec![other])).await.index_complete);
    }

    #[tokio::test]
    async fn mail_with_failed_text_is_searchable_by_its_header() {
        let fx = fx();
        let id = fx
            .db
            .write(|c| {
                let id = add_msg(c, "x", 10, fx.inbox, 1);
                c.execute(
                    "UPDATE messages SET subject = 'Steuerbescheid 2025' WHERE id = ?1",
                    [id],
                )?;
                queue::enqueue(c, "message", id, queue::STAGE_TEXT)?;
                for _ in 0..MAX_ATTEMPTS {
                    queue::fail_text(c, id, "e", 0)?;
                }
                Ok(id)
            })
            .unwrap();
        assert_eq!(run_index_stage(&fx.db, i64::MAX / 2).unwrap(), 1);
        run_embed_stage(&fx.db, &fx.emb, fx.store.as_ref(), i64::MAX / 2)
            .await
            .unwrap();
        let r = fx.q("Steuerbescheid").await;
        assert_eq!(ids(&r), vec![id]);
        assert!(r.index_complete);
    }

    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        cv: Condvar,
    }

    impl Gate {
        fn wait(&self) {
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.cv.wait(open).unwrap();
            }
        }
        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.cv.notify_all();
        }
    }

    /// Opens the gate when dropped, also when the test panics: a thread blocked on the
    /// gate would otherwise keep the test runtime from shutting down.
    struct OpenOnDrop(Arc<Gate>);

    impl Drop for OpenOnDrop {
        fn drop(&mut self) {
            self.0.open();
        }
    }

    /// Embeds like the fake, but `load` or `embed` waits for the gate.
    struct Gated {
        gate: Arc<Gate>,
        block_load: bool,
        block_embed: bool,
    }

    struct GatedEmbedder {
        gate: Arc<Gate>,
        block: bool,
    }

    impl Embedder for GatedEmbedder {
        fn embed(&mut self, texts: &[String]) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
            if self.block {
                self.gate.wait();
            }
            Ok(texts.iter().map(|t| FakeProvider::vector(t)).collect())
        }
    }

    impl EmbedderProvider for Gated {
        fn model_id(&self) -> &str {
            "fake-a"
        }
        fn dim(&self) -> usize {
            8
        }
        fn is_cached(&self) -> bool {
            true
        }
        fn max_distance(&self) -> f32 {
            2.0
        }
        fn expected_bytes(&self) -> u64 {
            0
        }
        fn threads(&self) -> u32 {
            1
        }
        fn set_threads(&self, _: u32) {}
        fn load(&self) -> std::result::Result<Box<dyn Embedder>, EmbedError> {
            if self.block_load {
                self.gate.wait();
            }
            Ok(Box::new(GatedEmbedder {
                gate: self.gate.clone(),
                block: self.block_embed,
            }))
        }
    }

    #[tokio::test]
    async fn loading_model_is_not_waited_for() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        let gate = Arc::new(Gate::default());
        let _open = OpenOnDrop(gate.clone());
        let emb = SharedEmbedder::new(Arc::new(Gated {
            gate: gate.clone(),
            block_load: true,
            block_embed: false,
        }));
        let loading = tokio::spawn({
            let emb = emb.clone();
            async move { emb.embed_query("x").await }
        });
        while emb.state() != ModelState::Loading {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let start = Instant::now();
        let r = tokio::time::timeout(
            Duration::from_secs(5),
            search(&fx.db, &emb, fx.store.as_ref(), req("Rechnung")),
        )
        .await
        .expect("search does not wait for the model")
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!r.semantic_used);
        assert_eq!(ids(&r), vec![a]);
        gate.open();
        loading.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn slow_query_embedding_times_out() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        let gate = Arc::new(Gate::default());
        let _open = OpenOnDrop(gate.clone());
        let emb = SharedEmbedder::new(Arc::new(Gated {
            gate: gate.clone(),
            block_load: false,
            block_embed: true,
        }));
        assert_eq!(emb.state(), ModelState::Unloaded);
        let start = Instant::now();
        let r = search_with(
            &fx.db,
            &emb,
            fx.store.as_ref(),
            req("Rechnung"),
            Duration::from_millis(200),
        )
        .await
        .unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!r.semantic_used);
        assert_eq!(ids(&r), vec![a]);
    }

    /// A store whose `search` never returns (held up by maintenance, a stuck disk).
    struct HangingStore(Arc<MemoryStore>);

    #[async_trait::async_trait]
    impl VectorStore for HangingStore {
        async fn upsert(&self, rows: Vec<VectorRow>) -> std::result::Result<(), VectorError> {
            self.0.upsert(rows).await
        }
        async fn delete(&self, ids: &[i64]) -> std::result::Result<(), VectorError> {
            self.0.delete(ids).await
        }
        async fn search(
            &self,
            _: &[f32],
            _: usize,
            _: VectorFilter,
        ) -> std::result::Result<Vec<(i64, f32)>, VectorError> {
            std::future::pending().await
        }
        async fn reset(&self) -> std::result::Result<(), VectorError> {
            self.0.reset().await
        }
        async fn maintain(&self) -> std::result::Result<(), VectorError> {
            self.0.maintain().await
        }
        async fn count(&self) -> std::result::Result<u64, VectorError> {
            self.0.count().await
        }
    }

    #[tokio::test]
    async fn hanging_vector_search_times_out_and_fulltext_hits_remain() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        fx.index().await;
        let store = HangingStore(fx.store.clone());
        // with an account filter both vector searches hang; one timeout covers the pair
        for account_id in [None, Some(fx.acc)] {
            let start = Instant::now();
            let r = tokio::time::timeout(
                Duration::from_secs(5),
                search_with(
                    &fx.db,
                    &fx.emb,
                    &store,
                    SearchRequest {
                        account_id,
                        ..req("Rechnung")
                    },
                    Duration::from_millis(200),
                ),
            )
            .await
            .expect("search does not wait for the vector store")
            .unwrap();
            assert!(start.elapsed() < Duration::from_secs(2));
            assert!(!r.semantic_used);
            assert_eq!(ids(&r), vec![a]);
            assert_eq!(r.hits[0].matched, vec!["fulltext"]);
        }
    }

    fn account_of(fx: &Fx, folder: i64) -> i64 {
        fx.db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT account_id FROM folders WHERE id = ?1",
                    [folder],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn account_filter_finds_a_small_accounts_chunk_next_to_a_large_account() {
        let fx = fx();
        let small = fx.mail(fx.inbox, 100, "Termin", "Stromrechnung kommt bald");
        fx.index().await;
        let other = account_of(&fx, fx.inbox2);
        let q = FakeProvider::vector("Elektrizität");
        // The large account: more exact matches than the vector search returns. Stand-ins for its
        // chunks; semantic_rows drops them like chunks filtered out in SQL.
        fx.store
            .upsert(
                (0..FILTERED_CANDIDATES as i64)
                    .map(|i| VectorRow {
                        chunk_id: 1_000_000 + i,
                        vector: q.clone(),
                        account_id: other,
                        date: 100,
                        sender: String::new(),
                    })
                    .collect(),
            )
            .await
            .unwrap();
        // The small account's chunk: near (cosine distance about 0.04), behind every crowd row.
        let mut near = q.clone();
        let k = near.iter().position(|&x| x > 0.0).unwrap();
        let next = (k + 1) % near.len();
        near[next] = 0.3;
        fx.set_vector(small, near).await;
        let mut r = req("Elektrizität");
        r.account_id = Some(fx.acc);
        let r = fx.find(r).await;
        assert!(r.semantic_used);
        assert_eq!(ids(&r), vec![small], "{r:?}");
        assert_eq!(r.hits[0].matched, vec!["semantic"]);
    }

    #[tokio::test]
    async fn mail_in_two_accounts_is_found_semantically_under_either_account() {
        let fx = fx();
        let a = fx.mail(fx.inbox, 100, "Termin", "Stromrechnung kommt bald");
        // the same mail (same Message-ID) also lies in the other account
        fx.db
            .write(|c| messages::upsert_location(c, a, fx.inbox2, 77, &[], &[]))
            .unwrap();
        fx.index().await;
        // filed under fx.acc, the account of its first location
        fx.set_vector(a, FakeProvider::vector("Elektrizität")).await;
        let other = account_of(&fx, fx.inbox2);
        for acc in [fx.acc, other] {
            let mut r = req("Elektrizität");
            r.account_id = Some(acc);
            let r = fx.find(r).await;
            assert_eq!(ids(&r), vec![a], "account {acc}: {r:?}");
            assert_eq!(r.hits[0].matched, vec!["semantic"]);
        }
    }

    fn visible(r: SearchRequest, accounts: &[i64]) -> SearchRequest {
        SearchRequest {
            visible_accounts: Some(accounts.to_vec()),
            ..r
        }
    }

    #[tokio::test]
    async fn search_skips_invisible_accounts_fulltext() {
        let fx = fx();
        let other = account_of(&fx, fx.inbox2);
        let a = fx.mail(fx.inbox, 100, "Termin", "Rechnung eins");
        let b = fx.mail(fx.archive, 200, "Termin", "Rechnung zwei");
        let c = fx.mail(fx.inbox2, 300, "Termin", "Rechnung drei");
        fx.index().await;
        // full text only
        fx.provider.set_fail_embed(true);
        let r = fx.q("Rechnung").await;
        assert!(!r.semantic_used);
        assert_eq!(sorted(ids(&r)), sorted(vec![a, b, c]));
        let r = fx.find(visible(req("Rechnung"), &[fx.acc])).await;
        assert_eq!(sorted(ids(&r)), sorted(vec![a, b]), "{r:?}");
        let r = fx.find(visible(req("Rechnung"), &[other])).await;
        assert_eq!(ids(&r), vec![c], "{r:?}");
        assert!(fx.find(visible(req("Rechnung"), &[])).await.hits.is_empty());
        // an explicit account outside the set finds nothing
        let mut r = visible(req("Rechnung"), &[fx.acc]);
        r.account_id = Some(other);
        assert!(fx.find(r).await.hits.is_empty());
        // a folder of an invisible account finds nothing either
        let mut r = visible(req("Rechnung"), &[fx.acc]);
        r.folder_id = Some(fx.inbox2);
        assert!(fx.find(r).await.hits.is_empty());
        // a mail in both accounts is found under either
        fx.db
            .write(|conn| messages::upsert_location(conn, c, fx.inbox, 77, &[], &[]))
            .unwrap();
        let r = fx.find(visible(req("Rechnung"), &[fx.acc])).await;
        assert_eq!(sorted(ids(&r)), sorted(vec![a, b, c]), "{r:?}");
    }

    /// Files the message's first chunk under `account` with `vector`.
    async fn set_vector_in(fx: &Fx, id: i64, account: i64, vector: Vec<f32>) {
        fx.store
            .upsert(vec![VectorRow {
                chunk_id: fx.chunk_id(id),
                vector,
                account_id: account,
                date: 0,
                sender: String::new(),
            }])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn search_skips_invisible_accounts_semantic() {
        let fx = fx();
        let other = account_of(&fx, fx.inbox2);
        let a = fx.mail(fx.inbox, 100, "Termin", "Stromrechnung kommt bald");
        let c = fx.mail(fx.inbox2, 200, "Termin", "Stromrechnung auch hier");
        fx.index().await;
        let q = FakeProvider::vector("Elektrizität");
        set_vector_in(&fx, a, fx.acc, q.clone()).await;
        set_vector_in(&fx, c, other, q.clone()).await;
        // semantic-only hits: the query word is in no text
        let r = fx.q("Elektrizität").await;
        assert!(r.semantic_used);
        assert_eq!(sorted(ids(&r)), sorted(vec![a, c]));
        let r = fx.find(visible(req("Elektrizität"), &[fx.acc])).await;
        assert!(r.semantic_used);
        assert_eq!(ids(&r), vec![a], "{r:?}");
        assert_eq!(r.hits[0].matched, vec!["semantic"]);
        let r = fx.find(visible(req("Elektrizität"), &[other])).await;
        assert_eq!(ids(&r), vec![c], "{r:?}");
        assert!(fx
            .find(visible(req("Elektrizität"), &[]))
            .await
            .hits
            .is_empty());

        // The invisible account crowds the vector search with more exact matches than it
        // returns; the visible account's near chunk is still found.
        fx.store
            .upsert(
                (0..FILTERED_CANDIDATES as i64)
                    .map(|i| VectorRow {
                        chunk_id: 1_000_000 + i,
                        vector: q.clone(),
                        account_id: other,
                        date: 100,
                        sender: String::new(),
                    })
                    .collect(),
            )
            .await
            .unwrap();
        let mut near = q.clone();
        let k = near.iter().position(|&x| x > 0.0).unwrap();
        let next = (k + 1) % near.len();
        near[next] = 0.3;
        set_vector_in(&fx, a, fx.acc, near).await;
        let r = fx.find(visible(req("Elektrizität"), &[fx.acc])).await;
        assert!(r.semantic_used);
        assert_eq!(ids(&r), vec![a], "{r:?}");
    }

    #[tokio::test]
    async fn search_paging_with_visible_accounts_is_stable() {
        let fx = fx();
        // every vector counts as near: both paths see every chunk
        fx.provider.set_max_distance(3.0);
        let mut want = Vec::new();
        for i in 0..30 {
            // every other mail lies in the invisible account
            let folder = if i % 2 == 0 { fx.inbox } else { fx.inbox2 };
            let id = fx.mail(folder, 1000 + i, "Termin", &format!("Rechnung Nummer {i}"));
            if i % 2 == 0 {
                want.push(id);
            }
        }
        fx.index().await;
        let mut seen = Vec::new();
        let mut cursor = None;
        for _ in 0..3 {
            let mut r = visible(req("Rechnung"), &[fx.acc]);
            r.limit = Some(5);
            r.cursor = cursor;
            let resp = fx.find(r).await;
            assert!(resp.semantic_used);
            assert_eq!(resp.hits.len(), 5, "{resp:?}");
            for h in &resp.hits {
                assert_eq!(h.matched, vec!["fulltext", "semantic"], "{h:?}");
            }
            seen.extend(ids(&resp));
            cursor = resp.next_cursor;
        }
        assert_eq!(cursor, None);
        let unique: HashSet<i64> = seen.iter().copied().collect();
        assert_eq!(unique.len(), seen.len(), "duplicates: {seen:?}");
        assert_eq!(sorted(seen), sorted(want));
    }

    #[test]
    fn merge_nearest_keeps_each_chunk_once_at_its_smaller_distance() {
        let merged = merge_nearest(
            vec![(1, 0.1), (2, 0.3), (3, 0.3)],
            vec![(3, 0.2), (4, 0.1), (2, 0.4)],
        );
        assert_eq!(merged, vec![(1, 0.1), (4, 0.1), (3, 0.2), (2, 0.3)]);
    }

    /// An attachment row for the mail, with `text` as its single indexed chunk.
    fn attach(fx: &Fx, message: i64, name: &str, text: &str) -> i64 {
        use crate::mail::model::PartInfo;
        fx.db
            .write(|c| {
                attachments::sync_for_message(
                    c,
                    message,
                    &[PartInfo {
                        part: "2".into(),
                        mime_type: "application/pdf".into(),
                        charset: None,
                        encoding: None,
                        size: 10,
                        filename: Some(name.into()),
                        is_attachment: true,
                        disposition: None,
                    }],
                    Some(1),
                    1_000_000,
                    |_, _| true,
                )?;
                let id = attachments::for_message(c, message)?[0].id;
                chunks::replace_for_attachment(
                    c,
                    id,
                    message,
                    &format!("Anhang: {name}"),
                    &[text.to_string()],
                )?;
                Ok(id)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn a_word_only_in_an_attachment_finds_the_mail_and_names_the_attachment() {
        let fx = fx();
        let m = fx.mail(fx.inbox, 100, "Unterlagen", "siehe Anhang");
        fx.index_only();
        let att = attach(
            &fx,
            m,
            "vertrag.pdf",
            "Kuendigungsfrist betraegt drei Monate",
        );
        let r = fx.q("Kuendigungsfrist").await;
        assert_eq!(ids(&r), vec![m]);
        let h = hit(&r, m);
        assert_eq!(
            h.attachment,
            Some(HitAttachment {
                id: att,
                filename: Some("vertrag.pdf".into())
            })
        );
        assert!(h.has_attachments);
        assert!(h.snippet.contains("Kuendigungsfrist"), "{}", h.snippet);
        // a body hit names no attachment
        let r = fx.q("siehe").await;
        assert_eq!(hit(&r, m).attachment, None);
        assert!(hit(&r, m).has_attachments);
    }

    #[tokio::test]
    async fn has_attachment_filters_both_ways() {
        let fx = fx();
        let with = fx.mail(fx.inbox, 100, "Rechnung", "Rechnung anbei");
        let without = fx.mail(fx.inbox, 90, "Rechnung", "Rechnung folgt");
        fx.index_only();
        attach(&fx, with, "r.pdf", "Summe");
        let find = |h| {
            fx.find(SearchRequest {
                has_attachment: h,
                ..req("Rechnung")
            })
        };
        assert_eq!(sorted(ids(&find(None).await)), sorted(vec![with, without]));
        assert_eq!(ids(&find(Some(true)).await), vec![with]);
        assert_eq!(ids(&find(Some(false)).await), vec![without]);
        assert!(!hit(&find(None).await, without).has_attachments);
    }

    /// An attachment row from a part with the given type and disposition.
    fn attach_part(fx: &Fx, message: i64, part: &str, mime: &str, disposition: Option<&str>) {
        use crate::mail::model::PartInfo;
        fx.db
            .write(|c| {
                attachments::sync_for_message(
                    c,
                    message,
                    &[PartInfo {
                        part: part.into(),
                        mime_type: mime.into(),
                        charset: None,
                        encoding: None,
                        size: 10,
                        filename: Some(format!("f{part}")),
                        is_attachment: true,
                        disposition: disposition.map(String::from),
                    }],
                    Some(1),
                    1_000_000,
                    |_, _| true,
                )
            })
            .unwrap();
    }

    #[tokio::test]
    async fn inline_images_do_not_count_as_attachments() {
        let fx = fx();
        let logo = fx.mail(fx.inbox, 100, "Rechnung", "Rechnung mit Logo");
        let pdf = fx.mail(fx.inbox, 90, "Rechnung", "Rechnung als PDF");
        let shown = fx.mail(fx.inbox, 80, "Rechnung", "Rechnung Foto");
        fx.index_only();
        // signature logo without disposition and an inline-disposed image: not attachments
        attach_part(&fx, logo, "2", "image/png", None);
        attach_part(&fx, logo, "3", "image/jpeg", Some("inline"));
        // a PDF shown inline stays a real attachment, an image as attachment too
        attach_part(&fx, pdf, "2", "application/pdf", Some("inline"));
        attach_part(&fx, shown, "2", "image/jpeg", Some("attachment"));
        let find = |h| {
            fx.find(SearchRequest {
                has_attachment: h,
                ..req("Rechnung")
            })
        };
        assert_eq!(
            sorted(ids(&find(Some(true)).await)),
            sorted(vec![pdf, shown])
        );
        assert_eq!(ids(&find(Some(false)).await), vec![logo]);
        let all = find(None).await;
        assert!(!hit(&all, logo).has_attachments);
        assert!(hit(&all, pdf).has_attachments);
        assert!(hit(&all, shown).has_attachments);
    }
}
