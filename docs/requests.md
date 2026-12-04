---
description: "Declare Warded routes to Axum handlers, read path captures, and see what a request carries on each protocol."
---

# Routes and requests

A route is a condition on the request and a destination. This page shows the parts you need to write
them for this server. [Warded's guides](https://viell-dev.github.io/slop-warded-router/) explain
every condition in full.

## Declaring routes

If the project does not have Serde yet, add it for the `Deserialize` derive:

```sh
cargo add serde --features derive
```

The checks also use the [shared example dependencies](./getting-started.md#about-the-examples).

```rust
use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::any,
};
use http_body_util::BodyExt;
use serde::Deserialize;
use tower::ServiceExt;
use warded_server::{
    Params,
    warded::{
        DefinitionError, Matcher, Router,
        matchers::{exact_path, get, head, path, post},
    },
};

#[derive(Deserialize)]
struct OrderParams {
    id: u64,
}

async fn list_orders() -> &'static str {
    "all orders"
}

async fn create_order(body: String) -> (StatusCode, String) {
    (StatusCode::CREATED, format!("created {body}"))
}

async fn show_order(Params(order): Params<OrderParams>) -> String {
    format!("order {}", order.id)
}

fn app() -> Result<axum::Router, DefinitionError> {
    let routes = Router::new()
        .route(
            get().or(head()).and(exact_path("/orders")),
            any(list_orders),
        )
        .route(post().and(exact_path("/orders")), any(create_order))
        .route(get().and(path("/orders/{id}")?), any(show_order));
    Ok(warded_server::app(routes))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    for (method, uri, status, text) in [
        ("GET", "/orders", StatusCode::OK, "all orders"),
        ("HEAD", "/orders", StatusCode::OK, ""),
        ("POST", "/orders", StatusCode::CREATED, "created tea"),
        ("GET", "/orders/7", StatusCode::OK, "order 7"),
        // Another spelling of the same path.
        ("GET", "/orders/", StatusCode::OK, "all orders"),
        // No route has these conditions.
        ("DELETE", "/orders/7", StatusCode::NOT_FOUND, ""),
        ("GET", "/Orders", StatusCode::NOT_FOUND, ""),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from("tea"))?;
        let response = app()?.oneshot(request).await?;
        assert_eq!(response.status(), status, "{method} {uri}");
        assert_eq!(response.into_body().collect().await?.to_bytes(), text);
    }

    // A capture that does not parse is the client's mistake.
    let request = Request::builder().uri("/orders/seven").body(Body::empty())?;
    let response = app()?.oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    Ok(())
}
```

- **Order matters.** The first route whose conditions all hold is selected, and its response is
  final. Put a fixed path above any pattern that would also match it.
- **`get()` does not include HEAD.** Write `get().or(head())` where clients should be able to ask
  for the head alone; Axum then leaves out the body.
- **Paths are exact, once folded.** `app` lets `/orders/` reach `/orders`, as [spellings of a
  path](#spellings-of-a-path) explains, but `/Orders` is another path. `path` fails when the
  pattern is wrong, so definition errors appear at start. Captures are written `{id}` and need
  `path`; `exact_path("/orders/{id}")` and `path("/orders/:id")` are literal text that nobody asks
  for.
- **Nothing selected is a 404.** For 405 responses, let an Axum method router handle the methods:
  `.route(exact_path("/orders"), axum::routing::get(list_orders).post(create_order))`.

## Destinations

A destination is any Tower service with Axum's request and response types. In practice it is one of:

| Destination                               | Use it for                                         |
| ----------------------------------------- | -------------------------------------------------- |
| `any(handler)`                            | One handler                                        |
| `any(handler).with_state(state)`          | One handler that uses `State`                      |
| `handler.into_service()`                  | One handler, whose [response to HEAD](./middleware.md#the-response-to-head) layers can change |
| `axum::routing::get(a).post(b)`           | One path with several methods, and a 405 for others |
| `axum::Router`                            | A whole Axum application, or a Tower service in one |

Inside handlers, use Axum's extractors. One differs: Axum's `Path` does not see Warded's captures,
so use `Params`. It takes a struct whose fields are the names in the pattern, also for a single
capture, and decodes the values. If the names differ, every request gets a 400.

`get` and `post` are conditions in `warded::matchers` and functions in `axum::routing`. Where you
need both, import one under another name, or write `axum::routing::get`.

## Spellings of a path

Warded compares paths exactly, as the client sent them. Before the routes see a request,
`warded_server::app` folds spellings of a path that mean the same into one, as web servers commonly
do, so a route for `/notes` also answers these:

| Rule                   | Sent             | Seen     |
| ---------------------- | ---------------- | -------- |
| `decode_unreserved`    | `/%6Eotes`       | `/notes` |
| `merge_slashes`        | `//notes`        | `/notes` |
| `resolve_dot_segments` | `/docs/../notes` | `/notes` |
| `trim_trailing_slash`  | `/notes/`        | `/notes` |

The rules apply in that order. Escapes of letters, digits, `-`, `.`, `_` and `~` are decoded, and
other escapes keep their meaning, written with upper-case digits: `%2f` becomes `%2F`, an escaped
slash inside one segment. Repeated slashes merge before dot segments resolve, so `/docs//..` is
`/`, as Go's `path.Clean` makes it. A `..` at the top is dropped, as browsers do. Letters keep
their case, because `/Notes` and `/notes` can name different things. The query stays as it was
sent. This is often called path normalization.

Routes, handlers and `Params` all see the folded path, so declare routes in the spelling that the
rules leave as it is: no slash at the end other than the path `/` itself, no `//`, no `.` or `..`
segments, letters, digits, `-`, `.`, `_` and `~` unescaped, and other escapes with upper-case
digits, as in `/caf%C3%A9`, unless the segment has a `%` that begins no escape. A route for
`/notes/` or `/caf%c3%a9` is never selected while the rules are on. To read the path as the client
sent it, use Axum's `OriginalUri`, which the router that `app` returns records as the request
enters it.

Middleware that you add to the router that `app` returns runs before the folding and sees the path
as the client sent it, and so do the logs of [`DefaultMiddleware`](./middleware.md). Middleware
that decides by the path, such as a guard for `/admin`, belongs on the destinations, or behind
`Paths::fold`, as [where to put a layer](./middleware.md#where-to-put-a-layer) shows; otherwise
`//admin` passes the guard and reaches the route for `/admin`. A destination that redirects to the
path with a slash at the end, as `ServeDir` does for a directory, needs `trim_trailing_slash` off,
or it receives its own redirect again. A [single-page app](./single-page-app.md) folds nothing,
because its API is an Axum application with paths of its own.

Each rule is a field of
[`Paths`](https://viell-dev.github.io/slop-warded-server/api/warded_server/struct.Paths.html). Turn
one off and pass the rules to `app_with`, or pass `Paths::exact()` for none:

```rust
use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::any,
};
use tower::ServiceExt;
use warded_server::{
    Paths,
    warded::{
        Matcher, Router,
        matchers::{exact_path, get},
    },
};

async fn status(app: axum::Router, uri: &str) -> Result<StatusCode, Box<dyn std::error::Error>> {
    let request = Request::builder().uri(uri).body(Body::empty())?;
    Ok(app.oneshot(request).await?.status())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let routes = || Router::new().route(get().and(exact_path("/notes")), any(|| async { "notes" }));

    let app = warded_server::app(routes());
    for uri in ["/notes", "/notes/", "//notes", "/%6Eotes", "/docs/../notes"] {
        assert_eq!(status(app.clone(), uri).await?, StatusCode::OK, "{uri}");
    }
    assert_eq!(status(app, "/Notes").await?, StatusCode::NOT_FOUND);

    // Everything but the slash at the end.
    let mut paths = Paths::default();
    paths.trim_trailing_slash = false;
    let app = warded_server::app_with(routes(), paths);
    assert_eq!(status(app.clone(), "//notes").await?, StatusCode::OK);
    assert_eq!(status(app, "/notes/").await?, StatusCode::NOT_FOUND);
    Ok(())
}
```

## What a request carries

Handlers and routes see the same things on every protocol:

| To learn                   | In a handler                                  | In a route                                         |
| -------------------------- | --------------------------------------------- | -------------------------------------------------- |
| The protocol               | `axum::http::Version`                         | `version(Version::HTTP_3)`                         |
| The client's address       | `ConnectInfo<SocketAddr>`                     | a [custom condition][custom], which cannot see it  |
| Whether it came over HTTPS | `Extension<TransportSecurity>`                | `secured()` and `unsecure()`                       |
| The client's languages     | the `Accept-Language` field                   | [negotiation][negotiation]                         |
| The host                   | see below                                     | a [host condition][host]                           |

```rust
use axum::{
    Extension,
    extract::ConnectInfo,
    http::Version,
    routing::any,
};
use std::net::SocketAddr;
use warded_server::warded::{Router, TransportSecurity, matchers::exact_path};

async fn describe(
    version: Version,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    Extension(security): Extension<TransportSecurity>,
) -> String {
    format!("{version:?} from {client}, {security:?}")
}

fn main() {
    let routes = Router::new().route(exact_path("/"), any(describe));
    let _app = warded_server::app(routes);
}
```

The security context is what the server saw: `Https` over TLS and QUIC, and `Unsecure` on the
cleartext listener. It never comes from a header.

The host is the one difference between protocols that a handler notices. HTTP/1.1 clients name it in
the `Host` field, and HTTP/2 and HTTP/3 clients mostly in the URI. Check `uri.host()` first, and
`Host` when there is none. An HTTP/1.0 or HTTP/2 request may name no host at all, which the
specifications allow, so a handler that needs one answers 400 itself. The two never name different hosts: the server refuses a request with several
`Host` fields, an invalid one, or one that names another host than the URI, and an HTTP/1.1
request without one.

## When a condition fails

A condition can be unable to decide. `warded_server::app` turns that into a response: 400 for a
malformed header that a route declared to be an error, and otherwise 500 with the reason in the log.
To choose other responses, use `HandleError` yourself as in [Warded's
guide](https://viell-dev.github.io/slop-warded-router/tower.html#map-errors-to-responses), and serve
the result. Such a service skips `app`, so it sees every path as it was sent, without the
[folding](#spellings-of-a-path) above.

[custom]: https://viell-dev.github.io/slop-warded-router/custom-matchers.html
[host]: https://viell-dev.github.io/slop-warded-router/custom-matchers.html#a-host-condition-with-match-fn
[negotiation]: https://viell-dev.github.io/slop-warded-router/negotiation.html
