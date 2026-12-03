//! A search engine inside your Laravel for Rust application.
//!
//! Laravel's [search](https://github.com/laravel/rust-framework/blob/0.x/docs/search.md) finds
//! models through an engine. This crate is one that needs no service: it keeps its indexes in a
//! directory and searches them in the application's own process, with typo tolerance, ranking
//! by relevance, and matches while a word is being typed.
//!
//! ```no_run
//! use laravel::Application;
//!
//! Application::configure().with_providers(|providers| {
//!     providers.add(embedded_search::EmbeddedSearchServiceProvider);
//! });
//! ```
//!
//! With `SEARCH_ENGINE=embedded`, every searchable model is searched by it:
//! `Post::search("carbonra")` finds the post about carbonara.

mod commands;
mod config;
mod engine;
mod provider;
mod store;
mod tools;

pub use config::EmbeddedSearchConfig;
pub use engine::{Embedded, IndexStatus};
pub use provider::{ENGINE, EmbeddedSearchServiceProvider};

/// What each index on disk holds, by name.
///
/// # Errors
///
/// Fails when an index can't be read, or when [`EmbeddedSearchServiceProvider`] isn't
/// registered.
pub async fn indexes() -> laravel::Result<Vec<IndexStatus>> {
    laravel::container::resolve::<Embedded>()
        .await?
        .indexes()
        .await
}
