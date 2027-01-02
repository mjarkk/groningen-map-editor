//! Addresses of the server, and what is the same for all of them.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use shared::api::{Claim, Code, Failure, Sha, TileState};
use shared::signs::LARGEST_DESIGN;
use tower_http::compression::CompressionLayer;

use crate::app::{App, Token};
use crate::{blobs, feedback, page, people, presence, sign, signs, tiles};

/// Enough for every request but a publication, which names all files of its tiles.
const LARGEST_BODY: usize = 64 << 10;
const LARGEST_PUBLICATION: usize = 8 << 20;
/// 64 agents with the longest texts, written in the longest way.
const LARGEST_PRESENCE: usize = 256 << 10;
/// A design may be sent with more space and escapes than it is stored with.
const LARGEST_SIGN: usize = 2 * LARGEST_DESIGN;

pub type Answer<T> = Result<Json<T>, Fault>;

pub fn router(app: App) -> Router {
    let api = Router::new()
        .route("/me", get(people::me))
        .route("/tiles", get(tiles::list))
        .route("/tiles/{tile}/versions", get(tiles::versions))
        .route("/claims", post(tiles::claim))
        .route("/claims/release", post(tiles::release))
        .route("/downloads", post(blobs::downloads))
        .route("/uploads", post(blobs::uploads))
        .route(
            "/publish",
            post(tiles::publish).layer(DefaultBodyLimit::max(LARGEST_PUBLICATION)),
        )
        .route(
            "/presence",
            get(presence::look)
                .post(presence::tell)
                .layer(DefaultBodyLimit::max(LARGEST_PRESENCE)),
        )
        .route("/restore", post(tiles::restore))
        .route("/feedback", get(feedback::list).post(feedback::add))
        .route("/feedback/{id}/resolve", post(feedback::resolve))
        .route("/feedback/{id}/delete", post(feedback::delete))
        .route("/signs", get(signs::list))
        .route(
            "/signs/{name}",
            put(signs::save).layer(DefaultBodyLimit::max(LARGEST_SIGN)),
        )
        .route("/signs/{name}/retire", post(signs::retire))
        .route("/signs/{name}/versions", get(signs::versions))
        .route("/people", get(people::list).post(people::add))
        .route("/people/{name}/token", post(people::renew_token))
        .route("/people/{name}", put(people::set_role))
        .route("/people/{name}", delete(people::remove))
        .fallback(unknown)
        .method_not_allowed_fallback(wrong_method)
        .layer(DefaultBodyLimit::max(LARGEST_BODY));
    let texts = Router::new()
        .nest("/api/v1", api)
        .route("/", get(page::start))
        .route("/checklist.md", get(page::checklist))
        .route("/{*path}", get(page::file))
        .method_not_allowed_fallback(wrong_method)
        .layer(CompressionLayer::new());
    // Files are compressed already, and who downloads them needs their length.
    Router::new()
        .merge(texts)
        .route("/blobs/{sha}", get(blobs::give).put(blobs::take))
        .route("/health", get(health))
        .method_not_allowed_fallback(wrong_method)
        .layer(from_fn_with_state(app.clone(), protect))
        .with_state(app)
}

/// For whoever watches over the server: it answers and its database works.
async fn health(State(app): State<App>) -> Result<&'static str, Fault> {
    app.change(|tx, _| Ok(tx.query_row("SELECT 1 FROM settings", [], |_| Ok("ok\n"))?))
        .await
}

async fn unknown() -> Fault {
    Fault::not_found("There is nothing at this address.")
}

async fn wrong_method() -> Fault {
    Fault {
        status: StatusCode::METHOD_NOT_ALLOWED,
        ..Fault::bad_request("This address does not work with this method.")
    }
}

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
    img-src 'self' https://tile.openstreetmap.org; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

