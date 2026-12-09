mod scan;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::Html,
    routing::get,
};
use serde::Deserialize;
use std::{path::PathBuf, process::Command, sync::Arc};

const INDEX: &str = include_str!("../web/index.html");

struct Args {
    path: PathBuf,
    port: u16,
    open: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut path = None;
    let mut port = 7878u16;
    let mut open = true;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" | "-p" => {
                port = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--port needs a number")?;
            }
            "--no-open" => open = false,
            "--help" | "-h" => {
                println!(
                    "dupehawk - fast disk usage explorer and duplicate finder\n\n\
                     USAGE:\n  dupehawk [PATH] [--port N] [--no-open]\n\n\
                     PATH defaults to the current directory. The UI is served on\n\
                     127.0.0.1 only, nothing leaves your machine."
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
    Ok(Args { path, port, open })
}

#[derive(Deserialize)]
struct DirQuery {
    path: Option<String>,
}

async fn index() -> Html<&'static str> {
    Html(INDEX)
}

async fn summary(State(s): State<Arc<scan::Scan>>) -> Json<scan::Summary> {
    Json(s.summary())
}

async fn dir(
    State(s): State<Arc<scan::Scan>>,
    Query(q): Query<DirQuery>,
) -> Result<Json<scan::DirView>, StatusCode> {
    let p = q.path.map(PathBuf::from).unwrap_or_else(|| s.root.clone());
    s.view(&p).map(Json).ok_or(StatusCode::NOT_FOUND)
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
    let result = tokio::task::spawn_blocking(move || scan::scan(&root))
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

    let state = Arc::new(result);
    let app = Router::new()
        .route("/", get(index))
        .route("/api/summary", get(summary))
        .route("/api/dir", get(dir))
        .with_state(state);

    let addr = format!("127.0.0.1:{}", args.port);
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
    axum::serve(listener, app).await.expect("server error");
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
