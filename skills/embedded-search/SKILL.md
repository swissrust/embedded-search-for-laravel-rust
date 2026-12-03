---
name: embedded-search
description: Searches the models of a Laravel for Rust application with the embedded-search-for-laravel-rust engine, which runs inside the application and needs no search service. Use when setting up or debugging search with SEARCH_ENGINE=embedded, when a search finds nothing or fails after a model's #[search] marks changed, or when deploying an application that uses it.
---

# Embedded Search

`embedded` is an engine for Laravel's own search. Models, marks, and searches are written exactly as the framework's search guide (`search.md` in the installed docs) describes. This skill covers only what is specific to the engine.

## Setting up

1. `providers.add(embedded_search::EmbeddedSearchServiceProvider);` in `src/app.rs`.
2. `SEARCH_ENGINE=embedded` in `.env`.
3. `laravel search:import <Model>` for each searchable model that already has rows.
4. `/storage/search` in `.gitignore`.

Leave the test environment on `SEARCH_ENGINE=database` or `discard`.

## What a search finds

- Every word of the terms must match, in any text field. A word matches as it is, with a typo (one from four letters, two from eight), without its accents, and, for the last word unless a space follows, as the start of a word.
- `#[search]` and `#[search(full_text)]` mean the same: matched word by word. `#[search(prefix)]` is matched from its start as one piece, for codes such as a SKU.
- It does not find parts of words: `bona` doesn't find `carbonara`. Don't promise substring search.
- `EMBEDDED_SEARCH_LANGUAGE=german` (or another of 18 languages) also finds the other forms of a word.
- `.options(json!({ "typos": false, "prefix": false }))` makes one search exact. `.raw()` returns keys with scores.
- `semantic()` and `hybrid()` aren't supported and fail.

## After changing a model's marks

After adding, removing, or changing a `#[search(..)]` mark, or changing `EMBEDDED_SEARCH_LANGUAGE`, searches and writes of that model fail until the index is built again:

```sh
laravel search:delete-index Recipe
laravel search:import Recipe
```

Do this whenever you change marks, and add both commands to the deploy notes of the change. Changing only a `weight` needs nothing.

## When a search finds nothing

1. `laravel embedded-search:status` lists the indexes and how many documents each holds. No index or zero documents: run `search:import`.
2. Rows written with a query that skips model events aren't synced. Sync them as the search guide says, or import again.
3. `SEARCH_PREFIX` differs between where the index was built and where it is searched.
4. The process searches another directory: check `EMBEDDED_SEARCH_PATH`.

## Deploying

- `storage/search` has to outlive a deploy (a volume with containers), be writable, and be on a local disk. Otherwise run `search:import` after each deploy.
- One server only. Every process on it shares the index; a second server would have its own.
- A write takes a few dozen milliseconds. For requests that save many models, set `SEARCH_QUEUE=true`.
