use axum::{
    extract::Path,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use reqwest::Client;
use serde::Deserialize;
use tower_http::cors::CorsLayer;
use tracing::{info, warn};

#[derive(Clone)]
struct AppState {
    client: Client,
}

#[derive(Deserialize)]
struct GitHubTree {
    tree: Vec<TreeEntry>,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
}

async fn proxy_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    Path((owner, repo, branch, path)): Path<(String, String, String, String)>,
) -> Response {
    let url = format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{path}");
    info!("proxy: {url}");
    let response = match state.client.get(&url).send().await {
        Ok(resp) => resp,
        Err(e) => {
            warn!("req failed: {e}");
            return (
                StatusCode::BAD_GATEWAY,
                format!("content is not available {e}"),
            )
                .into_response();
        }
    };
    let status = response.status();
    if !status.is_success() {
        return (
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            format!("Status: {status}"),
        )
            .into_response();
    }
    let content_type = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| "application/octet-stream".parse().unwrap());
    match response.bytes().await {
        Ok(body) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, content_type)],
            body,
        )
            .into_response(),
        Err(e) => {
            warn!("parse failed {e}");
            (StatusCode::BAD_GATEWAY, format!("Failed to read body: {e}")).into_response()
        }
    }
}

async fn tree_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    Path((owner, repo, branch)): Path<(String, String, String)>,
) -> Response {
    let url = format!("https://api.github.com/repos/{owner}/{repo}/git/trees/{branch}?recursive=1");
    info!("tree: {owner}/{repo}@{branch}");
    let response = match state
        .client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "github-raw-proxy")
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(e) => {
            warn!("tree req failed: {e}");
            return (StatusCode::BAD_GATEWAY, format!("tree fetch failed: {e}")).into_response();
        }
    };
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return (
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            format!("Status {status}: {body}"),
        )
            .into_response();
    }
    let github_tree: GitHubTree = match response.json().await {
        Ok(t) => t,
        Err(e) => {
            warn!("tree parse failed: {e}");
            return (StatusCode::BAD_GATEWAY, format!("parse failed: {e}")).into_response();
        }
    };
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        format_tree(&github_tree.tree),
    )
        .into_response()
}

fn format_tree(entries: &[TreeEntry]) -> String {
    let mut paths: Vec<(&str, bool)> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.kind == "tree"))
        .collect();
    paths.sort_by_key(|(p, _)| *p);

    let mut lines = vec![String::from(".")];
    for (i, (path, is_dir)) in paths.iter().enumerate() {
        let parts: Vec<&str> = path.split('/').collect();
        let depth = parts.len() - 1;
        let name = parts.last().unwrap();
        let last = is_last(&paths, i, depth);
        let mut prefix = String::new();
        for d in 0..depth {
            prefix.push_str(if has_more(&paths, i, d) { "│   " } else { "    " });
        }
        let connector = if last { "└── " } else { "├── " };
        let suffix = if *is_dir { "/" } else { "" };
        lines.push(format!("{prefix}{connector}{name}{suffix}"));
    }
    lines.join("\n")
}

fn is_last(paths: &[(&str, bool)], index: usize, depth: usize) -> bool {
    let cur: Vec<&str> = paths[index].0.split('/').collect();
    let parent = &cur[..depth];
    for (path, _) in &paths[index + 1..] {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() == depth + 1 && parts[..depth] == *parent {
            return false;
        }
    }
    true
}

fn has_more(paths: &[(&str, bool)], index: usize, depth: usize) -> bool {
    let cur: Vec<&str> = paths[index].0.split('/').collect();
    if depth >= cur.len() {
        return false;
    }
    let parent = &cur[..depth];
    for (path, _) in &paths[index + 1..] {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() == depth + 1 && parts[..depth] == *parent {
            return true;
        }
    }
    false
}

async fn index() -> (StatusCode, [(axum::http::header::HeaderName, &'static str); 1], &'static str) {
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        r#"<!DOCTYPE html>
<html>
<body>
<p>Usage: <code>GET /:owner/:repo/:branch/*path</code></p>
</body>
</html>"#,
    )
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_target(false)
        .compact()
        .init();
    let state = AppState {
        client: Client::builder()
            .build()
            .expect("http client failed"),
    };
    let app = Router::new()
        .route("/", get(index))
        .route("/tree/{owner}/{repo}/{branch}", get(tree_handler))
        .route("/{owner}/{repo}/{branch}/{*path}", get(proxy_handler))
        .layer(CorsLayer::permissive())
        .with_state(state);
    let addr = "0.0.0.0:3000";
    info!("Listening on {addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}