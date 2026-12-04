mod github;
mod render;
#[cfg(test)]
mod tests;

use std::{
    env, fs,
    io::{self, Write},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use github::GitHub;
use render::Renderer;
use tokio::{net::TcpListener, sync::Mutex};

const CACHE_TTL: Duration = Duration::from_secs(900);
const STALE_LIMIT: Duration = Duration::from_secs(86_400);
const RETRY_DELAY: Duration = Duration::from_secs(60);

struct App {
    github: GitHub,
    renderer: Arc<Renderer>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    image: Option<(Instant, Bytes)>,
    failure: Option<Instant>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let renderer = Arc::new(Renderer::new()?);
    if args == ["demo"] {
        io::stdout()
            .lock()
            .write_all(&renderer.png(&render::demo())?)?;
        return Ok(());
    }
    ensure!(args.is_empty(), "usage: github-report-image [demo]");
    let token = load_token()?;
    let target =
        env::var("GITHUB_REPO").context("set GITHUB_REPO to a GitHub login or login/repository")?;
    let excludes = env::var("EXCLUDED_LANGUAGES").unwrap_or_else(|_| "default".into());
    let app = router(GitHub::new(&token, target.trim(), &excludes)?, renderer);
    let listener = TcpListener::bind("0.0.0.0:5000").await?;
    eprintln!("Listening on port 5000");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown())
        .await?;
    Ok(())
}

fn load_token() -> Result<String> {
    let token = match env::var("GITHUB_TOKEN_FILE") {
        Ok(path) => fs::read_to_string(path).context("reading GITHUB_TOKEN_FILE")?,
        Err(_) => env::var("GITHUB_TOKEN").context("set GITHUB_TOKEN or GITHUB_TOKEN_FILE")?,
    };
    ensure!(!token.trim().is_empty(), "GitHub token is empty");
    Ok(token.trim().to_owned())
}

fn router(github: GitHub, renderer: Arc<Renderer>) -> Router {
    Router::new()
        .route("/", get(report))
        .route("/report.png", get(report))
        .route("/healthz", get(|| async { "ok\n" }))
        .with_state(Arc::new(App {
            github,
            renderer,
            cache: Mutex::default(),
        }))
}

async fn report(State(app): State<Arc<App>>) -> Response {
    let mut cache = app.cache.lock().await;
    if let Some((created, bytes)) = &cache.image {
        if created.elapsed() < CACHE_TTL {
            return png(bytes.clone(), "public, max-age=300");
        }
    }
    if cache
        .failure
        .is_none_or(|time| time.elapsed() >= RETRY_DELAY)
    {
        match refresh(&app).await {
            Ok(bytes) => {
                cache.image = Some((Instant::now(), bytes.clone()));
                cache.failure = None;
                return png(bytes, "public, max-age=300");
            }
            Err(error) => {
                eprintln!("Report refresh failed: {error:#}");
                cache.failure = Some(Instant::now());
            }
        }
    }
    if let Some((created, bytes)) = &cache.image {
        if created.elapsed() < STALE_LIMIT {
            return png(bytes.clone(), "public, max-age=60");
        }
    }
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::RETRY_AFTER, "60"),
        ],
        "GitHub report temporarily unavailable\n",
    )
        .into_response()
}

async fn refresh(app: &App) -> Result<Bytes> {
    let report = tokio::time::timeout(Duration::from_secs(55), app.github.report())
        .await
        .context("GitHub report request timed out")??;
    let renderer = app.renderer.clone();
    let bytes = tokio::task::spawn_blocking(move || renderer.png(&report)).await??;
    eprintln!("GitHub report refreshed");
    Ok(Bytes::from(bytes))
}

fn png(bytes: Bytes, cache_control: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, cache_control),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
