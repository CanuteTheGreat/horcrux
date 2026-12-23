//! The shared design kit (`ui-kit/kit.css`), served without a session so the sign-in page can use it. The same file is
//! vendored by Patronus (pin file there); edit it only in the Horcrux repo's `ui-kit/`.

use crate::AppState;
use axum::{
    http::header,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::sync::Arc;

const KIT_CSS: &str = include_str!("../../../ui-kit/kit.css");

pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new().route("/ui-kit/kit.css", get(css))
}

async fn css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        KIT_CSS,
    )
        .into_response()
}
