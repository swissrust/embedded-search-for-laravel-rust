use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use embedded_search::EmbeddedSearchServiceProvider;
use laravel::config::database::{ConnectionConfig, Database};
use laravel::db;
use laravel::model::{create, model, update};
use laravel::search::Searchable;
use laravel::testing::prelude::*;
use serde_json::json;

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

/// An application on the embedded engine, with its own database and its own indexes.
fn create() -> Application {
    static APPLICATIONS: AtomicUsize = AtomicUsize::new(0);
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "application-{}",
        APPLICATIONS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a directory");
    let indexes: &'static str = directory
        .join("search")
        .to_string_lossy()
        .into_owned()
        .leak();
    let database = format!(
        "sqlite://{}?mode=rwc",
        directory.join("database.sqlite").display()
    );

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("SEARCH_ENGINE", "embedded"),
            ("EMBEDDED_SEARCH_PATH", indexes),
        ])
        .with_config(move |config, _| {
            config
                .section_mut::<Database>()
                .add_connection("sqlite", ConnectionConfig::new(database.clone()));
        })
        .with_providers(|providers| {
            providers.add(mcp::McpServiceProvider);
            providers.add(EmbeddedSearchServiceProvider);
        })
        .create()
}

async fn cookbook() -> laravel::Result<()> {
    db::default_connection()?
        .schema()
        .create("recipes", |table| {
            table.id();
            table.string("title");
            table.text("body");
            table.boolean("published");
            table.big_integer("minutes");
        })
        .await?;

    create!(Recipe {
        title: "Carbonara at home",
        body: "Pasta with eggs and cheese.",
        published: true,
        minutes: 25
    })
    .await?;
    create!(Recipe {
        title: "Zürcher Geschnetzeltes",
        body: "Veal in cream, served where others serve carbonara.",
        published: true,
        minutes: 40
    })
    .await?;
    create!(Recipe {
        title: "Sourdough bread",
        body: "Flour, water, salt, and time.",
        published: false,
        minutes: 1440
    })
    .await?;
    create!(Recipe {
        title: "Pasta salad",
        body: "Cold pasta for hot days.",
        published: true,
        minutes: 15
    })
    .await?;

    Ok(())
}

#[laravel::test(app = create)]
async fn models_are_found_as_soon_as_they_are_saved(_app: Application) -> laravel::Result<()> {
    cookbook().await?;

    assert_eq!(
        Recipe::search("carbonara").keys().await?,
        [1, 2],
        "the title counts more"
    );
    assert_eq!(Recipe::search("carbonra").keys().await?, [1, 2], "a typo");
    assert_eq!(
        Recipe::search("zurcher").keys().await?,
        [2],
        "without the accent"
    );
    assert_eq!(Recipe::search("sourd").keys().await?, [3], "while typing");

    let found = Recipe::search("geschnetzeltes")
        .first()
        .await?
        .expect("a recipe");
    assert_eq!(found.minutes, 40);

    Ok(())
}

#[laravel::test(app = create)]
async fn the_index_follows_changes_and_deletions(_app: Application) -> laravel::Result<()> {
    cookbook().await?;
    let mut carbonara = Recipe::search("carbonara at home")
        .first()
        .await?
        .expect("a recipe");

    update!(carbonara {
        title: "Amatriciana at home"
    })
    .await?;
    assert_eq!(Recipe::search("amatriciana").keys().await?, [1]);
    assert_eq!(Recipe::search("carbonara").keys().await?, [2]);

    let geschnetzeltes = Recipe::search("geschnetzeltes")
        .first()
        .await?
        .expect("a recipe");
    geschnetzeltes.delete().await?;
    assert!(Recipe::search("carbonara").keys().await?.is_empty());

    Ok(())
}

#[laravel::test(app = create)]
async fn searches_filter_order_and_paginate(_app: Application) -> laravel::Result<()> {
    cookbook().await?;

    let published = Recipe::search("pasta")
        .filter(Recipe::published.eq(true))
        .keys()
        .await?;
    assert_eq!(published.len(), 2);

    let quick = Recipe::search("")
        .filter(Recipe::minutes.le(40))
        .order_by(Recipe::minutes.asc())
        .keys()
        .await?;
    assert_eq!(quick, [4, 1, 2]);

    let slowest = Recipe::search("")
        .order_by(Recipe::minutes.desc())
        .limit(1)
        .keys()
        .await?;
    assert_eq!(slowest, [3]);

    let some = Recipe::search("")
        .filter(Recipe::id.is_in([2_i64, 3]))
        .order_by(Recipe::id.asc())
        .keys()
        .await?;
    assert_eq!(some, [2, 3]);

    let page = Recipe::search("")
        .order_by(Recipe::id.asc())
        .paginate(3)
        .await?;
    assert_eq!(page.total(), 4);
    assert_eq!(page.items().len(), 3);

    Ok(())
}

#[laravel::test(app = create)]
async fn a_search_can_turn_typos_off_and_read_the_scores(_app: Application) -> laravel::Result<()> {
    cookbook().await?;

    let exact = Recipe::search("carbonra")
        .options(json!({ "typos": false }))
        .keys()
        .await?;
    assert!(exact.is_empty());

    let raw = Recipe::search("carbonara").raw().await?;
    assert_eq!(raw["total"], 2);
    assert_eq!(raw["hits"][0]["key"], 1);
    assert!(raw["hits"][0]["score"].as_f64() > raw["hits"][1]["score"].as_f64());

    Ok(())
}

#[laravel::test(app = create)]
async fn the_frameworks_commands_fill_empty_and_delete_the_index(
    app: Application,
) -> laravel::Result<()> {
    cookbook().await?;

    app.command("search:flush Recipe").await.assert_successful();
    assert!(Recipe::search("pasta").keys().await?.is_empty());

    app.command("search:import Recipe")
        .await
        .assert_successful();
    assert_eq!(Recipe::search("pasta").keys().await?.len(), 2);

    let status = app.command("embedded-search:status").await;
    status.assert_successful();
    status.assert_output_contains("recipes");

    let listed = mcp::testing::tool("embedded_search_indexes", json!({})).await;
    assert_eq!(
        listed.assert_ok().structured()["indexes"][0]["name"],
        "recipes"
    );
    assert_eq!(listed.structured()["indexes"][0]["documents"], 4);

    app.command("search:delete-index Recipe")
        .await
        .assert_successful();
    assert!(
        Recipe::search("pasta").keys().await?.is_empty(),
        "a missing index finds nothing"
    );
    app.command("search:index Recipe").await.assert_successful();
    app.command("embedded-search:status")
        .await
        .assert_output_contains("recipes");

    Ok(())
}
