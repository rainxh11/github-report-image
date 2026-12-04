use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::{Json, http::HeaderMap, routing::post};
use serde_json::{Value, json};

use super::*;

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

#[tokio::test]
async fn paginates_private_languages_and_serves_cached_png() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route("/", post(github_fixture))
        .with_state(calls.clone());
    let github = GitHub::new("test-secret", "octo-example", "default,python")
        .unwrap()
        .with_test_endpoint(serve(mock).await);

    let data = github.report().await.unwrap();
    assert_eq!((data.public, data.private), (1, 1));
    assert_eq!(data.stats, [10, 13, 8, 3, 2]);
    assert_eq!(data.weeks[0].1, 18);
    assert_eq!(data.languages.len(), 12);
    assert_eq!(data.languages[0], ("Rust".into(), 65.0));

    let app = serve(router(
        github,
        Arc::new(Renderer::new().unwrap()),
        DEFAULT_CACHE_TTL,
        false,
    ))
    .await;
    let client = reqwest::Client::new();
    let health = client.get(format!("{app}/healthz")).send().await.unwrap();
    assert_eq!(health.text().await.unwrap(), "ok\n");
    let mut images = Vec::new();
    for path in ["/report.png", "/"] {
        let image = client.get(format!("{app}{path}")).send().await.unwrap();
        assert_eq!(image.status(), 200);
        assert_eq!(image.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            image.headers()[header::CACHE_CONTROL],
            "public, max-age=300"
        );
        let bytes = image.bytes().await.unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), 960);
        assert_eq!(u32::from_be_bytes(bytes[20..24].try_into().unwrap()), 592);
        images.push(bytes);
    }
    assert_eq!(images[0], images[1]);
    let mut reader = png::Decoder::new(std::io::Cursor::new(&images[0]))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!(&pixels[..3], &[238, 233, 223], "Jellykit canvas background");
    let channels = frame.color_type.samples();
    let banner = 95 * frame.line_size + 500 * channels;
    assert_eq!(
        &pixels[banner..banner + 3],
        &[129, 150, 245],
        "contribution banner"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        8,
        "only one GitHub refresh per fetch"
    );
}

