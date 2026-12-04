# Changelog

## 0.3.0

- Needs Laravel for Rust 0.2 and MCP for Laravel Rust 2. An application on Laravel for Rust 0.1 stays on version 0.2 of this package. Nothing else changes: no code or configuration of an application needs to be touched for this package.

## 0.2.0

- The tools for agents need an ability from callers with a token of their own: `search.read` for `embedded_search_indexes`. Nothing changes for `MCP_TOKEN` and for `mcp:serve`.
- Needs MCP for Laravel Rust 1.2.

## 0.1.0

- The `embedded` engine for Laravel's search: `SEARCH_ENGINE=embedded` searches every searchable model inside the application, with indexes in `storage/search`.
- Words match with typos, as the start of a word while it is typed, and whatever their case and accents. Results are ranked by relevance, with the weights of the model's marks.
- Filters, orders, limits, and pagination work as with every engine.
- `EMBEDDED_SEARCH_LANGUAGE` also finds the other forms of a word, in 18 languages.
- The options `typos` and `prefix` change how one search matches, and `raw()` returns each hit's score.
- The processes of a server share one index: a write by the queue worker or the command line is found by the web server at once.
- `embedded-search:status`, `embedded_search::indexes()`, and the `embedded_search_indexes` tool for agents list the indexes.
