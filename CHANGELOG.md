# Changelog

Versions follow [Semantic Versioning](https://semver.org). Any prerelease may break compatibility.

## 0.1.0-beta.3 - 2026-12-17

Closes two ways in which a request head got past the server's checks, and lets an HTTP/2 connection
begin in pieces with the newest hyper-util. Updating from 0.1.0-beta.2 needs no code changes.

- **HTTP/3 refuses malformed pseudo-header fields**, which are repeated or come after other fields,
  as HTTP/2 does. This comes with h3 0.0.9. Before, the last of several `:path` fields, for
  instance, was the one that routes saw. A connection on which many request heads never arrived is
  no longer shut down, because h3 now forgets them.
- **`Limits::head_bytes` holds over HTTP/1.1**
  ([#73](https://github.com/viell-dev/slop-warded-server/issues/73)). A head of up to about twice
  the limit could reach the application, depending on the limit and on what the connection carried
  before. It gets a 431 now, as over the other protocols. The head is measured once it is parsed,
  so whitespace around field values, for instance, does not count.
- **An HTTP/2 connection can begin in pieces again with hyper-util 0.1.22**
  ([#76](https://github.com/viell-dev/slop-warded-server/issues/76)), which a new project or
  `cargo update` brings. Where the network divided the first 24 bytes of a connection, the client
  could get an HTTP/1.1 400, and a connection that was still beginning when the server was asked to
  stop could hold it up and still make requests.

## 0.1.0-beta.2 - 2026-12-11

Moves to the first stable Warded, and lets a program that binds its ports first use the built-in
signals. Updating from 0.1.0-beta.1 needs no code changes, unless the project names Warded's
release candidate itself: change that requirement to `warded = "0.1"`.

- **Warded 0.1.0**, its first stable release, in place of 0.1.0-rc.1, whose source it shares apart
  from the version ([#57](https://github.com/viell-dev/slop-warded-server/issues/57)). The server
  requires `0.1.0` rather than exactly `=0.1.0-rc.1`, so `cargo update` brings Warded's 0.1.x fixes,
  and a project's own `warded = "0.1"` dependency is the same library as `warded_server::warded`.
- **`BoundServer::serve`** serves what `Server::bind` bound until the process is asked to stop, as
  `Server::serve` does. A program that binds first, to read the addresses for instance, no longer
  has to rebuild the signals with `serve_until`, which could not end the grace period on a second
  Ctrl+C ([#54](https://github.com/viell-dev/slop-warded-server/issues/54)).
- **`Limits` can be compared** with `==`, and docs.rs names the Cargo feature that an item needs.
- **The redirect to HTTPS keeps raw UTF-8 in a path or query** with `http` 1.6, which refuses it in
  a header value made from a string. Such a request, which a client should have percent-encoded,
  got a 400 that said it named no valid host.

## 0.1.0-beta.1 - 2026-12-04

The first beta: the features agreed for 0.1.0 are complete
([#24](https://github.com/viell-dev/slop-warded-server/issues/24)), and work turns to fixes. From
this release, Warded Server is also on [crates.io](https://crates.io/crates/warded-server) as
`warded-server`, with its API reference on [docs.rs](https://docs.rs/warded-server)
([#9](https://github.com/viell-dev/slop-warded-server/issues/9)). Paths that differ only in their
spelling reach the same route, the API is settled after a review of it as a whole, and requests and
responses that differed between the protocols are fixed, as found by the request-head suite that
tests Effect Schema HTTP and Warded against each other. The server moves to Warded's release
candidate.

- **`app` folds spellings of a path into one**
  ([#47](https://github.com/viell-dev/slop-warded-server/issues/47)) before the routes see it, as
  web servers commonly do: `/notes/`, `//notes`, `/%6Eotes` and `/docs/../notes` reach a route for
  `/notes`. Each rule of the new `Paths` (`decode_unreserved`, `merge_slashes`,
  `resolve_dot_segments` and `trim_trailing_slash`) is on by default; turn rules off with the new
  `app_with`, or keep every path as it was sent with `Paths::exact()`. Letter case and the query are
  never changed, and escapes of other characters, such as `%2F`, keep their meaning, written with
  upper-case digits.
  What changes for an application:
  - Routes declared in another spelling, such as `exact_path("/notes/")` or
    `exact_path("/caf%c3%a9")`, are no longer selected while the rules are on.
  - Middleware on the router that `app` returns, and the logs of `DefaultMiddleware`, still see the
    path as it was sent. Middleware there that decides by the path must move to the destinations
    or run behind the new `Paths::fold`, or `//admin` passes a guard for `/admin`.
  - A destination that redirects to the path with a slash, such as `ServeDir` for a directory,
    receives its own redirect again unless `trim_trailing_slash` is off.
  - `SinglePageApp` keeps every path as it was sent, since its API is an Axum application with
    paths of its own.
- **Responses that do not have their declared `Content-Length` fail** on every protocol, as
  responses whose content fails do: HTTP/1.1 closes the connection, and HTTP/2 and HTTP/3 reset
  the stream. HTTP/2 sent the part as a complete response, and HTTP/1.1 cut off what was longer
  ([#44](https://github.com/viell-dev/slop-warded-server/issues/44)). The log warns with `the
  application's content does not have its declared Content-Length`. Over HTTP/1, which sends
  nothing after a length of 0, such content is read before the head, and the response is a 500 if
  the content is not empty or fails. A body that has ended counts as empty, whatever length it
  declares. Over HTTP/1.0, an application's `Transfer-Encoding` is left out, as HTTP/1.0 has no
  chunks, and the content is checked as without it: Hyper framed it by its size hint, unchecked.
- **A `:path` of only a query**, such as `?q=1`, is refused over HTTP/2 and HTTP/3 with `the
  request target has no path`, as over HTTP/1.1. It reached the routes as `/`
  ([#39](https://github.com/viell-dev/slop-warded-server/issues/39)).
- **A `:protocol` field over HTTP/3** is refused with `H3_MESSAGE_ERROR`, as over HTTP/2. The server
  offers no extended CONNECT, and h3 gave the routes a plain request
  ([#42](https://github.com/viell-dev/slop-warded-server/issues/42)).
- **Repeated equal `Content-Length` fields of a request become one** over HTTP/2 and HTTP/3, as over
  HTTP/1.1 ([#41](https://github.com/viell-dev/slop-warded-server/issues/41)). Fields with the same
  value, such as `5` and `05`, count as equal in responses too, as Hyper and h2 compare them.
- **An empty `Cookie` field is left out** when split cookies are joined, so the joined field does not
  end with `; ` ([#40](https://github.com/viell-dev/slop-warded-server/issues/40)).
- [Limits](https://viell-dev.github.io/slop-warded-server/limits.html) names what the libraries hide
  from the server: an h3 `:status` field in a request, and a `:path` of only a fragment. It says that
  HTTP/2 refuses a head of exactly `head_bytes`, and when h2 ends a connection for a far larger one
  ([#43](https://github.com/viell-dev/slop-warded-server/issues/43)).
- `limits.md` says that obtaining certificates is not planned
  ([#4](https://github.com/viell-dev/slop-warded-server/issues/4)).
- **Warded 0.1.0-rc.1**, the release candidate of its first stable release, in place of
  0.1.0-beta.5, also as `warded_server::warded`. Its 0.1.0-beta.6 renamed `param_pair` to
  `param_any_eq`, and its `param_eq` now matches only a key that occurs once. Warded's
  [changelog](https://github.com/viell-dev/slop-warded-router/blob/main/CHANGELOG.md) and
  [upgrading guide](https://viell-dev.github.io/slop-warded-router/upgrading.html) show the changes.

The API is settled for the beta, after a review of it as a whole
([#50](https://github.com/viell-dev/slop-warded-server/issues/50)):

- **`Error` names no type of rustls, rcgen or `rustls-pki-types`**, so that a release can move to
  new versions of them. Their reasons are boxed in the `source` fields, with the same messages.
  Every variant is a struct variant that can gain fields, so match it with `..`:
  `Error::Certificate(_)` is now `Error::Certificate { .. }`. `Error::Development` is now
  `Error::DevelopmentAddress`, which tells it apart from the development certificate.
- **`ParamsRejection::Invalid`** is a struct variant with a `reason` field, which can gain fields:
  match it with `Invalid { .. }`.
- **Renamed:** `shutdown()` is now `shutdown_signal()`, which says that it waits for the signal and
  stops nothing by itself, and `Tls::pem_files` is now `Tls::from_pem_files`.
- **`Server::tls`** gives the certificate of a server, also one that `Server::from_env` read, so
  that a program with `serve_until` can spawn `reload_on_hangup` with it or call `Tls::reload`.
  Without it, such a program could not reload, and `SIGHUP` ended it.
- **`warded_server::axum`** carries only the Axum features that the server enables, which the API
  reference now says; its examples import `axum` directly, as the guides do. The guide for
  [existing Axum applications](https://viell-dev.github.io/slop-warded-server/existing-axum.html)
  says that they need Axum 0.8, and troubleshooting names the errors of another version.
- [Versions](https://viell-dev.github.io/slop-warded-server/versions.html) says what a compatible
  release keeps: the API with the Axum 0.8, Tower 0.5, serde 1 and Warded 0.1 types that it names,
  the features, the `WARDED_*` variables, what a request carries, and the defaults. Text for people,
  `Debug` output and the libraries that the API does not name can change.
- The `hello` example starts logging with `init_logging` and imports Warded from `warded_server`,
  as the templates do. The certificate guide logs why a reload failed, with `?error`.

## 0.1.0-alpha.3 - 2026-11-26

New projects start in a browser and come with a guide for beginners, and requests that HTTP calls
malformed no longer reach the application. This is still an alpha, not for the open internet; see
the [known weaknesses](https://viell-dev.github.io/slop-warded-server/limits.html).

New projects open in a browser at once, and their code holds no wiring
([#18](https://github.com/viell-dev/slop-warded-server/issues/18)).

- **Guides for each template**, from the first start to the first changes, a glossary, and a
  comparison of where to host a Vite build.
- **A development address:** `Server::development` or `WARDED_DEV_ADDR` also serves the application
  over plain HTTP on a loopback address, for a browser on this computer without a certificate.
  Other addresses are refused, because nothing on it is encrypted. Browsers use HTTP/1.1 there, and
  Warded's `secured()` does not hold. Its HTML pages reload by themselves when the server restarts,
  unless `live_reload(false)` turns that off; while they do, its responses are not compressed. See
  [configuration](https://viell-dev.github.io/slop-warded-server/configuration.html#the-development-address).
- **The development address answers only this computer's browser:** a 403 for requests for another
  host than a loopback address, `localhost` or a name below `.localhost` (against DNS rebinding),
  for those that the browser marks as made by another site, except to open a page, and for changes
  and WebSockets from an origin that is not on this computer.
  - Other IP addresses, such as `0.0.0.0` and `[::ffff:127.0.0.1]`, get the 403 for the host as
    well. Browsers send no Fetch Metadata to them, so a page on another site could make the
    application answer requests through `http://0.0.0.0:3000`.
  - A request that the browser marks as `Sec-Fetch-Site: same-origin` has its origin accepted, so
    that a site's own form under `Referrer-Policy: no-referrer`, which Chromium sends with
    `Origin: null`, is not refused.
- The log says what to open, such as `open http://127.0.0.1:3000/ in a browser`. The `serving` line
  has a `development` field.
- **Helpers**, over `tracing-subscriber`, `tower-http` and Axum, behind new default features:
  `init_logging` (`logging`), `DefaultMiddleware` with tracing, compression and a 500 for panics
  (`middleware`), and `StaticFiles` and `SinglePageApp` (`files`). With all three, the library
  depends on 26 more crates, as `cargo tree -e normal` counts them on Linux.
  - `StaticFiles` serves files, and no directories: a path to one is a 404, with or without a slash
    at the end. `ServeDir`'s redirect to the path with a slash left out the prefix.
- `Error::Development` reports a development address that is not loopback.
- **Templates:** each sets `WARDED_DEV_ADDR=127.0.0.1:3000` in `.cargo/config.toml`, for
  `cargo run`, and uses the helpers in place of its own wiring. Their READMEs show how
  [bacon](https://dystroy.org/bacon/) restarts the server after each change.
  - `api` answers `GET /` with a list of its endpoints.
  - `website` is a small site: a menu, three pages, a contact form that the server checks and that
    redirects after success, pages for a 404 and a 500, an icon, and a `bacon.toml`. The page in two
    languages moved to the [website guide](https://viell-dev.github.io/slop-warded-server/website.html#languages).
  - Projects from earlier templates keep working. To take the new start into one, add the
    `.cargo/config.toml` of its template.
- The [HTTP/3 page](https://viell-dev.github.io/slop-warded-server/http3.html#in-browsers) starts
  Chromium for `127.0.0.1`, since a forced QUIC connection to `localhost` can fail on `::1`
  ([#36](https://github.com/viell-dev/slop-warded-server/issues/36)).

Requests and responses keep the rules of HTTP, so that the application and its routes see the same
request on every protocol, and clients get the true length of a response. Requests that the
specifications call malformed no longer reach the application: they get a 400, which says why, and
over HTTP/3 a stream error with `H3_MESSAGE_ERROR`.

- **Whitespace around a field value**, such as `x-tenant: acme<TAB>`, is refused over HTTP/2 and
  HTTP/3. HTTP/1.1 removes it, as before
  ([#25](https://github.com/viell-dev/slop-warded-server/issues/25)).
- **The host:** a request with several `Host` fields or an invalid one is refused, and so is an
  HTTP/1.1 request without one
  ([#27](https://github.com/viell-dev/slop-warded-server/issues/27)). HTTP/1.0 needs none, and an
  empty one says that the target has no host. When an HTTP/1 target names a host, as a proxy's
  `GET http://example.com/ HTTP/1.1` does, the `Host` field that the application sees has that
  host, and its own `Host` field still has to be valid. Over HTTP/2 and HTTP/3, a `Host` field has
  to name the host of `:authority`. A target with user information or without a host, such as
  `user@example.com` or `:80`, is refused on every protocol.
- **Response lengths** ([#28](https://github.com/viell-dev/slop-warded-server/issues/28)): a
  `Content-Length` that the application set for content of known length, and that was not its
  length, made debug builds panic over HTTP/1.1, with no response, and release builds send the
  false length. The length of the content now replaces it, and the log warns. Over HTTP/1.1, a
  `Transfer-Encoding` that the application sets frames the content instead, with its trailers and
  codings, and a `Content-Length` beside it goes, such as Axum's handlers add: Hyper closed the
  connection over both without a response. HTTP/2 and HTTP/3 have no `Transfer-Encoding`, and the
  length applies. Repeated equal `Content-Length` fields become one, where HTTP/1.1 sent no
  response to HEAD. Invalid ones for content of unknown length go, with a warning. A 101 that
  upgrades an HTTP/1.1 connection, and a successful response to CONNECT, lose their content and the
  fields that would frame it, which made Hyper panic or close the connection.
- **Statuses without content** ([#33](https://github.com/viell-dev/slop-warded-server/issues/33)):
  an informational status, such as 103, as the final response gets a 500 on every protocol, and the
  log says `the application responded with an informational status`. HTTP/2 reset the stream, and
  HTTP/1.1 closed the connection after its 500; HTTP/3 answered 500 already. A 101 still upgrades an
  HTTP/1.1 connection. The response to HEAD on a 205 has `content-length: 0`, as for GET, and not a
  length that the application declared.

## 0.1.0-alpha.2 - 2026-11-25

HTTP/3 no longer lets a client fill the memory, and fewer responses are lost. The server is still not
for the open internet: this is an alpha, and HTTP/3 rests on an experimental library with
[known weaknesses](https://viell-dev.github.io/slop-warded-server/limits.html#http-3).

- **Security:** what an HTTP/3 client can make the server hold in memory is bounded
  ([#3](https://github.com/viell-dev/slop-warded-server/issues/3)). Frames that declare too much are
  refused before they arrive, and a connection has at most 10 MB that handlers have not read yet.
  [Limits](https://viell-dev.github.io/slop-warded-server/limits.html#connections) adds it up.
- HTTP/3 clients such as Chromium and curl get the response to an upload that the handler does not
  read ([#15](https://github.com/viell-dev/slop-warded-server/issues/15)). The rest of the upload is
  discarded, until the client has been silent for five seconds or for 30 seconds, and a shutdown waits
  for that within its grace period, as it does for bodies that the application still has.
- Over HTTP/3, a client that need not send the rest of a body is told so with a code that says why.
- On Linux, UDP receive offload is turned off for HTTP/3, because of the memory that it can take. Fast
  uploads are somewhat slower.
- HTTP/3 request bodies may contain empty DATA frames.
- `Limits::head_bytes` can be at most 512 KiB.
- The [deployment guide](https://viell-dev.github.io/slop-warded-server/deployment.html) shows how an
  application can trust a proxy that ends TLS.
- A response over TCP is no longer cut off when the client sends something as the connection closes,
  which HTTP/2 clients do at a shutdown
  ([#10](https://github.com/viell-dev/slop-warded-server/issues/10)). The server waits for the client
  to close, so a connection can keep its place among `Limits::connections` for up to 30 seconds more,
  and a shutdown can take five seconds longer.
- Port 0 finds a port that is free for TCP and UDP also where Windows reserves many of one of them.
- **Templates:** pages of the `website` template answer HEAD with the head of the compressed response
  that GET gets ([#7](https://github.com/viell-dev/slop-warded-server/issues/7)). In a project made
  from it, replace `any(handler)` by `handler.into_service()`; see
  [middleware](https://viell-dev.github.io/slop-warded-server/middleware.html#the-response-to-head).

## 0.1.0-alpha.1 - 2026-11-25

The first version, for trying it out. It is not for the open internet: HTTP/3 has
[known weaknesses](https://viell-dev.github.io/slop-warded-server/limits.html#http-3).

- **A library** that serves Warded routes, an Axum application or another Tower service over HTTP/1.1,
  HTTP/2 and HTTP/3, with certificate reload, graceful shutdown, limits, and settings from the
  environment.
- **Templates** for `cargo-generate`: `minimal`, `api` and `website`.
- **A [documentation site](https://viell-dev.github.io/slop-warded-server/)** with guides for each kind
  of project.