async fn protect(State(app): State<App>, request: Request, next: Next) -> Response {
    let mut answer = next.run(request).await;
    let headers = answer.headers_mut();
    let mut set = |name, value| {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    };
    set(header::CONTENT_SECURITY_POLICY, POLICY);
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::X_FRAME_OPTIONS, "DENY");
    // OpenStreetMap wants to know which site shows its pictures.
    set(header::REFERRER_POLICY, "strict-origin-when-cross-origin");
    set(header::CACHE_CONTROL, "no-store");
    if app.https {
        set(header::STRICT_TRANSPORT_SECURITY, "max-age=31536000");
    }
    answer
}

/// JSON that somebody sent.
pub struct Content<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for Content<T> {
    type Rejection = Fault;

    async fn from_request(request: Request, state: &S) -> Result<Self, Fault> {
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|e| match e {
                BytesRejection::FailedToBufferBody(e) if e.status() == 413 => {
                    Fault::new(Code::TooLarge, "This request is too large.".into())
                }
                _ => Fault::bad_request("The request was broken off."),
            })?;
        serde_json::from_slice(&bytes)
            .map(Self)
            .map_err(|e| Fault::bad_request(format!("The request is not right: {e}.")))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Token {
    type Rejection = Fault;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Fault> {
        let text = parts.headers.get(header::AUTHORIZATION);
        let (scheme, token) = text
            .and_then(|v| v.to_str().ok()?.split_once(' '))
            .ok_or_else(Fault::no_access)?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return Err(Fault::no_access());
        }
        Ok(Self(sign::sha256(token.trim().as_bytes())))
    }
}

/// Why a request was refused.
#[derive(Debug)]
pub struct Fault {
    pub status: StatusCode,
    pub failure: Box<Failure>,
}

impl Fault {
    pub fn new(code: Code, error: String) -> Self {
        let status = match code {
            Code::BadRequest => StatusCode::BAD_REQUEST,
            Code::NoAccess => StatusCode::UNAUTHORIZED,
            Code::NotAllowed => StatusCode::FORBIDDEN,
            Code::NotFound => StatusCode::NOT_FOUND,
            Code::Taken | Code::TooMany | Code::NotYours | Code::Outdated | Code::MissingBlobs => {
                StatusCode::CONFLICT
            }
            Code::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Code::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let failure = Box::new(Failure {
            error,
            code,
            taken: Vec::new(),
            tiles: Vec::new(),
            missing: Vec::new(),
        });
        Self { status, failure }
    }

    pub fn bad_request(error: impl Into<String>) -> Self {
        Self::new(Code::BadRequest, error.into())
    }

    pub fn no_access() -> Self {
        let error = "This token is not known here (any more). Ask an admin for a new one.";
        Self::new(Code::NoAccess, error.into())
    }

    pub fn not_allowed(error: impl Into<String>) -> Self {
        Self::new(Code::NotAllowed, error.into())
    }

    pub fn not_found(error: impl Into<String>) -> Self {
        Self::new(Code::NotFound, error.into())
    }

    pub fn missing_blobs(missing: Vec<Sha>) -> Self {
        let error = format!(
            "{} files are not in the storage. Upload them, then publish again.",
            missing.len()
        );
        Self::new(Code::MissingBlobs, error).missing(missing)
    }

    /// The reason goes to the log only.
    pub fn internal(reason: &dyn std::fmt::Display) -> Self {
        eprintln!("failed: {reason}");
        Self::new(Code::Failed, "Something went wrong on the server.".into())
    }

    pub fn storage(reason: &str) -> Self {
        eprintln!("storage: {reason}");
        let error = "The storage does not answer as it should. Try again in a minute.";
        Self::new(Code::Failed, error.into())
    }

    pub fn taken(mut self, taken: Vec<Claim>) -> Self {
        self.failure.taken = taken;
        self
    }

    pub fn tiles(mut self, tiles: Vec<TileState>) -> Self {
        self.failure.tiles = tiles;
        self
    }

    pub fn missing(mut self, missing: Vec<Sha>) -> Self {
        self.failure.missing = missing;
        self
    }
}

impl From<rusqlite::Error> for Fault {
    fn from(e: rusqlite::Error) -> Self {
        Self::internal(&e)
    }
}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        (self.status, Json(self.failure)).into_response()
    }
}
