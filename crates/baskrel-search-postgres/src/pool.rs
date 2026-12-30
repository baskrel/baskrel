use std::sync::{Arc, Mutex};
use std::time::Duration;

use baskrel_search::{
    SearchQuery, SearchResult,
    catalogue::{CatalogueQuery, CatalogueResult},
};
use sqlx::{Connection, PgPool, Postgres, pool::PoolConnection};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};

use super::{DocumentQuery, Error, ExtensionConfig, Tx, catalogue, limits};

/// Dedicated search capacity shared across clones, independent of checkout.
#[derive(Clone)]
pub struct SearchPool {
    pool: PgPool,
    permits: Arc<Semaphore>,
    observed_cap: Arc<Mutex<usize>>,
    #[cfg(test)]
    pub(super) grouped: bool,
}

impl SearchPool {
    /// Wrap a dedicated pool once per host pool. Provision role connection,
    /// work memory and parallel query limits separately from checkout.
    pub fn new(pool: PgPool) -> Self {
        let capacity = pool.options().get_max_connections() as usize;
        Self {
            pool,
            #[cfg(test)]
            grouped: false,
            permits: Arc::new(Semaphore::new(capacity)),
            observed_cap: Arc::new(Mutex::new(capacity)),
        }
    }

    /// Local requests holding a permit, including connection acquisition.
    pub fn active(&self) -> usize {
        self.pool.options().get_max_connections() as usize - self.permits.available_permits()
    }

    pub(super) fn observe_cap(&self, cap: usize) {
        *self.observed_cap.lock().unwrap() = cap;
    }

    /// Search in a read-only transaction with a 300 ms end-to-end deadline.
    pub async fn documents(
        &self,
        query: &SearchQuery,
        extensions: &ExtensionConfig,
    ) -> Result<SearchResult, Error> {
        let deadline = Instant::now() + Duration::from_millis(300);
        let documents = DocumentQuery::new(query, extensions)?;
        self.managed(deadline, async |tx| {
            documents.execute(tx, Some((deadline, self))).await
        })
        .await
    }

    /// Search public products or variants by text and structured filters.
    pub async fn catalogue(
        &self,
        q: &CatalogueQuery,
        ext: &ExtensionConfig,
    ) -> Result<CatalogueResult, Error> {
        let deadline = Instant::now() + Duration::from_millis(300);
        q.validate()?;
        let schema = ext.validated_schema()?;
        self.managed(deadline, async |tx| {
            limits::with_admission(tx, Some((deadline, self)), schema, async |tx| {
                let summary = q.uses_summary();
                #[cfg(test)]
                let summary = summary && !self.grouped;
                catalogue::search(tx, q, ext, summary).await
            })
            .await
        })
        .await
    }

    async fn managed<T>(
        &self,
        deadline: Instant,
        work: impl AsyncFnOnce(&mut Tx<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let _permit = {
            let cap = self.observed_cap.lock().unwrap();
            if self.active() >= *cap {
                return Err(Error::Busy);
            }
            self.permits.try_acquire().map_err(|_| Error::Busy)?
        };
        timeout_at(deadline, async {
            let conn = self.pool.acquire().await.map_err(|error| match error {
                sqlx::Error::PoolTimedOut => Error::Timeout,
                other => Error::Database(other),
            })?;
            let mut guarded = SearchConnection { conn, clean: false };
            let mut tx = guarded
                .conn
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY")
                .await?;
            let result = work(&mut tx).await;
            if result.is_ok() {
                tx.commit().await?;
            } else {
                tx.rollback().await?;
            }
            guarded.clean = true;
            result
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
}

// Cancellation can leave a server transaction open even before BEGIN returns.
struct SearchConnection {
    conn: PoolConnection<Postgres>,
    clean: bool,
}

impl Drop for SearchConnection {
    fn drop(&mut self) {
        if !self.clean {
            self.conn.close_on_drop();
        }
    }
}
