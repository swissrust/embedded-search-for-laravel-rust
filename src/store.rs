//! The indexes on disk: one directory each, written and searched with Tantivy.
//!
//! Everything here blocks, so the engine calls it from a blocking thread.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as Atomic};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use laravel::search::{Index as Shape, Kind, Operator, Text};
use serde_json::{Map, Value as Json, json};
use tantivy::collector::{Count, DocSetCollector, TopDocs};
use tantivy::columnar::{Column, StrColumn};
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, ExistsQuery, FuzzyTermQuery, Occur, Query, RangeQuery,
    TermQuery,
};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
    TextOptions, Value as _,
};
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RawTokenizer, SimpleTokenizer, Stemmer, TextAnalyzer,
    TokenStream as _,
};
use tantivy::{
    DocAddress, Index, IndexReader, IndexWriter, ReloadPolicy, SegmentReader, TantivyDocument,
    TantivyError, Term,
};

/// The field every document holds its key in, as text.
const KEY: &str = "_key";
/// The tokenizer of text that is matched word by word.
const WORDS: &str = "embedded_words";
/// The tokenizer of text that is matched from its start, as one piece.
const WHOLE: &str = "embedded_whole";
/// The file next to an index that says what it was built for.
const MARKS: &str = "marks.json";
/// How long a write waits for another process that is writing the same index.
const PATIENCE: Duration = Duration::from_secs(15);
/// The memory one write may use before it writes a segment, which is Tantivy's least.
const WRITER_MEMORY: usize = 15_000_000;

type Outcome<T> = Result<T, String>;

/// A search, as the store runs it.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub terms: String,
    pub filters: Vec<(String, Operator, Json)>,
    /// Each order's field, and whether the largest values come first.
    pub sort: Vec<(String, bool)>,
    pub offset: usize,
    pub limit: usize,
    /// Whether a word also matches words that are a typo away.
    pub typos: bool,
    /// Whether the last word also matches words that start with it.
    pub prefix: bool,
}

/// What a search found: the keys and their scores in order, and how many match in all.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Found {
    pub keys: Vec<Json>,
    pub scores: Vec<f32>,
    pub total: u64,
}

/// What an index holds, for `embedded-search:status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stat {
    pub name: String,
    pub documents: u64,
    pub segments: usize,
    pub bytes: u64,
}

/// The indexes under one directory.
pub(crate) struct Store {
    root: PathBuf,
    language: Option<Language>,
    open: Mutex<HashMap<String, Arc<Opened>>>,
}

struct Opened {
    index: Index,
    reader: IndexReader,
    /// Changes when the index is deleted and built again, by this process or another.
    generation: String,
    /// One write at a time: Tantivy allows an index a single writer.
    writing: Mutex<()>,
    /// The state of the index's `meta.json` when the reader last loaded it.
    loaded: Mutex<Option<(SystemTime, u64)>>,
    directory: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Store")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl Store {
    pub(crate) fn new(root: PathBuf, language: Option<Language>) -> Self {
        Self {
            root,
            language,
            open: Mutex::new(HashMap::new()),
        }
    }

    /// Adds the documents, each replacing the one with its key. Creates the index when it is
    /// missing.
    pub(crate) fn upsert(
        &self,
        shape: &Shape,
        documents: &[(Json, Map<String, Json>)],
    ) -> Outcome<()> {
        if documents.is_empty() {
            return Ok(());
        }
        let Some(opened) = self.opened(shape, true)? else {
            return Ok(());
        };
        let schema = opened.index.schema();
        let key = field(&schema, KEY)?;

        opened.write(|writer| {
            for (document_key, values) in documents {
                let key_text = key_text(document_key);
                writer.delete_term(Term::from_field_text(key, &key_text));
                writer.add_document(document(
                    shape,
                    &schema,
                    key,
                    document_key,
                    &key_text,
                    values,
                ))?;
            }
            Ok(())
        })
    }

    /// Removes the documents with these keys. A missing index isn't an error.
    pub(crate) fn delete(&self, shape: &Shape, keys: &[Json]) -> Outcome<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let Some(opened) = self.opened(shape, false)? else {
            return Ok(());
        };
        let key = field(&opened.index.schema(), KEY)?;

