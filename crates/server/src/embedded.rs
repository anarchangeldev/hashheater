//! The built dashboard (`ui/dist`) baked into the binary. Behind the
//! `embed-ui` feature so plain Rust builds don't need Node.

use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../ui/dist"]
struct Assets;

pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    // Unknown paths fall back to index.html (client-side routing).
    let Some((file, name)) =
        Assets::get(path).map(|f| (f, path)).or_else(|| Assets::get("index.html").map(|f| (f, "index.html")))
    else {
        return (StatusCode::NOT_FOUND, "dashboard missing from this build").into_response();
    };
    let mime = file.metadata.mimetype().to_owned();
    let cache = if name.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache.to_owned())], file.data).into_response()
}
