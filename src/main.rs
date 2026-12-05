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
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use github::GitHub;
use headers::{ETag, HeaderMapExt, IfNoneMatch};
use mini_moka::sync::Cache;
use render::Renderer;
use tokio::{net::TcpListener, sync::Mutex};

const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(3_600);
const STALE_LIMIT: Duration = Duration::from_secs(86_400);
const RETRY_DELAY: Duration = Duration::from_secs(60);

struct App {
    github: GitHub,
    renderer: Arc<Renderer>,
    fresh: Cache<(), CachedPng>,
    stale: Cache<(), CachedPng>,
    refresh_failure: Mutex<Option<Instant>>,
    cache_ttl: Duration,
}

#[derive(Clone)]
struct CachedPng {
    bytes: Bytes,
    etag: ETag,
    generated_at: Instant,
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
    let cache_ttl = match env::var("CACHE_TTL_SECONDS") {
        Ok(value) => parse_cache_ttl(&value)?,
        Err(env::VarError::NotPresent) => DEFAULT_CACHE_TTL,
        Err(error) => return Err(error).context("reading CACHE_TTL_SECONDS"),
    };
    let color_logs = env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
    let app = new_app(
        GitHub::new(&token, target.trim(), &excludes)?,
        renderer,
        cache_ttl,
    );
    let listener = TcpListener::bind("0.0.0.0:5000").await?;
    eprintln!(
        "Listening on port 5000 (report cache TTL: {}s)",
        cache_ttl.as_secs()
    );
    tokio::spawn(refresh_loop(app.clone()));
    axum::serve(listener, router(app, color_logs))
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

fn parse_cache_ttl(value: &str) -> Result<Duration> {
    let seconds: u64 = value
        .trim()
        .parse()
        .context("CACHE_TTL_SECONDS must be a positive integer")?;
    // Mini Moka rejects durations longer than 1,000 years.
    ensure!(
        (1..=31_536_000_000).contains(&seconds),
        "CACHE_TTL_SECONDS must be between 1 and 31536000000"
    );
    Ok(Duration::from_secs(seconds))
}

fn new_app(github: GitHub, renderer: Arc<Renderer>, cache_ttl: Duration) -> Arc<App> {
    Arc::new(App {
        github,
        renderer,
        fresh: Cache::builder()
            .max_capacity(1)
            .time_to_live(cache_ttl)
            .build(),
        stale: Cache::builder()
            .max_capacity(1)
            .time_to_live(STALE_LIMIT)
            .build(),
        refresh_failure: Mutex::default(),
        cache_ttl,
    })
}

fn router(app: Arc<App>, color_logs: bool) -> Router {
    Router::new()
        .route("/", get(report))
        .route("/report.png", get(report))
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/readyz", get(ready))
        .layer(middleware::from_fn(move |request, next| {
            log_request(request, next, color_logs)
        }))
        .with_state(app)
}

async fn log_request(request: Request, next: Next, color: bool) -> Response {
    let started = Instant::now();
    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let status = response.status();
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
    if color {
        let status_color = match status.as_u16() {
            500..=599 => "31",
            400..=499 => "33",
            300..=399 => "36",
            _ => "32",
        };
        eprintln!(
            "\x1b[90m{timestamp}\x1b[0m \x1b[36m{method}\x1b[0m \x1b[35m{path}\x1b[0m \x1b[{status_color}m{status}\x1b[0m \x1b[34m{elapsed_ms:.2}ms\x1b[0m",
            path = path.escape_default(),
            status = status.as_u16(),
        );
    } else {
        eprintln!(
            "{timestamp} {method} {} {} {elapsed_ms:.2}ms",
            path.escape_default(),
            status.as_u16()
        );
    }
    response
}

async fn report(State(app): State<Arc<App>>, request_headers: HeaderMap) -> Response {
    let condition = request_headers.typed_get::<IfNoneMatch>();
    if let Some(image) = app.fresh.get(&()) {
        return image.fresh_response(condition.as_ref(), app.cache_ttl);
    }
    if let Some(image) = app.stale.get(&()) {
        return image.response(condition.as_ref(), 60);
    }
    refresh_if_due(&app).await;
    if let Some(image) = app.fresh.get(&()) {
        return image.fresh_response(condition.as_ref(), app.cache_ttl);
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

async fn ready(State(app): State<Arc<App>>) -> StatusCode {
    if app.fresh.get(&()).is_some() || app.stale.get(&()).is_some() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn refresh_loop(app: Arc<App>) {
    loop {
        let delay = refresh_if_due(&app).await;
        tokio::time::sleep(delay.max(Duration::from_millis(1))).await;
    }
}

async fn refresh_if_due(app: &App) -> Duration {
    let mut failure = app.refresh_failure.lock().await;
    if let Some(image) = app.fresh.get(&()) {
        return app.cache_ttl.saturating_sub(image.generated_at.elapsed());
    }
    if let Some(failed_at) = *failure {
        let retry_in = RETRY_DELAY.saturating_sub(failed_at.elapsed());
        if !retry_in.is_zero() {
            return retry_in;
        }
    }
    match refresh(app).await {
        Ok(image) => {
            app.stale.insert((), image.clone());
            app.fresh.insert((), image);
            *failure = None;
            app.cache_ttl
        }
        Err(error) => {
            eprintln!("Report refresh failed: {error:#}");
            *failure = Some(Instant::now());
            RETRY_DELAY
        }
    }
}

async fn refresh(app: &App) -> Result<CachedPng> {
    let report = tokio::time::timeout(Duration::from_secs(55), app.github.report())
        .await
        .context("GitHub report request timed out")??;
    let renderer = app.renderer.clone();
    let bytes = tokio::task::spawn_blocking(move || renderer.png(&report)).await??;
    eprintln!("GitHub report refreshed");
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let etag = format!("\"{}\"", URL_SAFE_NO_PAD.encode(digest.as_ref()))
        .parse()
        .expect("quoted base64url digest is a valid ETag");
    Ok(CachedPng {
        bytes: Bytes::from(bytes),
        etag,
        generated_at: Instant::now(),
    })
}

impl CachedPng {
    fn fresh_response(self, condition: Option<&IfNoneMatch>, ttl: Duration) -> Response {
        let max_age = ttl
            .as_secs()
            .saturating_sub(self.generated_at.elapsed().as_secs());
        self.response(condition, max_age)
    }

    fn response(self, condition: Option<&IfNoneMatch>, max_age: u64) -> Response {
        let mut response =
            if condition.is_some_and(|condition| !condition.precondition_passes(&self.etag)) {
                StatusCode::NOT_MODIFIED.into_response()
            } else {
                (
                    [
                        (header::CONTENT_TYPE, "image/png"),
                        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    ],
                    self.bytes,
                )
                    .into_response()
            };
        let headers = response.headers_mut();
        headers.typed_insert(self.etag);
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_str(&format!("public, max-age={max_age}"))
                .expect("numeric duration is a valid header value"),
        );
        response
    }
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