        opened.write(|writer| {
            for document_key in keys {
                writer.delete_term(Term::from_field_text(key, &key_text(document_key)));
            }
            Ok(())
        })
    }

    /// Removes every document and keeps the index.
    pub(crate) fn flush(&self, shape: &Shape) -> Outcome<()> {
        let Some(opened) = self.opened(shape, false)? else {
            return Ok(());
        };

        opened.write(|writer| writer.delete_all_documents().map(|_| ()))
    }

    /// Creates the index when it is missing.
    pub(crate) fn sync_index(&self, shape: &Shape) -> Outcome<()> {
        self.opened(shape, true).map(|_| ())
    }

    /// Deletes an index with all it holds, and says whether there was one.
    pub(crate) fn delete_index(&self, name: &str) -> Outcome<bool> {
        let directory = self.directory(name)?;
        self.open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(name);
        if !directory.is_dir() {
            return Ok(false);
        }
        std::fs::remove_dir_all(&directory)
            .map_err(|error| format!("The index `{name}` couldn't be deleted: {error}"))?;

        Ok(true)
    }

    /// The keys of the documents that match. An index that doesn't exist yet matches nothing.
    pub(crate) fn search(&self, shape: &Shape, asked: &Asked) -> Outcome<Found> {
        let Some(opened) = self.opened(shape, false)? else {
            return Ok(Found {
                keys: Vec::new(),
                scores: Vec::new(),
                total: 0,
            });
        };
        let schema = opened.index.schema();
        let query = self.query(shape, &opened.index, &schema, asked)?;
        let failed =
            |error: TantivyError| format!("The search of `{}` failed: {error}", shape.name);
        opened.catch_up().map_err(failed)?;
        let searcher = opened.reader.searcher();

        let (hits, total): (Vec<(f32, DocAddress)>, u64) = if asked.sort.is_empty() {
            let top = TopDocs::with_limit(asked.limit.max(1))
                .and_offset(asked.offset)
                .order_by_score();
            let (hits, total) = searcher.search(&query, &(top, Count)).map_err(failed)?;
            (hits, total as u64)
        } else {
            let matching = searcher.search(&query, &DocSetCollector).map_err(failed)?;
            let total = matching.len() as u64;
            let ordered = ordered(shape, searcher.segment_readers(), matching, &asked.sort)?;
            let hits = ordered
                .into_iter()
                .skip(asked.offset)
                .take(asked.limit)
                .map(|address| (0.0, address))
                .collect();
            (hits, total)
        };

        let key = field(&schema, KEY)?;
        let mut found = Found {
            keys: Vec::with_capacity(hits.len()),
            scores: Vec::with_capacity(hits.len()),
            total,
        };
        for (score, address) in hits.into_iter().take(asked.limit) {
            let stored: TantivyDocument = searcher.doc(address).map_err(failed)?;
            let Some(text) = stored.get_first(key).and_then(|value| value.as_str()) else {
                continue;
            };
            found.keys.push(match shape.key_kind {
                Kind::Integer => text
                    .parse::<i64>()
                    .map_or_else(|_| json!(text), |key| json!(key)),
                _ => json!(text),
            });
            found.scores.push(score);
        }

        Ok(found)
    }

    /// What each index under the directory holds.
    pub(crate) fn stats(&self) -> Outcome<Vec<Stat>> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Ok(Vec::new());
        };
        let mut stats = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.join("meta.json").is_file() {
                continue;
            }
            let index = Index::open_in_dir(&path).map_err(|error| error.to_string())?;
            let searcher = index
                .reader()
                .map_err(|error| error.to_string())?
                .searcher();
            let bytes = std::fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|file| file.metadata().ok())
                .filter(std::fs::Metadata::is_file)
                .map(|file| file.len())
                .sum();
            stats.push(Stat {
                name: entry.file_name().to_string_lossy().into_owned(),
                documents: searcher.num_docs(),
                segments: searcher.segment_readers().len(),
                bytes,
            });
        }
        stats.sort_by(|a, b| a.name.cmp(&b.name));

        Ok(stats)
    }

    /// An index's directory. Its name becomes a directory's, so it has to be a plain one.
    fn directory(&self, name: &str) -> Outcome<PathBuf> {
        let plain = (1..=128).contains(&name.len())
            && !name.starts_with('.')
            && name.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
            });
        if !plain {
            return Err(format!(
                "`{name}` can't name an index: a name holds letters, digits, `_`, `-`, and `.`."
            ));
        }

        Ok(self.root.join(name))
    }

    /// The open index, or `None` when there is none and none is to be created.
    fn opened(&self, shape: &Shape, create: bool) -> Outcome<Option<Arc<Opened>>> {
        let directory = self.directory(&shape.name)?;
        let fingerprint = fingerprint(shape, self.language);
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let marks = match read_marks(&directory) {
            Some(marks) => marks,
            None if !create => {
                open.remove(&shape.name);
                return Ok(None);
            }
            None => self.create(&directory, shape, &fingerprint)?,
        };
        if marks["fingerprint"] != json!(fingerprint) {
            return Err(format!(
                "The index `{name}` was built for other `#[search]` marks of `{model}`, or for another \
                 `EMBEDDED_SEARCH_LANGUAGE`. Build it again: `laravel search:delete-index {model}`, then \
                 `laravel search:import {model}`.",
                name = shape.name,
                model = shape.model
            ));
        }
        let generation = marks["generation"].as_str().unwrap_or_default();
        if let Some(opened) = open.get(&shape.name)
            && opened.generation == generation
        {
            return Ok(Some(opened.clone()));
        }

        let failed =
            |error: TantivyError| format!("The index `{}` couldn't be opened: {error}", shape.name);
        let index = Index::open_in_dir(&directory).map_err(failed)?;
        self.tokenize(&index);
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(failed)?;
        let opened = Arc::new(Opened {
            index,
            reader,
            generation: generation.to_owned(),
            writing: Mutex::new(()),
            loaded: Mutex::new(None),
            directory,
        });
        opened.remember();
        open.insert(shape.name.clone(), opened.clone());

        Ok(Some(opened))
    }

    fn create(&self, directory: &Path, shape: &Shape, fingerprint: &str) -> Outcome<Json> {
        let failed =
            |error: String| format!("The index `{}` couldn't be created: {error}", shape.name);
        std::fs::create_dir_all(directory).map_err(|error| failed(error.to_string()))?;
        if !directory.join("meta.json").is_file() {
            Index::create_in_dir(directory, schema(shape))
                .map_err(|error| failed(error.to_string()))?;
        }

        static CREATED: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let marks = json!({
            "fingerprint": fingerprint,
            "generation": format!("{now}-{}-{}", std::process::id(), CREATED.fetch_add(1, Atomic::Relaxed)),
        });
        std::fs::write(directory.join(MARKS), marks.to_string())
            .map_err(|error| failed(error.to_string()))?;

        Ok(marks)
    }

    fn tokenize(&self, index: &Index) {
        let words = TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter);
        let words = match self.language {
            Some(language) => words.filter(Stemmer::new(language)).build(),
            None => words.build(),
        };
        let whole = TextAnalyzer::builder(RawTokenizer::default())
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build();

        index.tokenizers().register(WORDS, words);
        index.tokenizers().register(WHOLE, whole);
    }

    fn query(
        &self,
        shape: &Shape,
        index: &Index,
        schema: &Schema,
        asked: &Asked,
    ) -> Outcome<Box<dyn Query>> {
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

        if asked.terms.trim().is_empty() {
            clauses.push((Occur::Must, Box::new(AllQuery)));
        } else {
            clauses.push((Occur::Must, text_query(shape, index, schema, asked)?));
        }
        for (name, operator, value) in &asked.filters {
            filter(shape, schema, name, *operator, value, &mut clauses)?;
        }

        Ok(Box::new(BooleanQuery::new(clauses)))
    }
}

