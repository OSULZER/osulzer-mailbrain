//! Vector store behind a trait; the real backend lives in its own crate.

use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq)]
pub struct VectorRow {
    pub chunk_id: i64,
    pub vector: Vec<f32>,
    /// Account of the message's first location (lowest location id). A message stored in several accounts is filed under that one only, until it is embedded again.
    pub account_id: i64,
    pub date: i64,
    /// The message's `from_addr`. Written but not read: the sender filter also matches `from_name` and runs in SQL.
    pub sender: String,
}

/// Row filter of a vector search, applied before the nearest neighbours are chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VectorFilter {
    /// Rows filed under this account (see `VectorRow::account_id`).
    pub account_id: Option<i64>,
    /// Inclusive.
    pub date_from: Option<i64>,
    /// Exclusive.
    pub date_to: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum VectorError {
    /// The store as a whole cannot be used (not opened, disk gone): nothing is charged to a mail.
    #[error("vector store unavailable: {0}")]
    Unavailable(String),
    #[error("vector store: {0}")]
    Failed(String),
}

#[async_trait]
pub trait VectorStore: Send + Sync + 'static {
    async fn upsert(&self, rows: Vec<VectorRow>) -> Result<(), VectorError>;
    async fn delete(&self, chunk_ids: &[i64]) -> Result<(), VectorError>;
    /// Nearest by cosine distance, ascending, among the rows `filter` admits.
    async fn search(
        &self,
        vector: &[f32],
        limit: usize,
        filter: VectorFilter,
    ) -> Result<Vec<(i64, f32)>, VectorError>;
    /// Drops all vectors (model change).
    async fn reset(&self) -> Result<(), VectorError>;
    /// Housekeeping: compaction, pruning of old versions, index build. Cheap to call often.
    async fn maintain(&self) -> Result<(), VectorError>;
    async fn count(&self) -> Result<u64, VectorError>;
}

#[cfg(any(test, feature = "testing"))]
pub use memory::{MemoryStore, StoreFailure};

#[cfg(any(test, feature = "testing"))]
mod memory {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use async_trait::async_trait;

    use super::{VectorError, VectorFilter, VectorRow, VectorStore};

