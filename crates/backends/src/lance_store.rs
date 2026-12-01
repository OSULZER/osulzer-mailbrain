//! LanceDB vector store: one table `chunk_vectors`, cosine search, upsert by `chunk_id`.
//!
//! Error texts carry only the operation and a coarse cause: lance errors can contain file
//! paths, vectors or filter expressions, so they are never passed on.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use arrow_array::types::Float32Type;
use arrow_array::{
    Array, FixedSizeListArray, Float32Array, Int64Array, RecordBatch, RecordBatchIterator,
    StringArray,
};
use arrow_schema::{DataType, Field, Schema};
use async_trait::async_trait;
use futures::TryStreamExt;
use lancedb::index::scalar::BTreeIndexBuilder;
use lancedb::index::vector::IvfPqIndexBuilder;
use lancedb::index::Index;
use lancedb::query::{ExecutableQuery, QueryBase, Select};
use lancedb::table::OptimizeAction;
use lancedb::{Connection, DistanceType, Table};
use mailbrain_core::index::vectors::{VectorError, VectorFilter, VectorRow, VectorStore};
use tokio::sync::{Mutex, RwLock};

const TABLE: &str = "chunk_vectors";
const DELETE_BATCH: usize = 500;
/// Old dataset versions are kept this long (every write makes one).
const VERSION_RETENTION: Duration = Duration::from_secs(3600);
/// From this many rows on, `maintain` builds a vector index (brute force is fast below).
const INDEX_MIN_ROWS: usize = 50_000;
const REFINE_FACTOR: u32 = 10;
/// Name of the scalar index on `chunk_id` (serves merge_insert and delete).
const CHUNK_ID_INDEX: &str = "chunk_id_idx";
/// From this many segments on, `maintain` merges an index into one (see `merge_index_segments`).
const MAX_INDEX_SEGMENTS: u32 = 8;

/// Lance's own caps (6 GiB index, 1 GiB metadata) are server-sized: the caches never shrink,
/// and a segment merge in `maintain` fills them to the cap. Searches on a store merged into one
/// segment need about 16 MB at 470 000 rows (measured 2026-11-30), so 64 MB leaves room to grow.
const INDEX_CACHE_BYTES: usize = 64 * 1024 * 1024;
const METADATA_CACHE_BYTES: usize = 32 * 1024 * 1024;

fn session() -> Arc<lance::session::Session> {
    Arc::new(lance::session::Session::new(
        INDEX_CACHE_BYTES,
        METADATA_CACHE_BYTES,
        Arc::new(lance::io::ObjectStoreRegistry::default()),
    ))
}

/// `optimize(All)` gives every unindexed fragment its own new index segment, and Lance only
/// compacts fragments covered by the same segments. Merging an index's segments into one once
/// there are `MAX_INDEX_SEGMENTS` of them lets the following compaction join the fragments;
/// without it both grow with every small write (and with them the cache and the search time).
async fn merge_index_segments(table: &Table) -> Result<(), VectorError> {
    let indices = table
        .list_indices()
        .await
        .map_err(|e| map_err("list indices", e))?;
    for idx in indices {
        let segments = table
            .index_stats(&idx.name)
            .await
            .map_err(|e| map_err("index stats", e))?
            .and_then(|s| s.num_indices)
            .unwrap_or(1);
        if segments >= MAX_INDEX_SEGMENTS {
            let mut options = lancedb::table::OptimizeOptions::merge(segments as usize);
            options.index_names = Some(vec![idx.name.clone()]);
            table
                .optimize(OptimizeAction::Index(options))
                .await
                .map_err(|e| map_err("merge index", e))?;
        }
    }
    Ok(())
}

pub struct LanceStore {
    /// The caches of `db`; held for the timing test.
    #[cfg_attr(not(test), allow(dead_code))]
    session: Arc<lance::session::Session>,
    db: Connection,
    dim: usize,
    /// Swapped by `reset`, which alone holds the write lock (no search or write meets a
    /// table that is being dropped). Searches only ever take the read lock.
    table: RwLock<Table>,
    /// Serializes writes, `maintain` and `reset`. Lance datasets are versioned: compaction,
    /// pruning and the index build work on a snapshot and commit a new version, so searches
    /// run on during maintenance; writes wait so they never conflict with a compaction commit.
    writes: Mutex<()>,
    indexed: AtomicBool,
    retention: Duration,
    /// `INDEX_MIN_ROWS`; smaller in tests.
    index_min_rows: usize,
}