impl Opened {
    /// Runs one write and makes it visible to this process's searches before it returns.
    fn write(&self, work: impl FnOnce(&mut IndexWriter) -> tantivy::Result<()>) -> Outcome<()> {
        let _one_at_a_time = self
            .writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let failed = |error: TantivyError| format!("The search index couldn't be written: {error}");

        // Another process, such as a queue worker, may be writing. It holds the lock only for
        // its own write, so waiting a moment is enough.
        let started = Instant::now();
        let mut writer: IndexWriter = loop {
            match self.index.writer_with_num_threads(1, WRITER_MEMORY) {
                Ok(writer) => break writer,
                Err(TantivyError::LockFailure(..)) if started.elapsed() < PATIENCE => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(failed(error)),
            }
        };

        work(&mut writer).map_err(failed)?;
        writer.commit().map_err(failed)?;
        writer.wait_merging_threads().map_err(failed)?;
        self.reader.reload().map_err(failed)?;
        self.remember();

        Ok(())
    }

    /// Loads what another process wrote since the last look. Every commit rewrites the
    /// index's `meta.json`, so one look at that file tells.
    fn catch_up(&self) -> tantivy::Result<()> {
        let now = self.meta();
        let mut loaded = self
            .loaded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *loaded != now {
            self.reader.reload()?;
            *loaded = now;
        }

        Ok(())
    }

    fn remember(&self) {
        *self
            .loaded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = self.meta();
    }

    fn meta(&self) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(self.directory.join("meta.json")).ok()?;

        Some((meta.modified().ok()?, meta.len()))
    }
}

/// What an index was built for. An index built for something else has to be built again.
fn fingerprint(shape: &Shape, language: Option<Language>) -> String {
    let fields: Vec<String> = shape
        .fields
        .iter()
        .map(|mark| {
            format!(
                "{}:{:?}:{:?}:{}",
                mark.name,
                mark.kind,
                mark.text,
                mark.filter || mark.sort
            )
        })
        .collect();

    format!(
        "1|{:?}|{}:{:?}|{}",
        language,
        shape.key,
        shape.key_kind,
        fields.join(",")
    )
}

fn read_marks(directory: &Path) -> Option<Json> {
    serde_json::from_slice(&std::fs::read(directory.join(MARKS)).ok()?).ok()
}

fn words_field(name: &str) -> String {
    format!("t__{name}")
}

fn whole_field(name: &str) -> String {
    format!("p__{name}")
}

fn value_field(name: &str) -> String {
    format!("f__{name}")
}

fn field(schema: &Schema, name: &str) -> Outcome<Field> {
    schema
        .get_field(name)
        .map_err(|_| format!("The search index has no field `{name}`."))
}

/// The fields of an index: its key, the words of each text field, and the value of each field
/// a search filters on or orders by.
fn schema(shape: &Shape) -> Schema {
    let mut schema = Schema::builder();
    schema.add_text_field(KEY, STRING | STORED);

    let text = |tokenizer: &str, record: IndexRecordOption| {
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(tokenizer)
                .set_index_option(record),
        )
    };
    let mut values: Vec<(&str, Kind)> = shape
        .fields
        .iter()
        .filter(|mark| mark.filter || mark.sort)
        .map(|mark| (mark.name, mark.kind))
        .collect();
    // A search may always filter on the key and order by it.
    if !values.iter().any(|(name, _)| *name == shape.key) {
        values.push((shape.key, shape.key_kind));
    }

    for mark in shape.fields {
        match mark.text {
            Some(Text::Prefix) => {
                schema.add_text_field(
                    &whole_field(mark.name),
                    text(WHOLE, IndexRecordOption::Basic),
                );
            }
            Some(_) => {
                schema.add_text_field(
                    &words_field(mark.name),
                    text(WORDS, IndexRecordOption::WithFreqs),
                );
            }
            None => {}
        }
    }
    for (name, kind) in values {
        let name = value_field(name);
        match kind {
            Kind::Integer | Kind::Timestamp | Kind::Date => {
                schema.add_i64_field(&name, INDEXED | FAST);
            }
            Kind::Float => {
                schema.add_f64_field(&name, INDEXED | FAST);
            }
            Kind::Bool => {
                schema.add_bool_field(&name, INDEXED | FAST);
            }
            Kind::Text | Kind::Id => {
                schema.add_text_field(&name, STRING | FAST);
            }
        }
    }

    schema.build()
}

fn document(
    shape: &Shape,
    schema: &Schema,
    key: Field,
    document_key: &Json,
    key_text: &str,
    values: &Map<String, Json>,
) -> TantivyDocument {
    let mut document = TantivyDocument::default();
    document.add_text(key, key_text);

    for mark in shape.fields {
        let value = values.get(mark.name).unwrap_or(&Json::Null);
        if let (Some(text), Json::String(value)) = (mark.text, value) {
            let name = match text {
                Text::Prefix => whole_field(mark.name),
                _ => words_field(mark.name),
            };
            if let Ok(field) = schema.get_field(&name) {
                document.add_text(field, value);
            }
        }
        if (mark.filter || mark.sort)
            && let Ok(field) = schema.get_field(&value_field(mark.name))
        {
            add_value(&mut document, field, mark.kind, value);
        }
    }
    if !shape
        .fields
        .iter()
        .any(|mark| mark.name == shape.key && (mark.filter || mark.sort))
        && let Ok(field) = schema.get_field(&value_field(shape.key))
    {
        add_value(&mut document, field, shape.key_kind, document_key);
    }

    document
}

