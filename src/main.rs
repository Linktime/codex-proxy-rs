use codex_proxy_rs::{config, reasoning_store, routes};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg = config::load();
    let store = reasoning_store::ReasoningStore::new(cfg.reasoning_store_dir.clone())
        .await
        .expect("failed to init reasoning store");

    let state = routes::AppState {
        config: cfg.clone(),
        http_client: reqwest::Client::new(),
        reasoning_store: store,
    };

    let app = axum::Router::new()
        .route("/v1/responses", axum::routing::post(routes::handle_responses))
        .route("/v1/models", axum::routing::get(routes::handle_models))
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(state);

    let addr = format!("{}:{}", cfg.host, cfg.port);
    tracing::info!("proxy http://{addr} -> {}", cfg.upstream_base_url);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("failed to bind");
    axum::serve(listener, app).await.expect("server failed");
}
