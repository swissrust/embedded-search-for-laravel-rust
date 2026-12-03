use laravel::console::{Console, command};

/// Show the embedded search engine's indexes: their documents and their size on disk
#[command("embedded-search:status")]
pub async fn status(console: &mut Console) -> laravel::Result<()> {
    let indexes = crate::indexes().await?;
    if indexes.is_empty() {
        console.warn("There are no indexes yet. `laravel search:import <Model>` fills one.");
        return Ok(());
    }

    let rows: Vec<[String; 4]> = indexes
        .iter()
        .map(|index| {
            [
                index.name.clone(),
                index.documents.to_string(),
                index.segments.to_string(),
                size(index.bytes),
            ]
        })
        .collect();
    console.table(["Index", "Documents", "Segments", "Size"], rows);

    Ok(())
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}
