use std::sync::Arc;
use std::time::Instant;

use laravel::search::{Document, Engine, Hits, Index, Ranking, Search};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::store::{Asked, Store};

/// How many results a search returns when it sets no limit, as the framework's engines do.
const DEFAULT_LIMIT: usize = 1000;

/// The search engine that runs inside the application. `SEARCH_ENGINE=embedded` selects it.
#[derive(Debug, Clone)]
pub struct Embedded {
    store: Arc<Store>,
    typos: bool,
}

/// What one index holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndexStatus {
    /// The index's name, with `SEARCH_PREFIX`.
    pub name: String,
    /// How many documents it holds.
    pub documents: u64,
    /// How many segments its files are in. Writes add segments, and the engine merges them.
    pub segments: usize,
    /// How many bytes it takes on disk.
    pub bytes: u64,
}

impl Embedded {
    pub(crate) fn new(store: Store, typos: bool) -> Self {
        Self {
            store: Arc::new(store),
            typos,
        }
    }

    /// What each index on disk holds, by name.
    ///
    /// # Errors
    ///
    /// Fails when an index can't be read.
    pub async fn indexes(&self) -> laravel::Result<Vec<IndexStatus>> {
        let stats = self.blocking(|store| store.stats()).await?;

        Ok(stats
            .into_iter()
            .map(|stat| IndexStatus {
                name: stat.name,
                documents: stat.documents,
                segments: stat.segments,
                bytes: stat.bytes,
            })
            .collect())
    }

    /// Runs work on the indexes off the async threads: reading and writing files blocks.
    async fn blocking<T, F>(&self, work: F) -> laravel::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T, String> + Send + 'static,
    {
        let store = self.store.clone();
        let done = tokio::task::spawn_blocking(move || work(&store))
            .await
            .map_err(|error| format!("The embedded search engine stopped: {error}"));

        match done {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(problem)) | Err(problem) => Err(std::io::Error::other(problem).into()),
        }
    }
}

impl Engine for Embedded {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> laravel::Result<()> {
        let shape = index.clone();
        let documents: Vec<_> = documents
            .iter()
            .map(|document| (document.key.clone(), document.fields.clone()))
            .collect();

        self.blocking(move |store| store.upsert(&shape, &documents))
            .await
    }

    async fn delete(&self, index: &Index, keys: &[Json]) -> laravel::Result<()> {
        let shape = index.clone();
        let keys = keys.to_vec();

        self.blocking(move |store| store.delete(&shape, &keys))
            .await
    }

    async fn search(&self, index: &Index, search: &Search) -> laravel::Result<Hits> {
        if !matches!(search.ranking, Ranking::Text) {
            return Err(std::io::Error::other(format!(
                "The embedded search engine matches text, and can't search `{}` by meaning yet. Search with \
                 `{}::search(..)`, or use an engine that holds embeddings for semantic and hybrid searches.",
                index.name, index.model
            ))
            .into());
        }

        let option = |name: &str, default: bool| {
            search
                .options
                .get(name)
                .and_then(Json::as_bool)
                .unwrap_or(default)
        };
        let asked = Asked {
            terms: search.terms.clone(),
            filters: search
                .filters
                .iter()
                .map(|filter| (filter.field.clone(), filter.operator, filter.value.clone()))
                .collect(),
            sort: search
                .sort
                .iter()
                .map(|sort| (sort.field.clone(), sort.descending))
                .collect(),
            offset: usize::try_from(search.offset).unwrap_or(usize::MAX),
            limit: search.limit.map_or(DEFAULT_LIMIT, |limit| {
                usize::try_from(limit).unwrap_or(usize::MAX)
            }),
            typos: option("typos", self.typos),
            prefix: option("prefix", true),
        };
        let shape = index.clone();
        let started = Instant::now();
        let found = self
            .blocking(move |store| store.search(&shape, &asked))
            .await?;

        let hits: Vec<Json> = found
            .keys
            .iter()
            .zip(&found.scores)
            .map(|(key, score)| json!({ "key": key, "score": score }))
            .collect();
        let raw = json!({
            "hits": hits,
            "total": found.total,
            "microseconds": u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
        });

        Ok(Hits::new(found.keys, found.total).raw(raw))
    }

    async fn flush(&self, index: &Index) -> laravel::Result<()> {
        let shape = index.clone();

        self.blocking(move |store| store.flush(&shape)).await
    }

    async fn sync_index(&self, index: &Index) -> laravel::Result<()> {
        let shape = index.clone();

        self.blocking(move |store| store.sync_index(&shape)).await
    }

    async fn delete_index(&self, name: &str) -> laravel::Result<bool> {
        let name = name.to_owned();

        self.blocking(move |store| store.delete_index(&name)).await
    }
}
