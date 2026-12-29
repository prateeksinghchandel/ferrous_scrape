use ferrous_scrape::web;
use std::error::Error;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let token = std::env::var("FERROUS_API_TOKEN")?;
    let origins: Vec<String> = match std::env::var("FERROUS_REDIRECT_ORIGINS") {
        Ok(value) => serde_json::from_str(&value)?,
        Err(std::env::VarError::NotPresent) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let router = web::router_with_redirect_origins(&token, &origins)?;
    let address = std::env::var("FERROUS_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&address).await?;
    eprintln!("Listening on {}", listener.local_addr()?);
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