fn schema(dim: usize) -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("chunk_id", DataType::Int64, false),
        Field::new(
            "vector",
            DataType::FixedSizeList(
                Arc::new(Field::new("item", DataType::Float32, true)),
                dim as i32,
            ),
            false,
        ),
        Field::new("account_id", DataType::Int64, false),
        Field::new("date", DataType::Int64, false),
        // Unused (see `VectorRow::sender`); kept so existing tables need no schema change.
        Field::new("sender", DataType::Utf8, false),
    ]))
}

/// A short cause without the lance message.
fn cause(e: &lancedb::Error) -> &'static str {
    use lancedb::Error as E;
    match e {
        E::InvalidInput { .. } | E::Schema { .. } | E::InvalidExpression { .. } => "invalid input",
        E::TableNotFound { .. } | E::TableCorrupted { .. } => "table missing or damaged",
        E::CreateDir { .. } | E::ObjectStore { .. } => "storage error",
        E::Runtime { .. } | E::Timeout { .. } => "runtime error",
        _ => "backend error",
    }
}

/// True for a lance error caused by storage (IO, missing or damaged files, disk cap).
fn lance_storage(e: &lance_core::Error) -> bool {
    use lance_core::Error as L;
    matches!(
        e,
        L::IO { .. }
            | L::NotFound { .. }
            | L::DatasetNotFound { .. }
            | L::CorruptFile { .. }
            | L::DiskCapExceeded { .. }
    )
}

/// True when any error in the chain is an IO error (`std::io`, object store or lance IO).
/// Transparent variants (`External`) report their inner error's source, so they are
/// opened explicitly.
fn chain_has_storage(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur = Some(e);
    while let Some(err) = cur {
        if err.is::<std::io::Error>() {
            return true;
        }
        if let Some(l) = err.downcast_ref::<lance_core::Error>() {
            if lance_storage(l) {
                return true;
            }
            if let lance_core::Error::External { source } = l {
                return chain_has_storage(source.as_ref());
            }
        }
        if let Some(d) = err.downcast_ref::<lancedb::Error>() {
            if is_storage(d) {
                return true;
            }
        }
        cur = err.source();
    }
    false
}

/// True when the error comes from the storage under the store (disk full, permissions,
/// missing files), not from the rows of the call.
fn is_storage(e: &lancedb::Error) -> bool {
    use lancedb::Error as E;
    match e {
        E::CreateDir { .. }
        | E::ObjectStore { .. }
        | E::TableNotFound { .. }
        | E::TableCorrupted { .. } => true,
        E::Lance { source } => chain_has_storage(source),
        E::External { source } => chain_has_storage(source.as_ref()),
        E::Other {
            source: Some(source),
            ..
        } => chain_has_storage(source.as_ref()),
        other => std::error::Error::source(other).is_some_and(chain_has_storage),
    }
}

/// Storage errors make the whole store unavailable (nothing is charged to a mail);
/// everything else is a failure of this call's data.
fn map_err(op: &str, e: lancedb::Error) -> VectorError {
    if is_storage(&e) {
        VectorError::Unavailable(format!("{op}: {}", cause(&e)))
    } else {
        VectorError::Failed(format!("{op}: {}", cause(&e)))
    }
}

fn unavailable(op: &str, e: lancedb::Error) -> VectorError {
    VectorError::Unavailable(format!("{op}: {}", cause(&e)))
}

/// The dimension of the table's `vector` column, if it has one of the expected shape.
async fn table_dim(table: &Table) -> Option<usize> {
    let schema = table.schema().await.ok()?;
    match schema.field_with_name("vector").ok()?.data_type() {
        DataType::FixedSizeList(_, n) => usize::try_from(*n).ok(),
        _ => None,
    }
}

/// True when some index covers `column`.
async fn has_index_on(table: &Table, column: &str) -> bool {
    table
        .list_indices()
        .await
        .map(|v| v.iter().any(|i| i.columns.iter().any(|c| c == column)))
        .unwrap_or(false)
}

async fn create_table(db: &Connection, dim: usize) -> Result<Table, VectorError> {
    db.create_empty_table(TABLE, schema(dim))
        .execute()
        .await
        .map_err(|e| unavailable("create table", e))
}