    /// Which error every call returns while a failure is switched on.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub enum StoreFailure {
        Failed,
        Unavailable,
    }

    /// Exact cosine search over an in-memory map, for tests.
    #[derive(Default)]
    pub struct MemoryStore {
        rows: Mutex<BTreeMap<i64, VectorRow>>,
        failure: Mutex<Option<StoreFailure>>,
        resets: AtomicUsize,
        maintains: AtomicUsize,
    }

    impl MemoryStore {
        pub fn set_failure(&self, failure: Option<StoreFailure>) {
            *lock(&self.failure) = failure;
        }

        /// All rows, ordered by chunk id.
        pub fn rows(&self) -> Vec<VectorRow> {
            lock(&self.rows).values().cloned().collect()
        }

        pub fn resets(&self) -> usize {
            self.resets.load(Ordering::SeqCst)
        }

        pub fn maintains(&self) -> usize {
            self.maintains.load(Ordering::SeqCst)
        }

        fn check(&self) -> Result<(), VectorError> {
            match *lock(&self.failure) {
                None => Ok(()),
                Some(StoreFailure::Failed) => Err(VectorError::Failed("memory store".into())),
                Some(StoreFailure::Unavailable) => {
                    Err(VectorError::Unavailable("memory store".into()))
                }
            }
        }
    }

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[async_trait]
    impl VectorStore for MemoryStore {
        async fn upsert(&self, rows: Vec<VectorRow>) -> Result<(), VectorError> {
            self.check()?;
            let mut map = lock(&self.rows);
            for r in rows {
                map.insert(r.chunk_id, r);
            }
            Ok(())
        }

        async fn delete(&self, chunk_ids: &[i64]) -> Result<(), VectorError> {
            self.check()?;
            let mut map = lock(&self.rows);
            for id in chunk_ids {
                map.remove(id);
            }
            Ok(())
        }

        async fn search(
            &self,
            vector: &[f32],
            limit: usize,
            filter: VectorFilter,
        ) -> Result<Vec<(i64, f32)>, VectorError> {
            self.check()?;
            let mut hits: Vec<(i64, f32)> = lock(&self.rows)
                .values()
                .filter(|r| filter.account_id.is_none_or(|a| r.account_id == a))
                .filter(|r| filter.date_from.is_none_or(|f| r.date >= f))
                .filter(|r| filter.date_to.is_none_or(|t| r.date < t))
                .map(|r| (r.chunk_id, cosine_distance(vector, &r.vector)))
                .collect();
            hits.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
            hits.truncate(limit);
            Ok(hits)
        }

        async fn reset(&self) -> Result<(), VectorError> {
            self.check()?;
            lock(&self.rows).clear();
            self.resets.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn maintain(&self) -> Result<(), VectorError> {
            self.check()?;
            self.maintains.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn count(&self) -> Result<u64, VectorError> {
            self.check()?;
            Ok(lock(&self.rows).len() as u64)
        }
    }

    /// `1 - cos`; a zero vector counts as orthogonal.
    fn cosine_distance(a: &[f32], b: &[f32]) -> f32 {
        let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
        let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
        if na == 0.0 || nb == 0.0 {
            1.0
        } else {
            1.0 - dot / (na * nb)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(chunk_id: i64, vector: Vec<f32>, date: i64) -> VectorRow {
        VectorRow {
            chunk_id,
            vector,
            account_id: 1,
            date,
            sender: "eva@x.de".into(),
        }
    }

    #[tokio::test]
    async fn memory_store_orders_by_cosine_and_filters_by_date() {
        let s = MemoryStore::default();
        s.upsert(vec![
            row(1, vec![1.0, 0.0], 100),
            row(2, vec![0.0, 1.0], 200),
            row(3, vec![1.0, 1.0], 300),
        ])
        .await
        .unwrap();
        // upsert replaces by chunk id
        s.upsert(vec![row(2, vec![-1.0, 0.0], 200)]).await.unwrap();
        assert_eq!(s.count().await.unwrap(), 3);

        let all = VectorFilter::default();
        let hits = s.search(&[2.0, 0.0], 10, all).await.unwrap();
        let ids: Vec<i64> = hits.iter().map(|h| h.0).collect();
        assert_eq!(ids, vec![1, 3, 2]);
        assert!(hits[0].1.abs() < 1e-6);
        assert!((hits[1].1 - (1.0 - std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-5);
        assert!((hits[2].1 - 2.0).abs() < 1e-6);

        assert_eq!(s.search(&[1.0, 0.0], 1, all).await.unwrap().len(), 1);
        // from inclusive, to exclusive
        let ids = |h: Vec<(i64, f32)>| h.into_iter().map(|x| x.0).collect::<Vec<_>>();
        let dates = |date_from, date_to| VectorFilter {
            date_from,
            date_to,
            ..Default::default()
        };
        assert_eq!(
            ids(s
                .search(&[1.0, 0.0], 10, dates(Some(200), Some(300)))
                .await
                .unwrap()),
            vec![2]
        );
        assert_eq!(
            ids(s
                .search(&[1.0, 0.0], 10, dates(Some(100), None))
                .await
                .unwrap()),
            vec![1, 3, 2]
        );
        assert_eq!(
            ids(s
                .search(&[1.0, 0.0], 10, dates(None, Some(200)))
                .await
                .unwrap()),
            vec![1]
        );

        s.delete(&[1, 99]).await.unwrap();
        assert_eq!(
            s.rows().iter().map(|r| r.chunk_id).collect::<Vec<_>>(),
            vec![2, 3]
        );
        s.reset().await.unwrap();
        assert_eq!((s.count().await.unwrap(), s.resets()), (0, 1));
    }

    #[tokio::test]
    async fn memory_store_filters_by_account_before_the_limit() {
        let s = MemoryStore::default();
        let mut rows: Vec<VectorRow> = (0..10).map(|i| row(i, vec![1.0, 0.0], 100)).collect();
        rows.push(VectorRow {
            account_id: 2,
            ..row(50, vec![0.0, 1.0], 200)
        });
        s.upsert(rows).await.unwrap();
        let only = |a: i64| VectorFilter {
            account_id: Some(a),
            ..Default::default()
        };
        let ids = |h: Vec<(i64, f32)>| h.into_iter().map(|x| x.0).collect::<Vec<_>>();
        assert_eq!(
            ids(s.search(&[1.0, 0.0], 3, only(2)).await.unwrap()),
            vec![50]
        );
        assert_eq!(s.search(&[1.0, 0.0], 3, only(1)).await.unwrap().len(), 3);
        let late = VectorFilter {
            account_id: Some(2),
            date_from: Some(201),
            date_to: None,
        };
        assert!(s.search(&[1.0, 0.0], 3, late).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn memory_store_failure_switch() {
        let s = MemoryStore::default();
        s.set_failure(Some(StoreFailure::Unavailable));
        assert!(matches!(
            s.upsert(vec![]).await,
            Err(VectorError::Unavailable(_))
        ));
        s.set_failure(Some(StoreFailure::Failed));
        assert!(matches!(s.count().await, Err(VectorError::Failed(_))));
        s.set_failure(None);
        assert_eq!(s.count().await.unwrap(), 0);
    }
}
