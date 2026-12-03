# Embedded Search for Laravel Rust

[![Tests](https://github.com/swissrust/embedded-search-for-laravel-rust/actions/workflows/tests.yml/badge.svg)](https://github.com/swissrust/embedded-search-for-laravel-rust/actions/workflows/tests.yml)
[![Crates.io](https://img.shields.io/crates/v/embedded-search-for-laravel-rust.svg)](https://crates.io/crates/embedded-search-for-laravel-rust)
[![License](https://img.shields.io/crates/l/embedded-search-for-laravel-rust.svg)](LICENSE.md)

A search engine inside your [Laravel for Rust](https://laravel.com/rust) application. It is an engine for the framework's own [search](https://github.com/laravel/rust-framework/blob/0.x/docs/search.md): typo-tolerant, ranked by relevance, and with nothing to install, run, or pay for next to your application.

A visitor types `carbonra` into the search box of your cookbook. The framework's `database` engine finds nothing, because SQL compares the letters as they are. A search service finds the recipe, but it is a server to run or a subscription to pay. This engine finds it, and it is one line in `.env`:

```ini
SEARCH_ENGINE=embedded
```

```rust
let recipes = Recipe::search("carbonra").get().await?;
// 1. "Carbonara at home"        the word is in the title, which has weight = 3
// 2. "Zürcher Geschnetzeltes"   the word is in the body: "served where others serve carbonara"

Recipe::search("zurcher").get().await?; // "Zürcher Geschnetzeltes", without the accent
Recipe::search("sourd").get().await?;   // "Sourdough bread", while the word is still typed
```

Your models, their `#[search]` marks, and your searches stay as they are. The index is a directory in `storage`, and it follows every `create!`, `update!`, and `delete`.

It is for an application on one server that searches text. With several application servers, or to search by meaning, use an engine that is a service: see [What it doesn't do](#what-it-doesnt-do).

- [Why](#why)
- [Installation](#installation)
- [What a search finds](#what-a-search-finds)
- [Filtering, ordering, and paginating](#filtering-ordering-and-paginating)
- [Options and scores](#options-and-scores)
- [Languages](#languages)
- [Keeping the index](#keeping-the-index): [deploying](#deploying), [when the marks change](#when-the-marks-change)
- [Speed](#speed)
- [Configuration](#configuration)
- [Commands and agents](#commands-and-agents)
- [What it doesn't do](#what-it-doesnt-do)
- [How it works](#how-it-works)

## Why

Laravel's search comes with two kinds of engines. The `database` engine needs nothing, but it matches text the way SQL does: no typos, and on SQLite no ranking. Meilisearch, Typesense, and Turbopuffer search well, but each is a service: a server to run or a subscription, a port, a key, and a network request for every search.

This engine is the third kind. It searches like a dedicated engine and needs as little as the `database` one:

| | `database` | `embedded` | Meilisearch, Typesense |
| --- | --- | --- | --- |
| Something to run next to the application | No | **No** | A server or a subscription |
| Finds `carbonra` when you mean `carbonara` | No | **Yes** | Yes |
| Ranks by relevance | PostgreSQL, MySQL, MariaDB | **Yes, on every database** | Yes |
| Finds a word while it is typed | With `prefix` fields | **Yes** | Yes |
| Finds `Zürich` for `zurich` | Depends on the database | **Yes** | Yes |
| A saved model is found | At once | **At once** | At once, or once the service has indexed it |
| A network request per search | No | **No** | Yes |
| Several application servers | Yes | No, one server | Yes |
| Search by meaning | Yes | Not yet | Yes |

What you get:

- **Nothing to operate.** No container, no port to firewall, no API key to rotate, no second thing to monitor, back up, or upgrade. The index is a directory.
- **Search people expect.** Typos, word starts, accents, and the forms of a word in 18 languages. The best match comes first, and a match in a field you gave more weight counts more.
- **The same on every database.** SQLite searches as well as PostgreSQL, because the database isn't asked.
- **Fast.** A search of 100,000 documents by relevance takes one to four milliseconds, measured [below](#speed). There is no request to another server in it.
- **Read your writes.** When `create!` or `update!` returns, the model is found. The web server, the queue worker, and the command line share one index and see each other's writes.
- **Your data stays with you.** Nothing leaves the server.
- **Small.** The index of those 100,000 documents takes 7.6 MiB. It holds what is needed to find a document, not the document.

This works because a Laravel for Rust application is one long-lived process that can hold an index open. An application that starts anew for every request can't, which is why this kind of engine is a service everywhere else.

## Installation

```sh
cargo add embedded-search-for-laravel-rust
```

Register the service provider in `src/app.rs`:

```rust
Application::configure().with_providers(|providers| {
    providers.add(embedded_search::EmbeddedSearchServiceProvider);
});
```

Select the engine in `.env`:

```ini
SEARCH_ENGINE=embedded
```

Make a model searchable as the [search guide](https://github.com/laravel/rust-framework/blob/0.x/docs/search.md#making-models-searchable) describes. Nothing about it is specific to this engine:

```rust
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable)]
pub struct Recipe {
    pub id: i64,
    #[search(weight = 3)]
    pub title: String,
    #[search(full_text)]
    pub body: String,
    #[search(filterable)]
    pub published: bool,
    #[search(filterable, sortable)]
    pub minutes: i64,
}

impl Searchable for Recipe {}
```

Fill the index with the rows you already have:

```sh
laravel search:import Recipe
```

From then on the index follows every `create!`, `update!`, and `delete`. Add `/storage/search` to `.gitignore`.

## What a search finds

```rust
let recipes = Recipe::search("carbonara cheese").get().await?;
```

Every word of the terms has to match, in any of the model's text fields. A word matches:

| | Terms | Finds |
| --- | --- | --- |
| As it is | `carbonara` | Carbonara |
| Whatever its case and accents | `zurcher` | Zürcher Geschnetzeltes |
| With a typo | `carbonra` | Carbonara |
| As the start of a word, for the word being typed | `sourd` | Sourdough bread |
| In another form, with a [language](#languages) | `shoe` | Running shoes |

How many typos a word may have depends on its length, because a typo in a short word makes another word: none up to three letters, one from four, two from eight. Two letters in the wrong order count as one typo.

The last word is taken as one that is still being typed unless a space follows it, so a search box finds results with every keystroke.

Results come best first. A word that matches exactly counts more than a start or a typo, a rarer word more than a common one, and a match in a field with `weight = 3` three times as much.

How the marks are read:

| Mark | |
| --- | --- |
| `#[search]`, `#[search(full_text)]` | Text that is matched word by word, as above. Both marks mean the same here |
| `#[search(prefix)]` | Text that is matched from its start, as one piece, such as a product number: `BOOK-7` finds `BOOK-777` |
| `#[search(weight = N)]` | Matches here count `N` times |
| `#[search(filterable)]`, `#[search(sortable)]` | A value a search may filter on or order by |

Where the `database` engine finds `#[search]` text anywhere inside a word (`bona` in `carbonara`), this engine matches whole words, their starts, and their typos, as dedicated engines do.

Blank terms match every document, which is how you list by filter alone.

## Filtering, ordering, and paginating

All of the framework's search methods work:

```rust
let quick = Recipe::search("pasta")
    .filter(Recipe::published.eq(true))
    .filter(Recipe::minutes.le(30))
    .order_by(Recipe::minutes.asc())
    .paginate(15)
    .await?;
```

- Filters take `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_in`, and `is_not_in`, on fields marked `filterable` and on the key.
- A field without a value is handled as in SQL: it passes `eq(None)`, and it is neither equal nor unequal to a value, so `ne(5)` leaves it out.
- Without an order, results come by relevance. With one, a field without a value counts as less than every value: first with `asc()`, last with `desc()`.

The examples below use four recipes: carbonara (25 minutes), Zürcher Geschnetzeltes (40), sourdough bread (1440), and pasta salad (15). Blank terms and a filter list by the filter alone:

```rust
let quick = Recipe::search("")
    .filter(Recipe::minutes.le(40))
    .order_by(Recipe::minutes.asc())
    .keys()
    .await?;
// [4, 1, 2]: the pasta salad (15), the carbonara (25), the Geschnetzeltes (40)
```

## Options and scores

A search can change how it matches:

```rust
use serde_json::json;

let exact = Recipe::search(terms)
    .options(json!({ "typos": false, "prefix": false }))
    .get()
    .await?;
```

| Option | Default | |
| --- | --- | --- |
| `typos` | `EMBEDDED_SEARCH_TYPOS` | Whether a word matches words a typo away |
| `prefix` | `true` | Whether the last word matches as the start of a word |

`raw()` returns what the engine found instead of the models, with each hit's score. With the same four recipes, the carbonara has the word in its title and the Geschnetzeltes in its body:

```rust
let found = Recipe::search("carbonara").raw().await?;
// {
//   "hits": [{ "key": 1, "score": 14.035465240478516 }, { "key": 2, "score": 4.613510608673096 }],
//   "total": 2,
//   "microseconds": 1880
// }
```

`microseconds` is how long the search took.

## Languages

Unset, words are matched as they are written, which works for any language. With a language, the other forms of a word are found too: `runs` and `running` for `run`, `Häuser` for `Haus`.

```ini
EMBEDDED_SEARCH_LANGUAGE=german
```

The languages are `arabic`, `danish`, `dutch`, `english`, `finnish`, `french`, `german`, `greek`, `hungarian`, `italian`, `norwegian`, `portuguese`, `romanian`, `russian`, `spanish`, `swedish`, `tamil`, and `turkish`. An application has one language for all its indexes. After changing it, [build the indexes again](#when-the-marks-change).

## Keeping the index

The index lives in `storage/search`, one directory per model. It holds nothing your database doesn't: `search:import` builds it again at any time, so it needs no backup.

Each write takes a few dozen milliseconds, because it is on disk before it returns. If that is too slow for a request that saves many models, let a queue worker do it:

```ini
SEARCH_QUEUE=true
```

The worker writes the same index, and the web server sees it at once.

### Deploying

- The directory has to **outlive a deploy**. With containers, mount a volume at `storage/search`, or set `EMBEDDED_SEARCH_PATH` to one. If it doesn't outlive it, run `laravel search:import` for each model after deploying.
- It has to be **writable** by the application, and on a **local disk**. Don't put it on a network share: the engine maps its files into memory.
- **One server.** Every process on the server shares the index. A second server would have its own, which only follows the writes that server makes. For several servers, use an engine that is a service.

### When the marks change

An index is built for the marks of its model. After you add, remove, or change a `#[search(..)]` mark, or change `EMBEDDED_SEARCH_LANGUAGE`, searches and writes fail with a message that says so, until you build the index again:

```sh
laravel search:delete-index Recipe
laravel search:import Recipe
```

Changing only a `weight` needs nothing.

## Speed

Measured in December 2026 on a laptop with an Apple M4 Pro, with 100,000 documents of about 60 words each, in a release build. Each search ran 200 times. The texts are drawn from only 40 different words, so every search matches tens of thousands of documents, which is harder than real text:

| | Median | 95th percentile |
| --- | --- | --- |
| Two words, the best 15 | 2.9 ms | 3.4 ms |
| Two words with typos, the best 15 | 2.0 ms | 2.2 ms |
| A word being typed, the best 15 | 0.9 ms | 1.0 ms |
| Two words, filtered, the best 15 | 3.5 ms | 3.8 ms |
| Two words, ordered by a field, the first 15 | 10.3 ms | 11.1 ms |

Importing the 100,000 documents took 10 seconds, the index takes 7.6 MiB, and one saved model was on disk and searchable after 76 ms.

Measure on your machine with `cargo test --release speed -- --ignored --nocapture` in this repository.

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `SEARCH_ENGINE` | | `embedded` selects this engine |
| `EMBEDDED_SEARCH_PATH` | `storage/search` | The directory of the indexes. A relative path starts at the application's directory |
| `EMBEDDED_SEARCH_LANGUAGE` | | The [language](#languages) of the text |
| `EMBEDDED_SEARCH_TYPOS` | `true` | Whether a word matches words a typo away |

The framework's own settings work as with every engine: `SEARCH_PREFIX` names the indexes, and `SEARCH_QUEUE` syncs from the queue.

In tests, keep `SEARCH_ENGINE=database` or `discard`, as the framework sets it. To test what only this engine does, such as typos, give the test application the engine and a directory of its own with `EMBEDDED_SEARCH_PATH`, so a test never writes the indexes you develop with:

```rust
use app::models::Recipe;
use laravel::model::create;
use laravel::testing::prelude::*;

fn on_the_embedded_engine() -> Application {
    app::testing::configure()
        .with_envs([
            ("SEARCH_ENGINE", "embedded"),
            ("EMBEDDED_SEARCH_PATH", concat!(env!("CARGO_TARGET_TMPDIR"), "/search")),
        ])
        .create()
}

#[laravel::test(app = on_the_embedded_engine)]
async fn a_typo_still_finds_the_recipe(_app: Application) -> laravel::Result<()> {
    let recipe = create!(Recipe {
        title: "Carbonara at home",
        body: "Pasta with eggs and cheese.",
        published: true,
        minutes: 25
    })
    .await?;

    assert_eq!(Recipe::search("carbonra").keys().await?, [recipe.id]);

    Ok(())
}
```

`CARGO_TARGET_TMPDIR` is set for integration tests, the files in `tests/`. Tests that share a directory share its indexes, so give each test application its own when they run side by side.

## Commands and agents

The framework's commands work with this engine: `search:import`, `search:flush`, `search:index`, and `search:delete-index`.

| | |
| --- | --- |
| `laravel embedded-search:status` | Lists the indexes: their documents, segments, and size on disk |
| `embedded_search::indexes().await` | The same, in code |
| `embedded_search_indexes` | The same, as a tool for AI agents through [MCP for Laravel Rust](https://crates.io/crates/mcp-for-laravel-rust) |

After `laravel search:import Recipe` with the four recipes, `laravel embedded-search:status` prints:

```text
┌─────────┬───────────┬──────────┬─────────┐
│ Index   ┆ Documents ┆ Segments ┆ Size    │
╞═════════╪═══════════╪══════════╪═════════╡
│ recipes ┆ 4         ┆ 1        ┆ 4.1 KiB │
└─────────┴───────────┴──────────┴─────────┘
```

The tool answers with the same numbers, the size in bytes:

```json
{ "indexes": [{ "name": "recipes", "documents": 4, "segments": 1, "bytes": 4195 }] }
```

Zero documents, or no index at all, after you made a model searchable means `search:import` hasn't run.

A caller with a token of its own (`MCP_TOKENS`) needs an ability for these tools: `search.read` for `embedded_search_indexes`. The owner of `MCP_TOKEN` and `mcp:serve` at the terminal may call them all.

The package ships an [agent skill](https://agentskills.io), which `laravel mcp:install` writes to `.agents/skills`.

## What it doesn't do

- **Search by meaning.** `semantic()` and `hybrid()` fail with a message that says so. The engine matches text.
- **Several servers.** See [Deploying](#deploying).
- **Highlights and facets.** A search returns keys and scores.
- **Native filters.** `options` takes `typos` and `prefix`, not a filter expression. An `OR` across fields isn't possible in one search.
- **Parts of words.** `bona` doesn't find `carbonara`.
- **Very large results in a chosen order.** A search with `order_by` reads the ordered field of every match, so it slows down with the number of matches, not with the size of the page.

## How it works

The engine is built on [Tantivy](https://github.com/quickwit-oss/tantivy), a search library in Rust in the tradition of Lucene. Each index is a Tantivy index in its own directory. Text is split into words, lowercased, stripped of accents, and, with a language, reduced to its stem. A search is ranked with BM25.

Tantivy allows an index one writer at a time. The engine takes the writer for each write and gives it back, so the processes of a server take turns, and one that finds it taken waits a moment. Before each search, a process looks at whether another one has written, and loads what is new.

## License

MIT. See [LICENSE.md](LICENSE.md).