impl LanceStore {
    /// Opens (creating directory and table when missing). A table whose vector dimension is not
    /// `dim` belongs to another model and is dropped and recreated.
    pub async fn open(dir: &Path, dim: usize) -> Result<LanceStore, VectorError> {
        if dim == 0 || dim > i32::MAX as usize {
            return Err(VectorError::Unavailable("invalid dimension".into()));
        }
        std::fs::create_dir_all(dir)
            .map_err(|_| VectorError::Unavailable("cannot create store directory".into()))?;
        let path = dir
            .to_str()
            .ok_or_else(|| VectorError::Unavailable("store path is not valid UTF-8".into()))?;
        let session = session();
        let db = lancedb::connect(path)
            .session(session.clone())
            .execute()
            .await
            .map_err(|e| unavailable("connect", e))?;
        let names = db
            .table_names()
            .execute()
            .await
            .map_err(|e| unavailable("list tables", e))?;
        let table = if names.iter().any(|n| n == TABLE) {
            let t = db
                .open_table(TABLE)
                .execute()
                .await
                .map_err(|e| unavailable("open table", e))?;
            if table_dim(&t).await == Some(dim) {
                t
            } else {
                drop(t);
                db.drop_table(TABLE, &[])
                    .await
                    .map_err(|e| unavailable("drop table", e))?;
                create_table(&db, dim).await?
            }
        } else {
            create_table(&db, dim).await?
        };
        let indexed = has_index_on(&table, "vector").await;
        Ok(LanceStore {
            session,
            db,
            dim,
            table: RwLock::new(table),
            writes: Mutex::new(()),
            indexed: AtomicBool::new(indexed),
            retention: VERSION_RETENTION,
            index_min_rows: INDEX_MIN_ROWS,
        })
    }

    fn batch(&self, rows: &[VectorRow]) -> Result<RecordBatch, VectorError> {
        let vectors = rows
            .iter()
            .map(|r| Some(r.vector.iter().copied().map(Some).collect::<Vec<_>>()));
        RecordBatch::try_new(
            schema(self.dim),
            vec![
                Arc::new(Int64Array::from_iter_values(
                    rows.iter().map(|r| r.chunk_id),
                )),
                Arc::new(
                    FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
                        vectors,
                        self.dim as i32,
                    ),
                ),
                Arc::new(Int64Array::from_iter_values(
                    rows.iter().map(|r| r.account_id),
                )),
                Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.date))),
                Arc::new(StringArray::from_iter_values(
                    rows.iter().map(|r| r.sender.as_str()),
                )),
            ],
        )
        .map_err(|_| VectorError::Failed("cannot build record batch".into()))
    }
}

#[async_trait]
impl VectorStore for LanceStore {
    async fn upsert(&self, rows: Vec<VectorRow>) -> Result<(), VectorError> {
        if rows.is_empty() {
            return Ok(());
        }
        // the model and the store disagree: no single mail is to blame
        if rows.iter().any(|r| r.vector.len() != self.dim) {
            return Err(VectorError::Unavailable(
                "vector has the wrong dimension".into(),
            ));
        }
        // merge_insert rejects several source rows for one key: the last one wins.
        let unique: BTreeMap<i64, VectorRow> = rows.into_iter().map(|r| (r.chunk_id, r)).collect();
        let rows: Vec<VectorRow> = unique.into_values().collect();
        let batch = self.batch(&rows)?;
        let _writes = self.writes.lock().await;
        let table = self.table.read().await;
        let mut merge = table.merge_insert(&["chunk_id"]);
        merge
            .when_matched_update_all(None)
            .when_not_matched_insert_all();
        merge
            .execute(Box::new(RecordBatchIterator::new(
                vec![Ok(batch)],
                schema(self.dim),
            )))
            .await
            .map_err(|e| map_err("upsert", e))?;
        Ok(())
    }

    async fn delete(&self, chunk_ids: &[i64]) -> Result<(), VectorError> {
        let _writes = self.writes.lock().await;
        let table = self.table.read().await;
        for part in chunk_ids.chunks(DELETE_BATCH) {
            let list: Vec<String> = part.iter().map(|id| id.to_string()).collect();
            table
                .delete(&format!("chunk_id IN ({})", list.join(",")))
                .await
                .map_err(|e| map_err("delete", e))?;
        }
        Ok(())
    }