async fn github_fixture(
    State(calls): State<Arc<AtomicUsize>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Json<Value> {
    calls.fetch_add(1, Ordering::SeqCst);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer test-secret");
    let query = request["query"].as_str().unwrap();
    let after = request["variables"]["after"].as_str();
    let data = if query.contains("ReportProfile") {
        json!({
            "viewer": {"login":"octo-example"},
            "user": {"login":"octo-example","name":"Octo & Example","createdAt":"2018-06-01T00:00:00Z",
                "pullRequests":{"totalCount":8},"issues":{"totalCount":3},
                "contributionsCollection":{"totalCommitContributions":13,"totalRepositoriesWithContributedCommits":2,
                    "contributionCalendar":{"totalContributions":18,"weeks":[{"firstDay":"2026-11-22",
                        "contributionDays":[{"contributionCount":15},{"contributionCount":3}]}]}}}
        })
    } else if query.contains("ReportRepos") {
        assert!(query.contains("ownerAffiliations: [OWNER]"));
        let (next, repo) = if after.is_none() {
            (
                Some("second-repo"),
                json!({"id":"public","isPrivate":false,"isFork":false,"stargazerCount":3,
                "languages": languages(None, [("Rust", 5), ("CSS", 9_000)])}),
            )
        } else {
            assert_eq!(after, Some("second-repo"));
            (
                None,
                json!({"id":"private","isPrivate":true,"isFork":false,"stargazerCount":7,
                "languages": languages(Some("more-languages"), [("Rust", 60), ("Python", 9_000)])}),
            )
        };
        json!({"user":{"repositories":{"pageInfo": page(next),"nodes":[repo]}}})
    } else {
        assert!(query.contains("ReportLanguages"));
        assert_eq!(request["variables"]["id"], "private");
        assert_eq!(after, Some("more-languages"));
        json!({"node":{"languages":languages(None, [
            ("Go", 15), ("Dart", 10), ("TypeScript", 1), ("C#", 1), ("JavaScript", 1), ("C++", 1),
            ("Kotlin", 1), ("Swift", 1), ("Shell", 1), ("Lua", 1), ("Ruby", 1), ("Zig", 1),
        ])}})
    };
    Json(json!({"data":data}))
}

fn page(cursor: Option<&str>) -> Value {
    json!({"hasNextPage":cursor.is_some(),"endCursor":cursor})
}

fn languages<const N: usize>(cursor: Option<&str>, names: [(&str, u64); N]) -> Value {
    let edges: Vec<_> = names
        .into_iter()
        .map(|(name, size)| json!({"size":size,"node":{"name":name}}))
        .collect();
    json!({"pageInfo":page(cursor),"edges":edges})
}

#[tokio::test]
async fn unavailable_upstream_keeps_liveness_and_throttles_retries() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = Router::new()
        .route(
            "/",
            post(|State(calls): State<Arc<AtomicUsize>>| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                StatusCode::TOO_MANY_REQUESTS
            }),
        )
        .with_state(calls.clone());
    let github = GitHub::new("test-secret", "octo-example", "")
        .unwrap()
        .with_test_endpoint(serve(mock).await);
    let app = serve(router(
        github,
        Arc::new(Renderer::new().unwrap()),
        DEFAULT_CACHE_TTL,
        false,
    ))
    .await;
    let client = reqwest::Client::new();
    for _ in 0..2 {
        let response = client
            .get(format!("{app}/report.png"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 503);
        assert_eq!(response.headers()[header::RETRY_AFTER], "60");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    assert_eq!(
        client
            .get(format!("{app}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn configured_ttl_expires_and_concurrent_requests_share_one_refresh() {
    let calls = Arc::new(AtomicUsize::new(0));
    let unavailable = Arc::new(AtomicBool::new(false));
    let mock = Router::new()
        .route(
            "/",
            post(
                |State((calls, unavailable)): State<(Arc<AtomicUsize>, Arc<AtomicBool>)>,
                 headers,
                 request| async move {
                    if unavailable.load(Ordering::SeqCst) {
                        calls.fetch_add(1, Ordering::SeqCst);
                        return StatusCode::TOO_MANY_REQUESTS.into_response();
                    }
                    github_fixture(State(calls), headers, request)
                        .await
                        .into_response()
                },
            ),
        )
        .with_state((calls.clone(), unavailable.clone()));
    let github = GitHub::new("test-secret", "octo-example", "")
        .unwrap()
        .with_test_endpoint(serve(mock).await);
    let ttl = parse_cache_ttl("1").unwrap();
    let app = serve(router(
        github,
        Arc::new(Renderer::new().unwrap()),
        ttl,
        false,
    ))
    .await;
    let client = reqwest::Client::new();
    let request = || client.get(format!("{app}/report.png")).send();

    let cold = request().await.unwrap();
    assert_eq!(cold.status(), 200);
    assert_eq!(cold.headers()[header::CACHE_CONTROL], "public, max-age=1");
    let initial = cold.bytes().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(request().await.unwrap().bytes().await.unwrap(), initial);
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    tokio::time::sleep(ttl).await;
    let (first, second) = tokio::join!(request(), request());
    for response in [first.unwrap(), second.unwrap()] {
        assert_eq!(response.status(), 200);
        assert_eq!(response.bytes().await.unwrap(), initial);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 8);

    unavailable.store(true, Ordering::SeqCst);
    tokio::time::sleep(ttl).await;
    for _ in 0..2 {
        let stale = request().await.unwrap();
        assert_eq!(stale.status(), 200);
        assert_eq!(stale.headers()[header::CACHE_CONTROL], "public, max-age=60");
        assert_eq!(stale.bytes().await.unwrap(), initial);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 9);
}
