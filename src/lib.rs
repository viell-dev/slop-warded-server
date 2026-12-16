//! A ready-wired server for HTTP/1.1, HTTP/2 and HTTP/3.
//!
//! [`Server`] runs one application over TLS on TCP and QUIC. An [`axum::Router`] or another
//! infallible Tower service is one:
//!
//! ```no_run
//! use axum::{Router, routing::get};
//! use warded_server::Server;
//!
//! #[tokio::main]
//! async fn main() -> Result<(), warded_server::Error> {
//!     let app = Router::new().route("/", get(|| async { "Hello" }));
//!     Server::from_env()?.serve(app).await
//! }
//! ```
//!
//! With the `warded` feature, which is on by default, `app` makes one of
//! [Warded](https://docs.rs/warded) routes, and folds spellings of a path that mean the same, such
//! as `/notes/` and `/notes`, into one before the routes see it.
//!
//! # Guides
//!
//! The [documentation site](https://viell-dev.github.io/slop-warded-server/) explains each task with
//! complete examples, by kind of project.
//!
//! # What a request carries
//!
//! Every request has these extensions, whichever protocol carried it:
//!
//! - [`ConnectInfo<SocketAddr>`](axum::extract::ConnectInfo), the client's address;
//! - with the `warded` feature, `warded::TransportSecurity`: `Https` over TLS or QUIC and
//!   `Unsecure` on the cleartext listener and the development address. Headers from a proxy are
//!   never trusted.
//!
//! HTTP/2 and HTTP/3 requests mostly have their host in the URI instead of a `Host` field. An
//! HTTP/1.0 or HTTP/2 request may name no host at all.
//!
//! Its head is well-formed: the server answers a request that the HTTP specifications call
//! malformed with a 400, or over HTTP/3 a stream error, before the application and its routes see
//! it. No field value begins or ends with a space or a tab, which HTTP/1.1 removes and HTTP/2 and
//! HTTP/3 rule out. A request has one `Host` field at most, which is a valid host, or empty over
//! HTTP/1 for a target without one, and HTTP/1.1 requests have one. When an HTTP/1 target names a
//! host, as in `GET http://example.com/ HTTP/1.1`, the field has that host. Over HTTP/2 and
//! HTTP/3, it names the same host as the URI.
//!
//! # Starting points
//!
//! Thin helpers over Axum, `tower-http` and `tracing-subscriber` set up what most projects need,
//! and stay out of the way of anything else:
//!
//! - [`Server::development`]: the application over plain HTTP for a browser on this computer,
//!   with pages that reload when the server restarts.
//! - [`init_logging`]: logging to the terminal, as `RUST_LOG` says.
//! - [`DefaultMiddleware`]: logging of requests, compression and a 500 for panics.
//! - [`StaticFiles`] and [`SinglePageApp`]: files from a directory.
//!
//! # Features
//!
//! All are enabled by default:
//!
//! - `files`: `StaticFiles` and, with `warded`, `SinglePageApp`.
//! - `http3`: HTTP/3 over QUIC. The underlying [`h3`](https://github.com/hyperium/h3) library is
//!   experimental and has
//!   [known weaknesses](https://viell-dev.github.io/slop-warded-server/limits.html#http-3).
//! - `logging`: `init_logging`.
//! - `middleware`: `DefaultMiddleware`.
//! - `self-signed`: `Tls::self_signed`, and the certificate that `Server::from_env` generates, for
//!   development.
//! - `warded`: `app`, `app_with`, `Params`, `Paths` and the security context.
//!
//! # Re-exports
//!
//! With the `warded` feature, `warded_server::warded` is the Warded that the server tells about
//! the connection. Import Warded from there: a dependency on another version would be a separate
//! library to Rust, whose `secured()` condition does not see what the server knows.
//!
//! `warded_server::axum` is the Axum 0.8 that the server is built with, so that its types can be
//! named. It carries only the Axum features that this crate's own dependency enables, which
//! leaves out most of them, such as `json`, `query`, `form` and `ws`. Depend on `axum` 0.8
//! yourself, as the guides do; Cargo then builds one Axum with the features of both.
//!
// On docs.rs, which builds with nightly Rust, each item names the feature it needs.
#![cfg_attr(docsrs, feature(doc_cfg))]
// The helpers' links lead to the features where a feature removes them.
#![cfg_attr(feature = "logging", doc = "[`init_logging`]: crate::init_logging")]
#![cfg_attr(not(feature = "logging"), doc = "[`init_logging`]: #features")]
#![cfg_attr(
    feature = "middleware",
    doc = "[`DefaultMiddleware`]: crate::DefaultMiddleware"
)]
#![cfg_attr(not(feature = "middleware"), doc = "[`DefaultMiddleware`]: #features")]
#![cfg_attr(feature = "files", doc = "[`StaticFiles`]: crate::StaticFiles")]
#![cfg_attr(not(feature = "files"), doc = "[`StaticFiles`]: #features")]
#![cfg_attr(
    all(feature = "files", feature = "warded"),
    doc = "[`SinglePageApp`]: crate::SinglePageApp"
)]
#![cfg_attr(
    not(all(feature = "files", feature = "warded")),
    doc = "[`SinglePageApp`]: #features"
)]

#[cfg(all(feature = "http3", panic = "abort"))]
compile_error!(
    "the `http3` feature needs `panic = \"unwind\"`: h3 is experimental and has panicked at what \
     clients send (https://github.com/hyperium/h3/issues/386), and aborting would stop the \
     whole server"
);

mod context;
mod development;
mod env;
mod error;
mod fields;
#[cfg(feature = "files")]
mod files;
#[cfg(feature = "http3")]
mod http3;
mod limits;
mod linger;
mod listener;
#[cfg(feature = "logging")]
mod logging;
#[cfg(feature = "middleware")]
mod middleware;
#[cfg(feature = "warded")]
mod paths;
mod preface;
mod redirect;
#[cfg(feature = "warded")]
mod routes;
mod server;
mod signal;
mod tcp;
mod tls;

pub use axum;
#[cfg(feature = "warded")]
pub use warded;

pub use error::Error;
#[cfg(all(feature = "files", feature = "warded"))]
pub use files::SinglePageApp;
#[cfg(feature = "files")]
pub use files::StaticFiles;
pub use limits::Limits;
#[cfg(feature = "logging")]
pub use logging::init_logging;
#[cfg(feature = "middleware")]
pub use middleware::DefaultMiddleware;
#[cfg(feature = "warded")]
pub use paths::Paths;
#[cfg(feature = "warded")]
pub use routes::{Params, ParamsRejection, app, app_with};
pub use server::{BoundServer, Server};
pub use signal::{reload_on_hangup, shutdown_signal};
pub use tls::Tls;

#[cfg(all(doctest, feature = "warded"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
