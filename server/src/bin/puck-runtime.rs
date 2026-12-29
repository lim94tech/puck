// Puck Runtime (execution plane): separate service that owns coding-agent CLI execution.
// Platform (`puck-server`) delegates runs here via `PUCK_RUNTIME_URL` (default http://127.0.0.1:8011).
#[tokio::main]
async fn main() {
    puck_server::runtime::serve().await;
}
