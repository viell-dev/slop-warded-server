---
description: "Create a project from a template, or add the server to one you have, and reach it over HTTP/1.1, HTTP/2 and HTTP/3."
---

# Getting started

Warded Server is a library that runs your application over HTTP/1.1, HTTP/2 and HTTP/3. You write
routes and handlers; it takes care of listening, TLS, QUIC, shutdown and limits. Templates give you
a working project to start from.

## What you need

- Rust 1.99.1 or later, from [rustup](https://rustup.rs).
- A C compiler, for the cryptography library. On Windows the Visual Studio build tools that Rust
  uses include one. On Debian and Ubuntu, install `build-essential`.
- [cargo-generate](https://cargo-generate.github.io/cargo-generate/installation.html) 0.26 or later,
  to use the templates:

```sh
cargo install cargo-generate --locked
```

### Shell and curl

The commands use Bash, or Git Bash on Windows. For the curl commands, PowerShell 7.3 or later
also works with its default argument handling. There, `curl` runs `curl.exe`. Use Git Bash if
you normally use Windows PowerShell 5.1 or Command Prompt. In 5.1, `curl` is an alias for
`Invoke-WebRequest`. Command Prompt handles the examples' JSON quotes differently.
The [curl that comes with Windows](https://curl.se/windows/microsoft.html) supports
neither `--http2` nor `--http3-only`. Check `curl --version` for `HTTP2` or `HTTP3` in Features.

In PowerShell, set an environment variable before running Cargo. For example, for
`RUST_LOG=debug cargo run`, use:

```powershell
$env:RUST_LOG = "debug"
cargo run
```

The value lasts for the shell session. Use `Remove-Item Env:RUST_LOG` to remove it. To override
the address in `.cargo/config.toml` and turn it off, set `$env:WARDED_DEV_ADDR = ""` in
PowerShell 7.5 or later, then run `cargo run`. Removing the variable lets Cargo use its
configured value again. In earlier versions, run `WARDED_DEV_ADDR= cargo run` in Git Bash.

## Create a project

```sh
cargo generate viell-dev/slop-warded-server --tag 0.1.0-beta.1
```

It asks for a template and a project name, and makes a directory with that name:

| Template            | Choose it for                                      | Guide                            |
| ------------------- | -------------------------------------------------- | -------------------------------- |
| `templates/minimal` | Learning, or adding only what you want             | [Minimal](./template-minimal.md) |
| `templates/api`     | A JSON API, also as the back end of an app         | [API](./template-api.md)         |
| `templates/website` | HTML pages from the server, with a form and styles | [Website](./template-website.md) |

To skip the questions, name both:

```sh
cargo generate viell-dev/slop-warded-server templates/minimal --tag 0.1.0-beta.1 --name my-app
```

## Run it

```sh
cd my-app
cargo run
```

The first build can take a few minutes. Then the log says where to go:

```text
INFO warded_server::server: open http://127.0.0.1:3000/ in a browser
```

Open that [development address](./configuration.md#the-development-address) in a browser.
It uses plain HTTP on this computer alone. Follow the template's guide above for what you should
see and how to make your first change. Stop the server with Ctrl+C.

HTTPS runs at the same time, at `https://localhost:8443`, for HTTP/2 and HTTP/3. It made a
certificate that nothing trusts, so a browser warns about it and curl needs `--insecure`:

```sh
curl --insecure --http1.1 https://localhost:8443/
curl --insecure --http2 https://localhost:8443/
curl --insecure --http3-only https://localhost:8443/
```

The last two need a curl with the corresponding protocol enabled. See [Shell and curl](#shell-and-curl).
[Certificates](./certificates.md) explains how to get one that browsers trust, also for development.

## The code

The [minimal template](./template-minimal.md#what-is-where) shows the whole application in one
file. [Routes and requests](./requests.md) explains how the router chooses a handler, and the
[glossary](./glossary.md) introduces the terms the examples use.

## Add it to a project

The same parts work in a project of your own:

```toml
[dependencies]
axum = "0.8.9"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
warded-server = { git = "https://github.com/viell-dev/slop-warded-server", tag = "0.1.0-beta.1" }
```

Use Warded through `warded_server::warded`, as the examples here do. A direct dependency on another
version of `warded` would be a separate library to Rust, whose `secured()` condition does not see
what the server knows about the connection.

The server logs through [`tracing`](https://docs.rs/tracing), and shows nothing without a
subscriber. Call `warded_server::init_logging()` first in `main` to see its address and its
warnings, or set up a subscriber of your own.

For the development address, add this to `.cargo/config.toml` in the project, or use
`Server::development` in code:

```toml
[env]
WARDED_DEV_ADDR = "127.0.0.1:3000"
```

If you have an Axum application, see [existing Axum applications](./existing-axum.md).

### About the examples

The examples on this site are complete programs. For one with checks in `main`, save it in
`examples/`, for example as `examples/routes.rs`, and run `cargo run --example routes`.
Example programs can use development dependencies. To use the code in your application, put
`app` in a module, its checks in tests, and `serve` in `main`.

For examples that use `tower::ServiceExt` or `http_body_util::BodyExt`, add these development
dependencies if you started from `minimal` or your own project. The `api` and `website` templates
already have them. The examples list any additional dependencies where they use them.

```sh
cargo add --dev tower --features util
cargo add --dev http-body-util
```

### Features

All are on by default. Turn them off with `default-features = false` and list the ones you want:

| Feature       | Provides                                                                              |
| ------------- | ------------------------------------------------------------------------------------- |
| `files`       | `StaticFiles` and, with `warded`, `SinglePageApp`                                     |
| `http3`       | [HTTP/3](./http3.md)                                                                  |
| `logging`     | `init_logging`                                                                        |
| `middleware`  | `DefaultMiddleware`                                                                   |
| `self-signed` | The generated development certificate                                                 |
| `warded`      | `app`, `app_with`, `Params`, `Paths` and the security context for Warded's conditions |

## Update or remove

To update, change the `tag` in `Cargo.toml` and run `cargo update warded-server`. Read the
[changelog](./changelog.md) first: any prerelease may break your code. Files that a template
generated are yours, and nothing updates them.

To remove the server, replace it with `axum::serve` and delete the dependency:

```rust,no_run
use axum::{Router, routing::get};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let app = Router::new().route("/", get(|| async { "Hello" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    axum::serve(listener, app).await
}
```

Warded routes work there too; see [its
guide](https://viell-dev.github.io/slop-warded-router/tower.html).

## Next steps

- Build something: a [JSON API](./json-api.md), a [website](./website.md) or a
  [single-page app](./single-page-app.md).
- Make it ready for others: [configuration](./configuration.md), [certificates](./certificates.md)
  and [deployment](./deployment.md).
- Know what is missing: [limits](./limits.md).
