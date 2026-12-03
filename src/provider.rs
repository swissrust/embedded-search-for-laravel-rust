use laravel::config::{Config, Env};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;

use crate::config::EmbeddedSearchConfig;
use crate::engine::Embedded;
use crate::store::Store;

/// The name `SEARCH_ENGINE` selects the engine by.
pub const ENGINE: &str = "embedded";

/// Registers the `embedded` search engine, its command, and its tool for agents.
///
/// ```no_run
/// use laravel::Application;
///
/// Application::configure().with_providers(|providers| {
///     providers.add(embedded_search::EmbeddedSearchServiceProvider);
/// });
/// ```
pub struct EmbeddedSearchServiceProvider;

impl ServiceProvider for EmbeddedSearchServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));
        crate::tools::register();
        mcp::skill(
            "embedded-search",
            include_str!("../skills/embedded-search/SKILL.md"),
        );

        let config = app.config().section::<EmbeddedSearchConfig>().clone();
        // `join` keeps an absolute path as it is.
        let root = app.config().app.base_path.join(&config.path);
        let engine = Embedded::new(Store::new(root, config.stemmed()), config.typos);

        app.instance(engine.clone());
        app.search().extend(ENGINE, move |_app, _definition| {
            let engine = engine.clone();
            async move { Ok(engine) }
        });
    }
}
