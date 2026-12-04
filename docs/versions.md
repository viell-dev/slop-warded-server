---
description: "How Warded Server numbers its releases, what alpha means, and which documentation belongs to which version."
---

# Versions

Warded Server uses [Semantic Versioning](https://semver.org) with prerelease stages. This site
describes the version in the navigation bar.

- **Alpha:** the API, the settings and the templates can change in any release. It is in alpha now.
- **Beta:** the agreed features are complete, and work turns to fixes.
- **Release candidate:** a build that is meant to become the stable release unchanged.

## Where it is released

Releases are tags of [the repository](https://github.com/viell-dev/slop-warded-server/releases). It
is not on crates.io. Depend on the exact tag, so that you choose when to move:

```toml
[dependencies]
warded-server = { git = "https://github.com/viell-dev/slop-warded-server", tag = "0.1.0-alpha.3" }
```

The server brings the version of Warded that it was tested with: 0.1.0-rc.1.

## What a version covers

A release that Semantic Versioning calls compatible keeps all of these working as they did:

- **The Rust API** in the [API reference](https://viell-dev.github.io/slop-warded-server/api/warded_server/),
  with the libraries whose types it names: Axum 0.8 and its `http` 1 types, Tower 0.5 (`Service`,
  `Layer` and `BoxCloneSyncService`), serde 1 for `Params`, and Warded 0.1, which it re-exports.
  Moving to an incompatible version of one of them, such as Axum 0.9, is an incompatible release
  of the server. It runs on Tokio 1.
- **The features**, by name and what each provides.
- **The `WARDED_*` environment variables** that `Server::from_env` reads, with the values they take;
  see [configuration](./configuration.md).
- **What a request carries:** the extensions `ConnectInfo<SocketAddr>` and Warded's
  `TransportSecurity`.
- **The defaults:** of `Server`, `Limits` and `Paths`, and of the environment variables. A new
  rule for paths starts off.

It does not cover:

- **Text for people:** what the server logs, with its fields and wording, the messages of `Error`
  and of the responses that the server writes itself, such as a 400 for a malformed request.
  Match `Error`'s variants rather than its text.
- **`Debug` output** of any type.
- **Libraries that the API does not name**, such as rustls, Quinn, h3 and Hyper, which a release
  can update to an incompatible version. `Error` boxes their reasons, so read those as text or
  through `source`.

## Documentation

- This site describes the latest release. Its `version.json` names the commit it was built from.
- The [API reference](https://viell-dev.github.io/slop-warded-server/api/warded_server/) here is for
  the same release. For another one, run `cargo doc --open` in a project that uses it.
- Unreleased changes are in the
  [changelog](https://github.com/viell-dev/slop-warded-server/blob/main/CHANGELOG.md) on the default
  branch.

## Rust

The minimum is 1.99.1, because Warded needs it. A newer minimum can come with any alpha.

## Security fixes

They land on the default branch and ship in a new release. The [security
policy](https://github.com/viell-dev/slop-warded-server/security/policy) says how to report a
vulnerability.