fn add_value(document: &mut TantivyDocument, field: Field, kind: Kind, value: &Json) {
    match (kind, value) {
        (_, Json::Null) => {}
        (Kind::Integer | Kind::Timestamp | Kind::Date, value) => {
            if let Some(number) = integer(value) {
                document.add_i64(field, number);
            }
        }
        (Kind::Float, value) => {
            if let Some(number) = value.as_f64() {
                document.add_f64(field, number);
            }
        }
        (Kind::Bool, Json::Bool(value)) => document.add_bool(field, *value),
        (Kind::Text | Kind::Id, value) => document.add_text(field, key_text(value)),
        (Kind::Bool, _) => {}
    }
}

/// A JSON number as the index stores whole numbers. One past what fits is kept at the edge.
fn integer(value: &Json) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|_| i64::MAX))
        .or_else(|| value.as_str()?.parse().ok())
}

/// A key as text, which is how the index holds every key.
fn key_text(key: &Json) -> String {
    match key {
        Json::String(key) => key.clone(),
        other => other.to_string(),
    }
}

fn tokens(index: &Index, field: Field, text: &str) -> Outcome<Vec<String>> {
    let mut analyzer = index
        .tokenizer_for_field(field)
        .map_err(|error| error.to_string())?;
    let mut stream = analyzer.token_stream(text);
    let mut tokens = Vec::new();
    while stream.advance() {
        tokens.push(stream.token().text.clone());
    }

    Ok(tokens)
}

/// How many typos a word may have and still match: none in a short word, where a typo makes
/// another word, and up to two in a long one.
fn typos_in(word: &str) -> u8 {
    match word.chars().count() {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

/// The documents whose text matches the terms: every word in some field, as it is, with a
/// typo, or, for the word being typed, as the start of a word. A field marked `prefix` matches
/// when it starts with the terms as a whole.
fn text_query(
    shape: &Shape,
    index: &Index,
    schema: &Schema,
    asked: &Asked,
) -> Outcome<Box<dyn Query>> {
    let boosted = |query: Box<dyn Query>, boost: f32| -> Box<dyn Query> {
        Box::new(BoostQuery::new(query, boost))
    };
    let mut words_fields = Vec::new();
    let mut ways: Vec<(Occur, Box<dyn Query>)> = Vec::new();

    for mark in shape.fields {
        let weight = mark.weight.max(1) as f32;
        match mark.text {
            Some(Text::Prefix) => {
                let field = field(schema, &whole_field(mark.name))?;
                for whole in tokens(index, field, asked.terms.trim())? {
                    let starts =
                        FuzzyTermQuery::new_prefix(Term::from_field_text(field, &whole), 0, true);
                    ways.push((Occur::Should, boosted(Box::new(starts), 2.0 * weight)));
                }
            }
            Some(_) => words_fields.push((field(schema, &words_field(mark.name))?, weight)),
            None => {}
        }
    }
    if words_fields.is_empty() && ways.is_empty() {
        return Err(format!(
            "The index `{}` has no text to search: mark a `String` field of `{}` with `#[search]`.",
            shape.name, shape.model
        ));
    }

    if let Some((first, _)) = words_fields.first() {
        let words = tokens(index, *first, &asked.terms)?;
        let typing = !asked.terms.ends_with(char::is_whitespace);
        let mut every_word: Vec<(Occur, Box<dyn Query>)> = Vec::new();

        for (position, word) in words.iter().enumerate() {
            let is_last = position + 1 == words.len();
            let mut anywhere: Vec<(Occur, Box<dyn Query>)> = Vec::new();

            for (field, weight) in &words_fields {
                let term = Term::from_field_text(*field, word);
                let exact = TermQuery::new(term.clone(), IndexRecordOption::WithFreqs);
                anywhere.push((Occur::Should, boosted(Box::new(exact), 3.0 * weight)));
                if asked.prefix && is_last && typing {
                    let starts = FuzzyTermQuery::new_prefix(term.clone(), 0, true);
                    anywhere.push((Occur::Should, boosted(Box::new(starts), *weight)));
                }
                if asked.typos && typos_in(word) > 0 {
                    let close = FuzzyTermQuery::new(term, typos_in(word), true);
                    anywhere.push((Occur::Should, boosted(Box::new(close), 0.5 * weight)));
                }
            }
            every_word.push((Occur::Must, Box::new(BooleanQuery::new(anywhere))));
        }
        if !every_word.is_empty() {
            ways.push((Occur::Should, Box::new(BooleanQuery::new(every_word))));
        }
    }
    if ways.is_empty() {
        // The terms hold nothing a word is made of, such as `!!`: nothing matches.
        return Ok(Box::new(BooleanQuery::new(Vec::new())));
    }

    Ok(Box::new(BooleanQuery::new(ways)))
}

fn filter(
    shape: &Shape,
    schema: &Schema,
    name: &str,
    operator: Operator,
    value: &Json,
    clauses: &mut Vec<(Occur, Box<dyn Query>)>,
) -> Outcome<()> {
    let kind = kind_of(shape, name)?;
    let column = value_field(name);
    let field = field(schema, &column)?;
    let term = |value: &Json| term(field, kind, name, value);
    let exists = || -> Box<dyn Query> { Box::new(ExistsQuery::new(column.clone(), false)) };
    let equals = |value: &Json| -> Outcome<Box<dyn Query>> {
        Ok(Box::new(TermQuery::new(
            term(value)?,
            IndexRecordOption::Basic,
        )))
    };
    let range = |lower: Bound<Term>, upper: Bound<Term>| -> Box<dyn Query> {
        Box::new(RangeQuery::new(lower, upper))
    };

    match (operator, value) {
        (Operator::Eq, Json::Null) => clauses.push((Occur::MustNot, exists())),
        (Operator::Ne, Json::Null) => clauses.push((Occur::Must, exists())),
        (Operator::Eq, value) => clauses.push((Occur::Must, equals(value)?)),
        // As in SQL, a field without a value is neither equal nor unequal to one.
        (Operator::Ne, value) => {
            clauses.push((Occur::Must, exists()));
            clauses.push((Occur::MustNot, equals(value)?));
        }
        (Operator::Lt, value) => clauses.push((
            Occur::Must,
            range(Bound::Unbounded, Bound::Excluded(term(value)?)),
        )),
        (Operator::Le, value) => clauses.push((
            Occur::Must,
            range(Bound::Unbounded, Bound::Included(term(value)?)),
        )),
        (Operator::Gt, value) => clauses.push((
            Occur::Must,
            range(Bound::Excluded(term(value)?), Bound::Unbounded),
        )),
        (Operator::Ge, value) => clauses.push((
            Occur::Must,
            range(Bound::Included(term(value)?), Bound::Unbounded),
        )),
        (Operator::In, Json::Array(values)) => {
            let mut any: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for value in values.iter().filter(|value| !value.is_null()) {
                any.push((Occur::Should, equals(value)?));
            }
            clauses.push((Occur::Must, Box::new(BooleanQuery::new(any))));
        }
        (Operator::NotIn, Json::Array(values)) => {
            clauses.push((Occur::Must, exists()));
            for value in values.iter().filter(|value| !value.is_null()) {
                clauses.push((Occur::MustNot, equals(value)?));
            }
        }
        (operator, _) => {
            return Err(format!(
                "The embedded search engine can't filter `{name}` with {operator:?} and this value."
            ));
        }
    }

    Ok(())
}

fn kind_of(shape: &Shape, name: &str) -> Outcome<Kind> {
    match shape.field(name) {
        Some(mark) => Ok(mark.kind),
        None if name == shape.key => Ok(shape.key_kind),
        None => Err(format!(
            "The index `{}` has no field `{name}` to filter on or order by.",
            shape.name
        )),
    }
}

fn term(field: Field, kind: Kind, name: &str, value: &Json) -> Outcome<Term> {
    let unfit = || format!("The value {value} doesn't fit the field `{name}`.");

    Ok(match kind {
        Kind::Integer | Kind::Timestamp | Kind::Date => {
            Term::from_field_i64(field, integer(value).ok_or_else(unfit)?)
        }
        Kind::Float => Term::from_field_f64(field, value.as_f64().ok_or_else(unfit)?),
        Kind::Bool => Term::from_field_bool(field, value.as_bool().ok_or_else(unfit)?),
        Kind::Text | Kind::Id => Term::from_field_text(field, &key_text(value)),
    })
}

/// A value a search orders by. A field without a value comes before every value.
#[derive(Debug, Clone, PartialEq)]
enum Sorted {
    Nothing,
    Bool(bool),
    Integer(i64),
    Float(f64),
    Text(String),
}

impl Sorted {
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a.cmp(b),
            (Self::Integer(a), Self::Integer(b)) => a.cmp(b),
            (Self::Float(a), Self::Float(b)) => a.total_cmp(b),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Nothing, Self::Nothing) => Ordering::Equal,
            (Self::Nothing, _) => Ordering::Less,
            (_, Self::Nothing) => Ordering::Greater,
            _ => Ordering::Equal,
        }
    }
}

