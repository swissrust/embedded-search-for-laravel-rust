//! What AI agents can do with the engine, through the application's MCP server.

use mcp::Tool;
use serde_json::json;

pub(crate) fn register() {
    mcp::register(
        Tool::new(
            "embedded_search_indexes",
            "Lists the indexes of the application's embedded search engine: how many documents each holds, and its \
             size on disk. Use it to check whether an index is filled, such as after `search:import`.",
        )
        .closed_world()
        .requires("search.read")
        .handle(|_| async {
            let indexes = crate::indexes().await.map_err(|error| error.to_string())?;

            Ok(json!({ "indexes": indexes }))
        }),
    );
}
