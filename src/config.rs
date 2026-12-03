use laravel::config::Section;
use tantivy::tokenizer::Language;

/// The engine's configuration, read from the `EMBEDDED_SEARCH_*` environment variables.
#[derive(Debug, Clone, Section)]
pub struct EmbeddedSearchConfig {
    /// The directory that holds the indexes. A relative path starts at the application's
    /// directory.
    #[env("EMBEDDED_SEARCH_PATH", default = "storage/search".to_owned())]
    pub path: String,
    /// The language of the text, such as `german`, to also find the other forms of a word:
    /// `Häuser` for `Haus`. Unset, words are matched as they are written.
    #[env("EMBEDDED_SEARCH_LANGUAGE")]
    pub language: Option<String>,
    /// Whether a word also matches words that are a typo away. A search turns it off for
    /// itself with `.options(json!({ "typos": false }))`.
    #[env("EMBEDDED_SEARCH_TYPOS", default = true)]
    pub typos: bool,
}

/// The languages whose word forms the engine knows, by the name `EMBEDDED_SEARCH_LANGUAGE` takes.
pub(crate) const LANGUAGES: [(&str, Language); 18] = [
    ("arabic", Language::Arabic),
    ("danish", Language::Danish),
    ("dutch", Language::Dutch),
    ("english", Language::English),
    ("finnish", Language::Finnish),
    ("french", Language::French),
    ("german", Language::German),
    ("greek", Language::Greek),
    ("hungarian", Language::Hungarian),
    ("italian", Language::Italian),
    ("norwegian", Language::Norwegian),
    ("portuguese", Language::Portuguese),
    ("romanian", Language::Romanian),
    ("russian", Language::Russian),
    ("spanish", Language::Spanish),
    ("swedish", Language::Swedish),
    ("tamil", Language::Tamil),
    ("turkish", Language::Turkish),
];

impl EmbeddedSearchConfig {
    /// The configured language. A name the engine doesn't know is said in the log, and words
    /// are then matched as they are written.
    pub(crate) fn stemmed(&self) -> Option<Language> {
        let name = self.language.as_deref()?.trim().to_ascii_lowercase();
        if name.is_empty() || name == "none" {
            return None;
        }
        let language = LANGUAGES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, language)| *language);
        if language.is_none() {
            let known: Vec<&str> = LANGUAGES.iter().map(|(known, _)| *known).collect();
            tracing::warn!(
                target: "embedded_search",
                "EMBEDDED_SEARCH_LANGUAGE is `{name}`, which isn't a language the engine knows: use one of {}.",
                known.join(", ")
            );
        }

        language
    }
}