enum Values {
    Bool(Column<bool>),
    Integer(Column<i64>),
    Float(Column<f64>),
    Text(Option<StrColumn>),
}

impl Values {
    fn of(segment: &SegmentReader, name: &str, kind: Kind) -> tantivy::Result<Self> {
        let fast = segment.fast_fields();
        let column = value_field(name);

        Ok(match kind {
            Kind::Integer | Kind::Timestamp | Kind::Date => Self::Integer(fast.i64(&column)?),
            Kind::Float => Self::Float(fast.f64(&column)?),
            Kind::Bool => Self::Bool(fast.bool(&column)?),
            Kind::Text | Kind::Id => Self::Text(fast.str(&column)?),
        })
    }

    fn at(&self, document: u32) -> Sorted {
        match self {
            Self::Bool(column) => column.first(document).map_or(Sorted::Nothing, Sorted::Bool),
            Self::Integer(column) => column
                .first(document)
                .map_or(Sorted::Nothing, Sorted::Integer),
            Self::Float(column) => column
                .first(document)
                .map_or(Sorted::Nothing, Sorted::Float),
            Self::Text(Some(column)) => column
                .term_ords(document)
                .next()
                .and_then(|ordinal| {
                    let mut text = String::new();
                    column.ord_to_str(ordinal, &mut text).ok()?.then_some(text)
                })
                .map_or(Sorted::Nothing, Sorted::Text),
            Self::Text(None) => Sorted::Nothing,
        }
    }
}

/// The matching documents in the order the search asks for.
fn ordered(
    shape: &Shape,
    segments: &[SegmentReader],
    matching: impl IntoIterator<Item = DocAddress>,
    sort: &[(String, bool)],
) -> Outcome<Vec<DocAddress>> {
    let mut columns: Vec<Vec<Values>> = Vec::with_capacity(segments.len());
    for segment in segments {
        let mut of_segment = Vec::with_capacity(sort.len());
        for (name, _) in sort {
            let kind = kind_of(shape, name)?;
            of_segment.push(Values::of(segment, name, kind).map_err(|error| error.to_string())?);
        }
        columns.push(of_segment);
    }

    let mut rows: Vec<(Vec<Sorted>, DocAddress)> = matching
        .into_iter()
        .map(|address| {
            let values = columns[address.segment_ord as usize]
                .iter()
                .map(|column| column.at(address.doc_id))
                .collect();
            (values, address)
        })
        .collect();
    rows.sort_by(|(a, a_address), (b, b_address)| {
        sort.iter()
            .zip(a.iter().zip(b))
            .map(|((_, descending), (a, b))| {
                let order = a.compare(b);
                if *descending { order.reverse() } else { order }
            })
            .find(|order| order.is_ne())
            .unwrap_or_else(|| a_address.cmp(b_address))
    });

    Ok(rows.into_iter().map(|(_, address)| address).collect())
}

#[cfg(test)]
mod tests {
    use laravel::search::{Field as Mark, Index as Shape, Kind, Operator, Text};
    use serde_json::{Map, Value as Json, json};
    use tantivy::tokenizer::Language;

    use super::{Asked, Store};

