mod dup;
mod scan;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::{path::PathBuf, process::Command, sync::Arc};
use tokio::sync::OnceCell;

const INDEX: &str = include_str!("../web/index.html");

struct Args {
    path: PathBuf,
    port: u16,
    open: bool,
    min_size: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut path = None;
    let mut port = 7878u16;
    let mut open = true;
    let mut min_size = 1_048_576u64;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" | "-p" => {
                port = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--port needs a number")?;
            }
            "--min-size" => {
                min_size = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--min-size needs a number of bytes")?;
            }
            "--no-open" => open = false,
            "--help" | "-h" => {
                println!(
                    "dupehawk - fast disk usage explorer and duplicate finder\n\n\
                     USAGE:\n  dupehawk [PATH] [--port N] [--min-size BYTES] [--no-open]\n\n\
                     PATH defaults to the current directory. Files smaller than\n\
                     --min-size (default 1048576, i.e. 1 MiB) are ignored by the\n\
                     duplicate finder. Use --min-size 1 to include everything.\n\
                     The UI is served on 127.0.0.1 only, nothing leaves your machine.\n\
                     Deleted files go to the Recycle Bin."
                );
                std::process::exit(0);
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => path = Some(PathBuf::from(other)),
        }
    }
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let path = std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    // canonicalize on Windows yields \\?\ paths; strip so the UI shows normal ones.
    let s = path.to_string_lossy();
    let path = PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s));
    Ok(Args {
        path,
        port,
        open,
        min_size,
    })
}

struct App {
    scan: Arc<scan::Scan>,
    dups: OnceCell<Arc<dup::Report>>,
    token: String,
    host: String,
}

type Shared = Arc<App>;

/// Blocks DNS-rebinding: the Host header must be the loopback address we bound.
fn host_ok(app: &App, h: &HeaderMap) -> bool {
    h.get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == app.host)
}

/// State-changing calls also need the per-run token that only our own page knows.
fn token_ok(app: &App, h: &HeaderMap) -> bool {
    host_ok(app, h)
        && h.get("x-dupehawk-token")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == app.token)
}

fn forbidden() -> Response {
    (StatusCode::FORBIDDEN, "forbidden").into_response()
}

#[derive(Deserialize)]
struct DirQuery {
    path: Option<String>,
}

async fn index(State(app): State<Shared>, h: HeaderMap) -> Response {
    if !host_ok(&app, &h) {
        return forbidden();
    }
    Html(INDEX.replace("__TOKEN__", &app.token)).into_response()
}

async fn summary(State(app): State<Shared>, h: HeaderMap) -> Response {
    if !host_ok(&app, &h) {
        return forbidden();
    }
    Json(app.scan.summary()).into_response()
}

async fn dir(State(app): State<Shared>, h: HeaderMap, Query(q): Query<DirQuery>) -> Response {
    if !host_ok(&app, &h) {
        return forbidden();
    }
    let p = q
        .path
        .map(PathBuf::from)
        .unwrap_or_else(|| app.scan.root.clone());
    match app.scan.view(&p) {
        Some(v) => Json(v).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn report(app: &Shared) -> Arc<dup::Report> {
    app.dups
        .get_or_init(|| async {
            let scan = app.scan.clone();
            let r = tokio::task::spawn_blocking(move || dup::find(&scan.candidates))
                .await
                .expect("duplicate search panicked");
            Arc::new(r)
        })
        .await
        .clone()
}

async fn dup_progress(State(app): State<Shared>, h: HeaderMap) -> Response {
    if !host_ok(&app, &h) {
        return forbidden();
    }
    Json(dup::progress()).into_response()
}

async fn duplicates(State(app): State<Shared>, h: HeaderMap) -> Response {
    if !host_ok(&app, &h) {
        return forbidden();
    }
    let r = report(&app).await;
    Json(r.view()).into_response()
}

#[derive(Deserialize)]
struct DeleteReq {
    dry_run: bool,
    items: Vec<dup::Item>,
}

async fn delete(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(req): Json<DeleteReq>,
) -> Response {
    if !token_ok(&app, &h) {
        return forbidden();
    }
    let r = report(&app).await;
    let out = tokio::task::spawn_blocking(move || dup::delete(&r, req.items, req.dry_run))
        .await
        .expect("delete task panicked");
    match out {
        Ok(res) => Json(res).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

fn make_token() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("no system randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };

    eprintln!("Scanning {} ...", args.path.display());
    let root = args.path.clone();
    let min_size = args.min_size;
    let result = tokio::task::spawn_blocking(move || scan::scan(&root, min_size))
        .await
        .expect("scan thread panicked");
    let sum = result.summary();
    eprintln!(
        "Scanned {} files in {} folders ({}) in {:.2}s, {} unreadable",
        sum.files,
        sum.dirs,
        human(sum.size),
        result.elapsed.as_secs_f64(),
        sum.errors
    );
    if sum.cloud_files > 0 {
        eprintln!(
            "Skipped {} cloud-only files ({} not stored on this PC). They are never opened, so nothing is downloaded.",
            sum.cloud_files,
            human(sum.cloud_bytes)
        );
    }

    let addr = format!("127.0.0.1:{}", args.port);
    let app = Arc::new(App {
        scan: Arc::new(result),
        dups: OnceCell::new(),
        token: make_token(),
        host: addr.clone(),
    });
    let router = Router::new()
        .route("/", get(index))
        .route("/api/summary", get(summary))
        .route("/api/dir", get(dir))
        .route("/api/duplicates", get(duplicates))
        .route("/api/duplicates/progress", get(dup_progress))
        .route("/api/delete", post(delete))
        .with_state(app);

    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: cannot bind {addr}: {e} (try --port)");
            std::process::exit(1);
        }
    };
    let url = format!("http://{addr}");
    eprintln!("Open {url}  (Ctrl+C to quit)");
    if args.open {
        let _ = Command::new("cmd").args(["/C", "start", "", &url]).spawn();
    }
    axum::serve(listener, router).await.expect("server error");
}

fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}
