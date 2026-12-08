# Releases

Releases are Git tags with a GitHub release. Versions are SemVer prereleases without a `v` prefix,
and alpha lasts while features, configuration or templates still change.

The owner agreed the goal of the first stable release, and the conditions for beta, RC and stable,
in [#24](https://github.com/viell-dev/slop-warded-server/issues/24); a change to them is the owner's
scope decision. [#50](https://github.com/viell-dev/slop-warded-server/issues/50) tracks those for
beta. From the first beta, the crate is also published on crates.io as `warded-server`
([#9](https://github.com/viell-dev/slop-warded-server/issues/9)), by the
[release workflow](#the-release-workflow) that the version tag starts. Until then `Cargo.toml` sets
`publish = false`, and the workflow publishes nothing. The release pull request of `0.1.0-beta.1`
removes it, and the owner uploads that [first version](#the-first-version).

1. On a branch, set the version in `Cargo.toml` and in the root package's entry in `Cargo.lock`, in
   the `tag` of every `templates/*/Cargo.toml.liquid`, in the README and on the site's pages. Give
   the changelog's section the version and date. `scripts/check.sh` fails while they differ.
2. Run the [compatibility check](#the-compatibility-check) and the [checks that CI does not
   run](#checks-that-ci-does-not-run) on Linux, and record them in the pull request, with the files
   that `cargo package --package warded-server --locked --list` lists.
3. Have the changes since the previous release reviewed independently, and settle the findings.
4. After the pull request is merged and CI has passed on `main`, tag exactly that commit, check it
   with the release gate, and push the tag, as [below](#tag-the-release).
5. Wait for the [release workflow](#the-release-workflow) that the tag starts. While `Cargo.toml`
   sets `publish = false`, its summary says that it published nothing; go on to the next step.
   Otherwise it publishes the version on crates.io: the first version needs
   [the owner's upload](#the-first-version), and every version is then
   [verified](#verify-the-publication) before the next step.
6. Create the GitHub release from the tag, marked as a prerelease, with the changelog section.
7. Run the Pages workflow on `main` with the tag: `gh workflow run pages.yml -f tag=<version>`. Check
   `version.json`, the guides and the API reference on the site.
8. In an empty directory, follow the site's commands with the tag, and run each generated project.
   Open the website's development address in a browser, and see a page reload after an edit with
   `bacon run-long`.

A tag is never moved. Fix a faulty release with a new version.

## Tag the release

The `Protect version tags` ruleset keeps a pushed version tag from moving or being deleted, and the
tag starts the release, so check it before pushing it. Use Bash with `gh` signed in and `jq`, in a
clean clone. Set `release_commit` to the merged commit on `main`, and `version` to its version:

```sh
git fetch origin refs/heads/main:refs/remotes/origin/main
git switch --detach "$release_commit"
git tag -a "$version" -m "Warded Server $version" "$release_commit"

gate_output="$(mktemp)"
GITHUB_REF="refs/tags/$version" GITHUB_SHA="$release_commit" \
  GITHUB_REPOSITORY=viell-dev/slop-warded-server GITHUB_SERVER_URL=https://github.com \
  GITHUB_OUTPUT="$gate_output" bash .github/scripts/release-verify.sh
cat -- "$gate_output"
rm -- "$gate_output"
```

Push the tag only after the gate succeeds: `git push origin "refs/tags/$version"`.

## The release workflow

The [release workflow](../.github/workflows/release.yml) runs for every pushed version tag. It
publishes through crates.io [Trusted Publishing](https://crates.io/docs/trusted-publishing), so no
registry token is stored anywhere. Its jobs:

- **verify** runs the [release gate](../.github/scripts/release-verify.sh). The tag must name the
  version in `Cargo.toml`, and resolve to the commit of the event and the checkout, which `main`
  must reach. The latest push or manual CI run on `main` for that commit must have succeeded, with
  its `ci` job in that attempt; runs for pull requests and other commits do not count. While
  `Cargo.toml` sets `publish = false`, the run ends here, and its summary says so.
- **package** builds the source extracted from the package, as a user's build would, with the
  toolchain in `rust-toolchain.toml`, and writes the package's SHA-256 to the run's summary. It runs
  no tests: CI ran them on the same commit, which **verify** requires.
- **publish** is the only job in the `crates-io` environment, and the only one that may request a
  registry token. It packages the commit again without building it, so that no dependency's build
  script runs where a token can be requested, and requires the same SHA-256. Before authenticating,
  it reads the crates.io index with [release-index.sh](../.github/scripts/release-index.sh), and
  stops while crates.io has no `warded-server`, or when the version has another checksum. It
  authenticates also when the version is there with the same checksum, which checks the Trusted
  Publishing settings, and uploads only when the version is missing. Then it waits up to about ten
  minutes for the index to show the checksum.

Cargo packages deterministically: from a clean clone of the same commit, the same Cargo makes the
same bytes, wherever the clone is. A package from a source archive lacks the commit in
`.cargo_vcs_info.json`, and has another checksum.

The `crates-io` environment allows deployments only from tags that match `[0-9]*.[0-9]*.[0-9]*`, and
from no branch. No registry token is configured as a secret. The crate's Trusted Publishing settings
on crates.io must name owner `viell-dev`, repository `slop-warded-server`, workflow `release.yml`
and environment `crates-io`.

Pushing a version tag is the release decision: any such tag runs its own commit's workflow in this
environment, and the gate then requires a verified `main` commit. Keep tag creation with trusted
maintainers.

## The first version

crates.io creates a crate only from an upload with an API token, and Trusted Publishing can only be
set up for a crate that exists. So the owner uploads the first version, `0.1.0-beta.1`, and the
workflow publishes the later ones.

1. Its release pull request also removes `publish = false`, and the comment above it, from
   `Cargo.toml`. `cargo publish --dry-run --locked` must then succeed.
2. Tag and push it as above. The run's publish job stops at the index check, before it requests a
   token, with "crates.io has no warded-server yet". The run's summary has the package's SHA-256.
3. Ask the owner in [#9](https://github.com/viell-dev/slop-warded-server/issues/9), assigned to them
   and labelled `Needs: Owner`, for [the upload](#the-owners-upload), with the version, the commit
   and the SHA-256 filled in.
4. After their answer, run the workflow again with `gh run rerun <run-id>`, or after 30 days with
   `gh workflow run release.yml --ref <version>`. It must find the version with the same SHA-256 and
   authenticate, which checks both the upload and the Trusted Publishing settings. Then
   [verify the publication](#verify-the-publication), and continue with the GitHub release.
5. After the first version that the workflow uploads itself, the owner may turn on the crate's
   trusted-publishing-only setting, which makes crates.io refuse uploads with API tokens.

### The owner's upload

These steps need Linux, Git, rustup and the crates.io account that publishes `warded`.

1. Package the tag with the toolchain that the workflow used, without building it again:

   ```sh
   git clone https://github.com/viell-dev/slop-warded-server.git warded-server-release
   cd warded-server-release
   git switch --detach <version>
   git rev-parse HEAD
   rustup toolchain install
   cargo package --package warded-server --locked --no-verify
   sha256sum target/package/warded-server-<version>.crate
   ```

   `git rev-parse` must print `<commit>`, and `sha256sum` must print `<sha256>`: the package that
   the release run built, from the commit that CI tested. If either differs, stop and say so in
   the issue.

2. Create a token at <https://crates.io/settings/tokens/new> with the `publish-new` scope, limited
   to the crate `warded-server`, and a short expiry, such as the next day. In the same directory,
   `cargo login` asks for it:

   ```sh
   cargo login
   cargo publish --package warded-server --locked --no-verify --registry crates-io
   cargo logout
   ```

   Then revoke the token at <https://crates.io/settings/tokens>.

3. At <https://crates.io/crates/warded-server/settings>, add a trusted publisher for GitHub, with
   repository owner `viell-dev`, repository name `slop-warded-server`, workflow filename
   `release.yml` and environment `crates-io`.

4. Say in the issue that both are done.

## Verify the publication

Set `version`, and `checksum` to the SHA-256 in the run's summary. The index and the archive that
crates.io serves must both have that checksum:

```sh
curl --silent --show-error --user-agent release-check https://index.crates.io/wa/rd/warded-server |
  jq -r --arg version "$version" 'select(.vers == $version) | .cksum'
curl --silent --show-error --location --user-agent release-check \
  "https://static.crates.io/crates/warded-server/warded-server-$version.crate" | sha256sum
```

Then check the version's page at `https://crates.io/crates/warded-server/<version>` with its README,
that docs.rs built `https://docs.rs/warded-server/<version>`, and that the tag names the release
commit: `git rev-parse "$version^{commit}"`. Record the results in the release's tracking issue.

## Recovery

- **A run stopped before uploading.** It changed nothing on crates.io. Fix the cause, and run the
  workflow again on the same tag. Let a pending CI run on the commit finish first. Diagnose a failed
  one, and run CI on the commit again or release a corrected version.
- **An upload or a run was interrupted.** Run the workflow again: the version with the same checksum
  confirms the upload.
- **The version has another checksum.** The release is blocked. Compare the archive that crates.io
  serves with the run's package, and record what differs. A published version's bytes cannot be
  replaced, so a correction is a new version.
- **Authentication failed.** Compare the crate's Trusted Publishing settings with
  [those above](#the-release-workflow), fix them, and run the workflow again.

If the workflow cannot publish a verified version, a manual upload with an API token needs the
owner's recorded go-ahead, the same checks of the commit, the
[verification](#verify-the-publication) afterwards, and the trusted-publishing-only setting off for
the upload and on again after it. Package in a clean clone of the tag on Linux, and check the index
first:

```sh
cargo package --package warded-server --locked --target-dir target
checksum="$(sha256sum "target/package/warded-server-$version.crate" | cut -d ' ' -f 1)"
index_output="$(mktemp)"
GITHUB_OUTPUT="$index_output" bash .github/scripts/release-index.sh check "$version" "$checksum"
cat -- "$index_output"
rm -- "$index_output"
```

Only `published=false` permits the upload. Then upload those bytes and confirm them:

```sh
cargo publish --package warded-server --locked --no-verify --registry crates-io --target-dir target
bash .github/scripts/release-index.sh confirm "$version" "$checksum"
```

Keep tokens out of the repository and its Actions secrets.

To withdraw a published version, the owner yanks it on crates.io, or with
`cargo yank --version "$version" warded-server` and a token with the yank scope; the workflow's
tokens cannot yank. Lockfiles that have it keep using it. Record the impact, and ship a corrected
version. Never reuse a published version or move its tag.

## Correcting the released site

A correction to the documentation of a release needs no new version. Make it on `main` first. Then
create `site-<version>` from the tag, apply it there by pull request, changing only `docs/`, and run
`gh workflow run pages.yml -f tag=<version> -f corrections=true`.

## The compatibility check

[cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks) compares the public API of
the release, with all its features, with that of the previous version on crates.io. It reads
rustdoc's JSON output, whose format changes with Rust, so use a release of it that supports the
toolchain in `rust-toolchain.toml`. In the release branch:

```sh
cargo install cargo-semver-checks --locked
cargo semver-checks --package warded-server --baseline-version <previous version> --release-type minor
```

`--release-type minor` asks for a release that breaks nothing, whatever the versions say. Without
it, the tool lets a prerelease break anything, so between two betas it would report nothing.

- From 0.1.0 on, a release that Semantic Versioning calls compatible must pass.
- A prerelease, and the first stable release after one, may break compatibility. Every break that
  the check reports must then be in the changelog, with what code that uses the server changes.

Record the result in the release pull request, with each reported break and its changelog entry.

## Checks that CI does not run

With the `hello` example running, and a certificate that Chromium can be told to accept:

- curl with `--http1.1`, `--http2` and `--http3-only`;
- curl with `--alt-svc` and a file, twice: the second request uses HTTP/3;
- an upload of 30 MB, which the example does not read, with curl over each protocol and with `fetch` in
  Chromium: each gets its response, every time;
- Chromium with the flags from [the HTTP/3 page](../docs/http3.md#in-browsers): the document's
  `performance.getEntriesByType("navigation")[0].nextHopProtocol` is `h3`.

When they change, also the [deployment](../docs/deployment.md) recipes: the systemd unit with a reload
and a stop, and the container image from another computer.