    const FIELDS: &[Mark] = &[
        Mark {
            name: "title",
            kind: Kind::Text,
            optional: false,
            text: Some(Text::Contains),
            weight: 3,
            filter: false,
            sort: true,
        },
        Mark {
            name: "body",
            kind: Kind::Text,
            optional: true,
            text: Some(Text::FullText),
            weight: 1,
            filter: false,
            sort: false,
        },
        Mark {
            name: "sku",
            kind: Kind::Text,
            optional: false,
            text: Some(Text::Prefix),
            weight: 1,
            filter: true,
            sort: false,
        },
        Mark {
            name: "published",
            kind: Kind::Bool,
            optional: false,
            text: None,
            weight: 1,
            filter: true,
            sort: false,
        },
        Mark {
            name: "price",
            kind: Kind::Float,
            optional: true,
            text: None,
            weight: 1,
            filter: true,
            sort: true,
        },
        Mark {
            name: "stock",
            kind: Kind::Integer,
            optional: true,
            text: None,
            weight: 1,
            filter: true,
            sort: true,
        },
    ];

    fn shape(name: &str) -> Shape {
        Shape {
            name: name.to_owned(),
            model: "Product",
            key: "id",
            key_kind: Kind::Integer,
            fields: FIELDS,
            dimensions: None,
        }
    }

