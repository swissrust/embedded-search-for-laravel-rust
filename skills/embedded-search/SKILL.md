---
name: embedded-search
description: Searches the models of a Laravel for Rust application with the embedded-search-for-laravel-rust engine, a typo-tolerant, relevance-ranked full-text search that runs inside the application and needs no search service. Use when the user asks for a search box, search-as-you-type, typo tolerance, fuzzy search, or better search results without running Meilisearch or Typesense; when setting up or debugging search with SEARCH_ENGINE=embedded; when a search finds nothing or fails after the search marks of a model changed; or when deploying an application that uses it.
---

# Embedded Search

`embedded` is an engine for Laravel's own search. Models, marks, and searches are written exactly as the framework's search guide (`search.md` in the installed docs) describes; nothing in application code names this package except the provider. This skill covers what is specific to the engine.

Reach for it when an application on **one server** needs text search that forgives typos and ranks by relevance. Don't:

- Several application servers, or search by meaning (`semantic()`, `hybrid()` fail here): use Meilisearch, Typesense, or Turbopuffer.
- Substring search (`bona` finding `carbonara`): only the framework's `database` engine does that.
- Tests that don't care about typos or ranking: leave them on `SEARCH_ENGINE=database` or `discard`.

## Setting up

```rust
// src/app.rs
providers.add(embedded_search::EmbeddedSearchServiceProvider);
```

```ini
# .env
SEARCH_ENGINE=embedded
```

Then `laravel search:import <Model>` for each searchable model that already has rows, and `/storage/search` in `.gitignore`.

## Searching

```rust
use laravel::model::model;
use laravel::search::Searchable;
use serde_json::json;

#[model(searchable)]
pub struct Recipe {
    pub id: i64,
    #[search(weight = 3)]          // a match here counts three times
    pub title: String,
    #[search(full_text)]           // same as #[search] on this engine: matched word by word
    pub body: String,
    #[search(prefix)]              // matched from its start as one piece: `BOOK-7` finds `BOOK-777`
    pub sku: String,
    #[search(filterable, sortable)]
    pub minutes: i64,
}
impl Searchable for Recipe {}

Recipe::search("carbonra").get().await?;   // typo: finds "Carbonara at home"
Recipe::search("zurcher").keys().await?;   // accents and case don't matter
Recipe::search("sourd").first().await?;    // the last word matches as a word start

Recipe::search("pasta")                    // blank terms ("") match everything: list by filter alone
    .filter(Recipe::minutes.le(30))
    .order_by(Recipe::minutes.asc())
    .paginate(15)
    .await?;

Recipe::search(terms).options(json!({ "typos": false, "prefix": false })).get().await?; // exact
Recipe::search("carbonara").raw().await?;
// { "hits": [{ "key": 1, "score": 14.035465240478516 }, ..], "total": 2, "microseconds": 1880 }
```

- Every word of the terms must match, in any text field. Typos allowed per word: none up to 3 letters, one from 4, two from 8.
- A trailing space ends the last word, so `"sourd "` no longer matches `Sourdough`. Don't trim the input of a search-as-you-type box.
- Filters: `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_in`, `is_not_in`, on `filterable` fields and the key. No `OR` across fields, no highlights, no facets.
- Without `limit` or `paginate`, a search returns at most 1000 results.
- `order_by` reads the field of every match. On large result sets, filter first.

## Mistakes to avoid

| Mistake | Instead |
| --- | --- |
| Changing a `#[search(..)]` mark or `EMBEDDED_SEARCH_LANGUAGE` and stopping there. Searches and writes of that model then fail with "was built for other `#[search]` marks" | `laravel search:delete-index Recipe`, then `laravel search:import Recipe`. Add both to the deploy notes of the change. Changing only a `weight` needs nothing |
| Bulk writes (`Recipe::query().filter(..).update()`, `insert`, `upsert`) and expecting them to be found | They skip model events. Pass the same query to `laravel::search::sync(..)`, as the search guide says, or import again |
| Promising substring, semantic, or multi-server search | See the list at the top |
| Putting `storage/search` on a network share or in a container's own file system | A local, writable disk that outlives a deploy (a volume). Otherwise run `search:import` after each deploy |
| Backing the index up or committing it | It holds nothing the database doesn't. `search:import` builds it again |

## When a search finds nothing

1. `laravel embedded-search:status` (or the MCP tool `embedded_search_indexes`) lists each index with its documents. No index or zero documents: run `search:import`.
2. Rows were written by a query that skips model events: sync or import.
3. `SEARCH_PREFIX` or `EMBEDDED_SEARCH_PATH` differs between the process that built the index and the one that searches.
4. The terms are a part of a word, or a short word with a typo (three letters allow none).

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `SEARCH_ENGINE` | | `embedded` selects this engine |
| `EMBEDDED_SEARCH_PATH` | `storage/search` | Directory of the indexes, relative to the application |
| `EMBEDDED_SEARCH_LANGUAGE` | unset | `english`, `german`, `french`, or another of the 18 in the README: also finds other forms of a word (`running` for `run`). One language for all indexes; changing it needs a rebuild |
| `EMBEDDED_SEARCH_TYPOS` | `true` | Typo tolerance for every search |
| `SEARCH_QUEUE` | `false` | A write takes a few dozen milliseconds. `true` moves it to the queue worker, which shares the index |

## Testing

To test what only this engine does, build a test application with `("SEARCH_ENGINE", "embedded")` and an `EMBEDDED_SEARCH_PATH` of its own in `with_envs`, such as a directory under `env!("CARGO_TARGET_TMPDIR")`. A model is found as soon as `create!` returns, so no waiting is needed. The README's "Configuration" section has the full example.

## Commands, code, and MCP tools

- `laravel embedded-search:status`: the indexes, their documents, segments, and size.
- `embedded_search::indexes().await?`: the same as `Vec<IndexStatus>` (`name`, `documents`, `segments`, `bytes`).
- MCP tool `embedded_search_indexes` (ability `search.read`): the same as `{ "indexes": [..] }`.
- The framework's `search:import`, `search:flush`, `search:index`, and `search:delete-index` work as with every engine.