    async fn search(
        &self,
        vector: &[f32],
        limit: usize,
        filter: VectorFilter,
    ) -> Result<Vec<(i64, f32)>, VectorError> {
        if vector.len() != self.dim {
            return Err(VectorError::Failed("vector has the wrong dimension".into()));
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        let table = self.table.read().await;
        let mut query = table
            .query()
            .nearest_to(vector)
            .map_err(|e| map_err("search", e))?
            .distance_type(DistanceType::Cosine)
            .select(Select::columns(&["chunk_id"]))
            .limit(limit);
        if self.indexed.load(Ordering::Relaxed) {
            query = query.refine_factor(REFINE_FACTOR);
        }
        // i64 values only: nothing in the expression comes from user text
        let mut filters = Vec::new();
        if let Some(a) = filter.account_id {
            filters.push(format!("account_id = {a}"));
        }
        if let Some(from) = filter.date_from {
            filters.push(format!("date >= {from}"));
        }
        if let Some(to) = filter.date_to {
            filters.push(format!("date < {to}"));
        }
        if !filters.is_empty() {
            query = query.only_if(filters.join(" AND "));
        }
        let batches: Vec<RecordBatch> = query
            .execute()
            .await
            .map_err(|e| map_err("search", e))?
            .try_collect()
            .await
            .map_err(|e| map_err("search", e))?;
        let mut hits = Vec::new();
        for b in &batches {
            let ids = b
                .column_by_name("chunk_id")
                .and_then(|c| c.as_any().downcast_ref::<Int64Array>());
            let dist = b
                .column_by_name("_distance")
                .and_then(|c| c.as_any().downcast_ref::<Float32Array>());
            let (Some(ids), Some(dist)) = (ids, dist) else {
                return Err(VectorError::Failed("unexpected search result shape".into()));
            };
            for i in 0..b.num_rows() {
                hits.push((ids.value(i), dist.value(i)));
            }
        }
        hits.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        hits.truncate(limit);
        Ok(hits)
    }

    async fn reset(&self) -> Result<(), VectorError> {
        let _writes = self.writes.lock().await;
        let mut table = self.table.write().await;
        self.db
            .drop_table(TABLE, &[])
            .await
            .map_err(|e| unavailable("drop table", e))?;
        *table = create_table(&self.db, self.dim).await?;
        self.indexed.store(false, Ordering::Relaxed);
        Ok(())
    }

    async fn maintain(&self) -> Result<(), VectorError> {
        let _writes = self.writes.lock().await;
        // A handle on the current table; the read lock is not held, so a search never waits
        // here. `reset` cannot swap the table meanwhile: it needs `writes`.
        let table = self.table.read().await.clone();
        merge_index_segments(&table).await?;
        table
            .optimize(OptimizeAction::All)
            .await
            .map_err(|e| map_err("optimize", e))?;
        table
            .optimize(OptimizeAction::Prune {
                older_than: Some(
                    lancedb::table::Duration::from_std(self.retention).unwrap_or_default(),
                ),
                delete_unverified: Some(false),
                error_if_tagged_old_versions: None,
            })
            .await
            .map_err(|e| map_err("prune", e))?;
        let mut indexed = has_index_on(&table, "vector").await;
        let mut rows = None;
        if !indexed {
            let n = table
                .count_rows(None)
                .await
                .map_err(|e| map_err("count", e))?;
            rows = Some(n);
            if n >= self.index_min_rows {
                table
                    .create_index(
                        &["vector"],
                        Index::IvfPq(
                            IvfPqIndexBuilder::default().distance_type(DistanceType::Cosine),
                        ),
                    )
                    .execute()
                    .await
                    .map_err(|e| map_err("create index", e))?;
                indexed = true;
            }
        }
        self.indexed.store(indexed, Ordering::Relaxed);
        // After the vector index, so a failing build never blocks it. The build commits one
        // new dataset version or nothing; on an error the next `maintain` tries again.
        if !has_index_on(&table, "chunk_id").await {
            let rows = match rows {
                Some(n) => n,
                None => table
                    .count_rows(None)
                    .await
                    .map_err(|e| map_err("count", e))?,
            };
            if rows > 0 {
                table
                    .create_index(&["chunk_id"], Index::BTree(BTreeIndexBuilder::default()))
                    .name(CHUNK_ID_INDEX.to_string())
                    .execute()
                    .await
                    .map_err(|e| map_err("create index", e))?;
            }
        }
        Ok(())
    }

    async fn count(&self) -> Result<u64, VectorError> {
        let table = self.table.read().await;
        let n = table
            .count_rows(None)
            .await
            .map_err(|e| map_err("count", e))?;
        Ok(n as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIM: usize = 8;

    fn vec_for(seed: u64) -> Vec<f32> {
        let mut s = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut v: Vec<f32> = (0..DIM)
            .map(|_| {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((s >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0
            })
            .collect();
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter_mut().for_each(|x| *x /= n);
        v
    }

    fn row(chunk_id: i64, vector: Vec<f32>, date: i64) -> VectorRow {
        VectorRow {
            chunk_id,
            vector,
            account_id: 1,
            date,
            sender: "eva@x.de".into(),
        }
    }

    fn unit(i: usize) -> Vec<f32> {
        let mut v = vec![0.0; DIM];
        v[i] = 1.0;
        v
    }

    async fn store() -> (tempfile::TempDir, LanceStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = LanceStore::open(&dir.path().join("vectors"), DIM)
            .await
            .unwrap();
        (dir, s)
    }

    fn ids(h: Vec<(i64, f32)>) -> Vec<i64> {
        h.into_iter().map(|x| x.0).collect()
    }

    /// Search times and cache size on a COPY of a real store: `MAILBRAIN_VECTORS_COPY` names
    /// it; with `MAILBRAIN_MAINTAIN` set, one `maintain` runs first (it writes to the copy).
    /// Run with `--ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn search_timing_on_a_copy() {
        let dir = std::env::var("MAILBRAIN_VECTORS_COPY").unwrap();
        let s = LanceStore::open(Path::new(&dir), 384).await.unwrap();
        if std::env::var("MAILBRAIN_MAINTAIN").is_ok() {
            let t0 = std::time::Instant::now();
            s.maintain().await.unwrap();
            println!("[stats] maintain: {:?}", t0.elapsed());
        }
        {
            let t = s.table.read().await;
            println!("[stats] table: {:?}", t.stats().await.unwrap());
            for idx in t.list_indices().await.unwrap() {
                println!(
                    "[stats] index {}: {:?}",
                    idx.name,
                    t.index_stats(&idx.name).await.unwrap()
                );
            }
        }
        let query = |seed: u64| {
            let mut x = seed.wrapping_add(17);
            let mut v: Vec<f32> = (0..384)
                .map(|_| {
                    x = x
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    ((x >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0
                })
                .collect();
            let n = v.iter().map(|a| a * a).sum::<f32>().sqrt();
            v.iter_mut().for_each(|a| *a /= n);
            v
        };
        let mut times = Vec::new();
        for i in 0..40u64 {
            let filter = VectorFilter {
                account_id: (i % 2 == 1).then_some(1),
                ..Default::default()
            };
            let t = std::time::Instant::now();
            let hits = s.search(&query(i), 50, filter).await.unwrap();
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            assert!(!hits.is_empty());
        }
        let rest = &times[5..];
        println!(
            "[timing] first five ms: {:?}; rest avg {:.1} ms, max {:.1} ms",
            times[..5].iter().map(|t| t.round()).collect::<Vec<_>>(),
            rest.iter().sum::<f64>() / rest.len() as f64,
            rest.iter().cloned().fold(0.0, f64::max)
        );
        println!("[stats] cache: {} bytes", s.session.size_bytes());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn upsert_then_search_returns_nearest_first() {
        let (_d, s) = store().await;
        let mut near = unit(0);
        near[1] = 0.5;
        s.upsert(vec![
            row(1, unit(0), 10),
            row(2, unit(1), 10),
            row(3, near, 10),
            row(4, unit(2), 10),
        ])
        .await
        .unwrap();
        let hits = s
            .search(&unit(0), 10, VectorFilter::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].0, 1);
        assert!(hits[0].1.abs() < 1e-5);
        assert_eq!(hits[1].0, 3);
        assert!(hits.windows(2).all(|w| w[0].1 <= w[1].1));
        assert_eq!(
            s.search(&unit(0), 2, VectorFilter::default())
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn upsert_same_chunk_id_replaces() {
        let (_d, s) = store().await;
        s.upsert(vec![row(7, unit(0), 10)]).await.unwrap();
        s.upsert(vec![row(7, unit(3), 10)]).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 1);
        let hits = s
            .search(&unit(3), 5, VectorFilter::default())
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].1.abs() < 1e-5);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn delete_removes_rows() {
        let (_d, s) = store().await;
        s.upsert((0..1200).map(|i| row(i, vec_for(i as u64), 10)).collect())
            .await
            .unwrap();
        let del: Vec<i64> = (0..1100).collect();
        s.delete(&del).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 100);
        s.delete(&[5000]).await.unwrap();
        s.delete(&[]).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 100);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn date_filter_is_from_inclusive_to_exclusive() {
        let (_d, s) = store().await;
        s.upsert(vec![
            row(1, unit(0), 100),
            row(2, unit(0), 200),
            row(3, unit(0), 300),
        ])
        .await
        .unwrap();
        let q = unit(0);
        let dates = |date_from, date_to| VectorFilter {
            date_from,
            date_to,
            ..Default::default()
        };
        assert_eq!(
            ids(s.search(&q, 10, dates(Some(200), Some(300))).await.unwrap()),
            vec![2]
        );
        let mut all = ids(s.search(&q, 10, dates(Some(100), None)).await.unwrap());
        all.sort();
        assert_eq!(all, vec![1, 2, 3]);
        assert_eq!(
            ids(s.search(&q, 10, dates(None, Some(200))).await.unwrap()),
            vec![1]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn account_filter_applies_before_the_limit() {
        let (_d, s) = store().await;
        let mut rows: Vec<VectorRow> = (0..50).map(|i| row(i, unit(0), 10)).collect();
        rows.push(VectorRow {
            account_id: 2,
            ..row(100, unit(1), 20)
        });
        s.upsert(rows).await.unwrap();
        let only = |account_id: i64, date_from: Option<i64>| VectorFilter {
            account_id: Some(account_id),
            date_from,
            date_to: None,
        };
        assert_eq!(
            ids(s.search(&unit(0), 5, only(2, None)).await.unwrap()),
            vec![100]
        );
        assert_eq!(s.search(&unit(0), 5, only(1, None)).await.unwrap().len(), 5);
        assert!(s
            .search(&unit(0), 5, only(2, Some(21)))
            .await
            .unwrap()
            .is_empty());
        assert!(s
            .search(&unit(0), 5, only(3, None))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reset_empties_the_table() {
        let (_d, s) = store().await;
        s.upsert(vec![row(1, unit(0), 1), row(2, unit(1), 1)])
            .await
            .unwrap();
        s.reset().await.unwrap();
        assert_eq!(s.count().await.unwrap(), 0);
        s.upsert(vec![row(3, unit(2), 1)]).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reopen_keeps_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v");
        {
            let s = LanceStore::open(&path, DIM).await.unwrap();
            s.upsert(vec![row(1, unit(0), 1), row(2, unit(1), 1)])
                .await
                .unwrap();
        }
        let s = LanceStore::open(&path, DIM).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 2);
        assert_eq!(
            ids(s
                .search(&unit(1), 1, VectorFilter::default())
                .await
                .unwrap()),
            vec![2]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reopen_with_other_dimension_recreates_the_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v");
        {
            let s = LanceStore::open(&path, DIM).await.unwrap();
            s.upsert(vec![row(1, unit(0), 1)]).await.unwrap();
        }
        let s = LanceStore::open(&path, 4).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 0);
        s.upsert(vec![row(1, vec![1.0, 0.0, 0.0, 0.0], 1)])
            .await
            .unwrap();
        assert_eq!(s.count().await.unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn maintain_keeps_results_and_bounds_versions() {
        let (d, mut s) = store().await;
        // The test writes 100 versions within seconds: prune them all, not only hour-old ones.
        s.retention = Duration::ZERO;
        for round in 0..100i64 {
            s.upsert(
                (0..10)
                    .map(|i| row(round * 10 + i, vec_for((round * 10 + i) as u64), 10))
                    .collect(),
            )
            .await
            .unwrap();
        }
        let q = vec_for(4242);
        let before = s.search(&q, 5, VectorFilter::default()).await.unwrap();
        s.maintain().await.unwrap();
        let after = s.search(&q, 5, VectorFilter::default()).await.unwrap();
        assert_eq!(ids(before), ids(after));
        assert_eq!(s.count().await.unwrap(), 1000);
        let versions = d
            .path()
            .join("vectors")
            .join("chunk_vectors.lance")
            .join("_versions");
        let n = std::fs::read_dir(&versions).unwrap().count();
        assert!(n < 20, "{n} entries in _versions");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn search_does_not_wait_for_maintenance_but_writes_and_reset_do() {
        let (_d, s) = store().await;
        s.upsert(vec![row(1, unit(0), 1)]).await.unwrap();
        // what a running `maintain` holds
        let gate = s.writes.lock().await;
        let hits = tokio::time::timeout(
            Duration::from_secs(5),
            s.search(&unit(0), 5, VectorFilter::default()),
        )
        .await
        .expect("search runs during maintenance")
        .unwrap();
        assert_eq!(ids(hits), vec![1]);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), s.count())
                .await
                .expect("count runs during maintenance")
                .unwrap(),
            1
        );
        for op in ["maintain", "reset", "upsert", "delete"] {
            let blocked = match op {
                "maintain" => tokio::time::timeout(Duration::from_millis(200), s.maintain()).await,
                "reset" => tokio::time::timeout(Duration::from_millis(200), s.reset()).await,
                "upsert" => {
                    tokio::time::timeout(
                        Duration::from_millis(200),
                        s.upsert(vec![row(2, unit(1), 1)]),
                    )
                    .await
                }
                _ => tokio::time::timeout(Duration::from_millis(200), s.delete(&[1])).await,
            };
            assert!(blocked.is_err(), "{op} waits for the running maintenance");
        }
        drop(gate);
        s.maintain().await.unwrap();
        assert_eq!(s.count().await.unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn maintain_builds_the_chunk_id_index_and_writes_stay_exact() {
        let (_d, s) = store().await;
        s.upsert((0..100).map(|i| row(i, vec_for(i as u64), 10)).collect())
            .await
            .unwrap();
        s.maintain().await.unwrap();
        let indices = s.table.read().await.list_indices().await.unwrap();
        let idx = indices
            .iter()
            .find(|i| i.name == CHUNK_ID_INDEX)
            .expect("chunk_id index after maintain");
        assert_eq!(idx.index_type, lancedb::index::IndexType::BTree);
        assert_eq!(idx.columns, vec!["chunk_id".to_string()]);
        // 50 updates of indexed rows, 50 new rows outside the index
        s.upsert(
            (50..150)
                .map(|i| row(i, unit((i % 8) as usize), 10))
                .collect(),
        )
        .await
        .unwrap();
        assert_eq!(s.count().await.unwrap(), 150);
        // a row not yet in the index, updated again
        s.upsert(vec![row(120, unit(3), 10)]).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 150);
        let del: Vec<i64> = (0..10).chain(140..150).collect();
        s.delete(&del).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 130);
        s.maintain().await.unwrap();
        assert_eq!(s.count().await.unwrap(), 130);
        let exact = || async {
            let mut exact: Vec<i64> = s
                .search(&unit(3), 200, VectorFilter::default())
                .await
                .unwrap()
                .into_iter()
                .filter(|h| h.1.abs() < 1e-5)
                .map(|h| h.0)
                .collect();
            exact.sort();
            exact
        };
        let first = exact().await;
        assert_eq!(
            first,
            vec![51, 59, 67, 75, 83, 91, 99, 107, 115, 120, 123, 131, 139]
        );
        let uuid_of = |v: &[lancedb::index::IndexConfig]| {
            v.iter()
                .find(|i| i.name == CHUNK_ID_INDEX)
                .and_then(|i| i.index_uuid.clone())
        };
        // Further maintains on a table that has the index keep it as one entry and keep the
        // results. The first one after writes lets `optimize` fold the writes into the index
        // (Lance gives the merged segment a new UUID); on a quiet table the index is then
        // left alone, not rebuilt.
        s.maintain().await.unwrap();
        let settled = uuid_of(&s.table.read().await.list_indices().await.unwrap());
        assert!(settled.is_some());
        s.maintain().await.unwrap();
        assert_eq!(s.count().await.unwrap(), 130);
        assert_eq!(exact().await, first);
        let table = s.table.read().await.clone();
        let indices = table.list_indices().await.unwrap();
        let named = indices.iter().filter(|i| i.name == CHUNK_ID_INDEX).count();
        assert_eq!(named, 1);
        let on_chunk_id = indices
            .iter()
            .filter(|i| i.columns.iter().any(|c| c == "chunk_id"))
            .count();
        assert_eq!(on_chunk_id, 1);
        assert_eq!(uuid_of(&indices), settled);
        let stats = table.index_stats(CHUNK_ID_INDEX).await.unwrap().unwrap();
        assert_eq!((stats.num_indexed_rows, stats.num_unindexed_rows), (130, 0));
    }

    /// Small writes between maintenance runs give every new fragment its own index segment;
    /// Lance only compacts fragments under the same segments, so without merging both pile up
    /// (seen on a real store: 702 fragments, 702 segments, 330 MB cache, 680 ms per search).
    #[tokio::test(flavor = "multi_thread")]
    async fn maintain_keeps_index_segments_and_fragments_few() {
        let (_d, mut s) = store().await;
        s.retention = Duration::ZERO;
        s.index_min_rows = 500;
        s.upsert((0..1000).map(|i| row(i, vec_for(i as u64), 10)).collect())
            .await
            .unwrap();
        s.maintain().await.unwrap();
        assert!(s.indexed.load(Ordering::Relaxed));
        for round in 0..(MAX_INDEX_SEGMENTS as i64 * 2 + 4) {
            let id = 10_000 + round;
            s.upsert(vec![row(id, unit((round % 8) as usize), 10)])
                .await
                .unwrap();
            s.maintain().await.unwrap();
        }
        let table = s.table.read().await.clone();
        for idx in table.list_indices().await.unwrap() {
            let st = table.index_stats(&idx.name).await.unwrap().unwrap();
            assert!(
                st.num_indices.unwrap_or(1) <= MAX_INDEX_SEGMENTS,
                "{}: {:?} segments",
                idx.name,
                st.num_indices
            );
            assert_eq!(st.num_unindexed_rows, 0, "{}", idx.name);
        }
        let frags = table.stats().await.unwrap().fragment_stats.num_fragments;
        assert!(
            frags <= MAX_INDEX_SEGMENTS as usize + 1,
            "{frags} fragments"
        );
        assert_eq!(
            s.count().await.unwrap(),
            1000 + MAX_INDEX_SEGMENTS as u64 * 2 + 4
        );
        // the newest row is found through the index
        let last = MAX_INDEX_SEGMENTS as i64 * 2 + 3;
        let hits = s
            .search(&unit((last % 8) as usize), 400, VectorFilter::default())
            .await
            .unwrap();
        assert!(hits.iter().any(|h| h.0 == 10_000 + last));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn search_on_empty_table_returns_nothing() {
        let (_d, s) = store().await;
        assert!(s
            .search(&unit(0), 5, VectorFilter::default())
            .await
            .unwrap()
            .is_empty());
        assert!(s
            .search(
                &unit(0),
                5,
                VectorFilter {
                    date_from: Some(1),
                    date_to: Some(2),
                    ..Default::default()
                }
            )
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn storage_errors_are_unavailable_and_data_errors_failed() {
        use lancedb::Error as E;
        let io = || std::io::Error::other("disk full");
        let storage = [
            E::CreateDir {
                path: "p".into(),
                source: io(),
            },
            E::Lance {
                source: lance_core::Error::io("No space left on device"),
            },
            E::Lance {
                source: lance_core::Error::not_found("data/x.lance"),
            },
            E::Lance {
                source: lance_core::Error::corrupt_file_named("x", "truncated"),
            },
            E::Lance {
                source: lance_core::Error::wrapped(Box::new(io())),
            },
            E::Lance {
                source: lance_core::Error::io_source(Box::new(io())),
            },
            E::TableNotFound {
                name: "t".into(),
                source: Box::new(io()),
            },
            E::External {
                source: Box::new(io()),
            },
        ];
        for e in storage {
            let shown = format!("{e:?}");
            assert!(
                matches!(map_err("upsert", e), VectorError::Unavailable(_)),
                "{shown}"
            );
        }
        let data = [
            E::InvalidInput {
                message: "bad".into(),
            },
            E::Schema {
                message: "bad".into(),
            },
            E::Lance {
                source: lance_core::Error::invalid_input("bad"),
            },
            E::Lance {
                source: lance_core::Error::schema("bad"),
            },
            E::Lance {
                source: lance_core::Error::schema_mismatch("bad"),
            },
        ];
        for e in data {
            let shown = format!("{e:?}");
            match map_err("upsert", e) {
                // the lance message never leaks
                VectorError::Failed(m) => assert!(!m.contains("bad"), "{m}"),
                other => panic!("{shown}: {other:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_dimension_is_an_error_not_a_panic() {
        let (_d, s) = store().await;
        assert!(s.upsert(vec![row(1, vec![1.0, 2.0], 1)]).await.is_err());
        assert!(s
            .search(&[1.0, 2.0], 5, VectorFilter::default())
            .await
            .is_err());
        assert_eq!(s.count().await.unwrap(), 0);
    }
}