    fn store(name: &str, language: Option<Language>) -> Store {
        let root =
            std::env::temp_dir().join(format!("embedded-search-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        Store::new(root, language)
    }

    fn product(
        id: i64,
        title: &str,
        body: &str,
        sku: &str,
        published: bool,
        price: Json,
        stock: Json,
    ) -> (Json, Map<String, Json>) {
        let fields = json!({ "title": title, "body": body, "sku": sku, "published": published, "price": price, "stock": stock });

        (json!(id), fields.as_object().expect("an object").clone())
    }

    fn catalog() -> Vec<(Json, Map<String, Json>)> {
        vec![
            product(
                1,
                "Carbonara at home",
                "Pasta with eggs, cheese, and pepper.",
                "FOOD-001",
                true,
                json!(12.5),
                json!(3),
            ),
            product(
                2,
                "Zürich city guide",
                "Where to eat carbonara in town.",
                "BOOK-777",
                true,
                json!(29.0),
                json!(0),
            ),
            product(
                3,
                "Rust in action",
                "Systems programming, explained.",
                "BOOK-100",
                false,
                json!(45.0),
                Json::Null,
            ),
            product(
                4,
                "Running shoes",
                "Light shoes for long runs.",
                "SHOE-042",
                true,
                Json::Null,
                json!(12),
            ),
        ]
    }

    fn asking(terms: &str) -> Asked {
        Asked {
            terms: terms.to_owned(),
            filters: Vec::new(),
            sort: Vec::new(),
            offset: 0,
            limit: 1000,
            typos: true,
            prefix: true,
        }
    }

    fn keys(store: &Store, shape: &Shape, asked: &Asked) -> Vec<i64> {
        store
            .search(shape, asked)
            .expect("a search")
            .keys
            .iter()
            .map(|key| key.as_i64().expect("a number"))
            .collect()
    }

    #[test]
    fn words_are_found_with_typos_as_they_are_typed_and_without_their_accents() {
        let (store, shape) = (store("words", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");

        assert_eq!(
            keys(&store, &shape, &asking("carbonara")),
            [1, 2],
            "the title counts more than the body"
        );
        assert_eq!(keys(&store, &shape, &asking("carbonra")), [1, 2], "a typo");
        assert_eq!(
            keys(&store, &shape, &asking("zurich")),
            [2],
            "without the accent"
        );
        assert_eq!(keys(&store, &shape, &asking("ZÜRICH")), [2]);
        assert_eq!(
            keys(&store, &shape, &asking("progr")),
            [3],
            "a word that is being typed"
        );
        assert_eq!(
            keys(&store, &shape, &asking("shoes long")),
            [4],
            "every word"
        );
        assert_eq!(
            keys(&store, &shape, &asking("shoes carbonara")),
            [] as [i64; 0]
        );
        assert_eq!(keys(&store, &shape, &asking("!!")), [] as [i64; 0]);
        assert_eq!(
            keys(&store, &shape, &asking("")).len(),
            4,
            "blank terms match everything"
        );
    }

    #[test]
    fn typos_and_typing_can_be_turned_off() {
        let (store, shape) = (store("exact", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");

        let exact = |terms: &str| Asked {
            typos: false,
            prefix: false,
            ..asking(terms)
        };

        assert_eq!(keys(&store, &shape, &exact("carbonra")), [] as [i64; 0]);
        assert_eq!(keys(&store, &shape, &exact("progr")), [] as [i64; 0]);
        assert_eq!(keys(&store, &shape, &exact("programming")), [3]);
        assert_eq!(
            keys(&store, &shape, &asking("rust ")),
            [3],
            "a finished word isn't a start"
        );
    }

    #[test]
    fn a_prefix_field_matches_from_its_start() {
        let (store, shape) = (store("prefix", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");

        assert_eq!(keys(&store, &shape, &asking("book-")), [2, 3]);
        assert_eq!(keys(&store, &shape, &asking("BOOK-7")), [2]);
        assert_eq!(
            keys(&store, &shape, &asking("777")),
            [] as [i64; 0],
            "not from the middle"
        );
    }

    #[test]
    fn a_language_finds_the_forms_of_a_word() {
        let (store, shape) = (
            store("language", Some(Language::English)),
            shape("products"),
        );
        store.upsert(&shape, &catalog()).expect("written");

        assert_eq!(
            keys(
                &store,
                &shape,
                &Asked {
                    typos: false,
                    prefix: false,
                    ..asking("run")
                }
            ),
            [4]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &Asked {
                    typos: false,
                    prefix: false,
                    ..asking("shoe")
                }
            ),
            [4]
        );
    }

    #[test]
    fn searches_filter() {
        let (store, shape) = (store("filters", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");
        let filtered = |field: &str, operator: Operator, value: Json| Asked {
            filters: vec![(field.to_owned(), operator, value)],
            sort: vec![("id".to_owned(), false)],
            ..asking("")
        };

        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("published", Operator::Eq, json!(true))
            ),
            [1, 2, 4]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("published", Operator::Ne, json!(true))
            ),
            [3]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("price", Operator::Gt, json!(12.5))
            ),
            [2, 3]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("price", Operator::Ge, json!(12.5))
            ),
            [1, 2, 3]
        );
        assert_eq!(
            keys(&store, &shape, &filtered("price", Operator::Lt, json!(29))),
            [1]
        );
        assert_eq!(
            keys(&store, &shape, &filtered("price", Operator::Eq, Json::Null)),
            [4]
        );
        assert_eq!(
            keys(&store, &shape, &filtered("price", Operator::Ne, Json::Null)),
            [1, 2, 3]
        );
        assert_eq!(
            keys(&store, &shape, &filtered("stock", Operator::Le, json!(3))),
            [1, 2]
        );
        assert_eq!(
            keys(&store, &shape, &filtered("stock", Operator::Ne, json!(0))),
            [1, 4],
            "nothing isn't unequal"
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("stock", Operator::In, json!([0, 12]))
            ),
            [2, 4]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("stock", Operator::NotIn, json!([0, 12]))
            ),
            [1]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("sku", Operator::Eq, json!("BOOK-100"))
            ),
            [3]
        );
        assert_eq!(
            keys(
                &store,
                &shape,
                &filtered("id", Operator::In, json!([2, 3, 9]))
            ),
            [2, 3]
        );
        assert_eq!(
            keys(&store, &shape, &filtered("id", Operator::Gt, json!(3))),
            [4]
        );

        let both = Asked {
            filters: vec![
                ("published".to_owned(), Operator::Eq, json!(true)),
                ("stock".to_owned(), Operator::Gt, json!(0)),
            ],
            ..asking("carbonara")
        };
        assert_eq!(
            keys(&store, &shape, &both),
            [1],
            "filters narrow a text search"
        );

        assert!(
            store
                .search(&shape, &filtered("body", Operator::Eq, json!("x")))
                .is_err(),
            "not filterable"
        );
        assert!(
            store
                .search(&shape, &filtered("stock", Operator::Eq, json!("many")))
                .is_err()
        );
    }

    #[test]
    fn searches_order_and_page() {
        let (store, shape) = (store("orders", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");
        let by = |sort: &[(&str, bool)]| Asked {
            sort: sort
                .iter()
                .map(|(field, descending)| ((*field).to_owned(), *descending))
                .collect(),
            ..asking("")
        };

        assert_eq!(
            keys(&store, &shape, &by(&[("price", false)])),
            [4, 1, 2, 3],
            "nothing comes first"
        );
        assert_eq!(keys(&store, &shape, &by(&[("price", true)])), [3, 2, 1, 4]);
        assert_eq!(keys(&store, &shape, &by(&[("title", false)])), [1, 4, 3, 2]);
        assert_eq!(keys(&store, &shape, &by(&[("id", true)])), [4, 3, 2, 1]);

        let page = Asked {
            offset: 1,
            limit: 2,
            ..by(&[("id", false)])
        };
        let found = store.search(&shape, &page).expect("a search");
        assert_eq!(found.keys, [json!(2), json!(3)]);
        assert_eq!(found.total, 4);

        let ranked = Asked {
            offset: 1,
            limit: 1,
            ..asking("carbonara")
        };
        let found = store.search(&shape, &ranked).expect("a search");
        assert_eq!(found.keys, [json!(2)]);
        assert_eq!(found.total, 2);
        assert!(found.scores[0] > 0.0);
    }

    #[test]
    fn documents_are_replaced_deleted_and_flushed() {
        let (store, shape) = (store("writes", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");

        store
            .upsert(
                &shape,
                &[product(
                    1,
                    "Lasagne at home",
                    "Layers.",
                    "FOOD-001",
                    true,
                    json!(14),
                    json!(1),
                )],
            )
            .expect("written");
        assert_eq!(keys(&store, &shape, &asking("carbonara")), [2]);
        assert_eq!(keys(&store, &shape, &asking("lasagne")), [1]);
        assert_eq!(
            store.search(&shape, &asking("")).expect("a search").total,
            4
        );

        store
            .delete(&shape, &[json!(2), json!(99)])
            .expect("deleted");
        assert_eq!(keys(&store, &shape, &asking("zurich")), [] as [i64; 0]);
        assert_eq!(store.stats().expect("stats")[0].documents, 3);

        store.flush(&shape).expect("flushed");
        assert_eq!(
            store.search(&shape, &asking("")).expect("a search").total,
            0
        );
        assert_eq!(store.stats().expect("stats").len(), 1, "the index stays");
    }

    #[test]
    fn an_index_that_isnt_there_finds_nothing_and_is_created_by_a_write() {
        let (store, shape) = (store("missing", None), shape("products"));

        assert_eq!(
            store
                .search(&shape, &asking("anything"))
                .expect("a search")
                .total,
            0
        );
        store
            .delete(&shape, &[json!(1)])
            .expect("nothing to delete");
        store.flush(&shape).expect("nothing to flush");
        assert_eq!(store.delete_index("products"), Ok(false));
        assert!(store.stats().expect("stats").is_empty());

        store.sync_index(&shape).expect("created");
        assert_eq!(store.stats().expect("stats")[0].documents, 0);
        assert_eq!(store.delete_index("products"), Ok(true));
        assert_eq!(
            store.search(&shape, &asking("")).expect("a search").total,
            0
        );

        store.upsert(&shape, &catalog()).expect("written");
        assert_eq!(keys(&store, &shape, &asking("rust")), [3]);
    }

    #[test]
    fn an_index_built_for_other_marks_asks_to_be_built_again() {
        let (store, shape) = (store("marks", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");

        const FEWER: &[Mark] = &[Mark {
            name: "title",
            kind: Kind::Text,
            optional: false,
            text: Some(Text::Contains),
            weight: 1,
            filter: false,
            sort: false,
        }];
        let changed = Shape {
            fields: FEWER,
            ..shape.clone()
        };
        let problem = store
            .search(&changed, &asking("rust"))
            .expect_err("other marks");

        assert!(
            problem.contains("laravel search:delete-index Product"),
            "{problem}"
        );
        assert!(store.upsert(&changed, &catalog()).is_err());
        assert_eq!(
            keys(&store, &shape, &asking("rust")),
            [3],
            "the index still works for the marks it was built for"
        );
    }

    #[test]
    fn a_name_cant_leave_the_directory() {
        let store = store("names", None);

        for name in ["../elsewhere", "a/b", ".hidden", "", "..", "a b"] {
            assert!(store.delete_index(name).is_err(), "{name}");
            assert!(
                store
                    .sync_index(&Shape {
                        name: name.to_owned(),
                        ..shape("x")
                    })
                    .is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn another_process_that_rebuilds_an_index_is_noticed() {
        let (store, shape) = (store("rebuilt", None), shape("products"));
        store.upsert(&shape, &catalog()).expect("written");
        assert_eq!(keys(&store, &shape, &asking("rust")), [3]);

        // What `search:delete-index` and `search:import` do from the command line.
        let other = Store::new(store.root.clone(), None);
        assert_eq!(other.delete_index("products"), Ok(true));
        other
            .upsert(
                &shape,
                &[product(
                    9,
                    "Rust for the web",
                    "",
                    "BOOK-900",
                    true,
                    json!(30),
                    json!(5),
                )],
            )
            .expect("written");

        assert_eq!(keys(&store, &shape, &asking("rust")), [9]);
    }

    #[test]
    fn two_processes_write_the_same_index() {
        let (store, shape) = (store("shared", None), shape("products"));
        store.upsert(&shape, &catalog()[..2]).expect("written");

        let other = Store::new(store.root.clone(), None);
        other.upsert(&shape, &catalog()[2..]).expect("written");
        store
            .upsert(
                &shape,
                &[product(
                    5,
                    "Rust cookbook",
                    "",
                    "BOOK-500",
                    true,
                    json!(20),
                    json!(2),
                )],
            )
            .expect("written");

        assert_eq!(
            keys(
                &other,
                &shape,
                &Asked {
                    sort: vec![("id".to_owned(), false)],
                    ..asking("")
                }
            )
            .len(),
            5
        );
    }

    /// `cargo test --release speed -- --ignored --nocapture` prints how fast the engine is on
    /// this machine, for the numbers in the README.
    #[test]
    #[ignore = "a measurement, not a test"]
    fn speed() {
        const WORDS: [&str; 40] = [
            "pasta",
            "carbonara",
            "cheese",
            "pepper",
            "bread",
            "sourdough",
            "butter",
            "garlic",
            "tomato",
            "basil",
            "risotto",
            "mushroom",
            "chicken",
            "lemon",
            "salmon",
            "potato",
            "onion",
            "cream",
            "spinach",
            "chocolate",
            "vanilla",
            "almond",
            "apple",
            "cinnamon",
            "ginger",
            "noodle",
            "curry",
            "coconut",
            "lentil",
            "pumpkin",
            "walnut",
            "honey",
            "yoghurt",
            "paprika",
            "zucchini",
            "aubergine",
            "parmesan",
            "mozzarella",
            "rosemary",
            "thyme",
        ];
        let (store, shape) = (store("speed", None), shape("products"));
        let mut seed = 42_u64;
        let mut word = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            WORDS[(seed >> 33) as usize % WORDS.len()]
        };

        let started = std::time::Instant::now();
        for batch in 0..100 {
            let documents: Vec<_> = (0..1000)
                .map(|row| {
                    let id = batch * 1000 + row;
                    let title = format!("{} {} {}", word(), word(), word());
                    let body: Vec<&str> = (0..60).map(|_| word()).collect();
                    product(
                        id,
                        &title,
                        &body.join(" "),
                        &format!("SKU-{id}"),
                        id % 3 != 0,
                        json!(id % 500),
                        json!(id % 50),
                    )
                })
                .collect();
            store.upsert(&shape, &documents).expect("written");
        }
        println!("import of 100,000 documents: {:?}", started.elapsed());
        println!(
            "on disk: {:.1} MiB",
            store.stats().expect("stats")[0].bytes as f64 / 1_048_576.0
        );

        let measure = |name: &str, asked: Asked| {
            let mut times: Vec<_> = (0..200)
                .map(|_| {
                    let started = std::time::Instant::now();
                    store.search(&shape, &asked).expect("a search");
                    started.elapsed()
                })
                .collect();
            times.sort();
            println!(
                "{name}: median {:?}, 95th percentile {:?}",
                times[100], times[190]
            );
        };
        measure(
            "two words, 15 results",
            Asked {
                limit: 15,
                ..asking("carbonara cheese")
            },
        );
        measure(
            "a typo, 15 results",
            Asked {
                limit: 15,
                ..asking("carbonra chese")
            },
        );
        measure(
            "while typing, 15 results",
            Asked {
                limit: 15,
                ..asking("mozz")
            },
        );
        measure(
            "two words, filtered, 15 results",
            Asked {
                limit: 15,
                filters: vec![("published".to_owned(), Operator::Eq, json!(true))],
                ..asking("carbonara cheese")
            },
        );
        measure(
            "two words, ordered by price, 15 results",
            Asked {
                limit: 15,
                sort: vec![("price".to_owned(), true)],
                ..asking("carbonara cheese")
            },
        );

        let started = std::time::Instant::now();
        store
            .upsert(
                &shape,
                &[product(
                    5,
                    "saffron risotto",
                    "a new one",
                    "SKU-5",
                    true,
                    json!(9),
                    json!(1),
                )],
            )
            .expect("written");
        println!("one document saved and searchable: {:?}", started.elapsed());
    }
}
