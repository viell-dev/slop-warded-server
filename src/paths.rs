//! Spellings of a path that mean the same, folded into one before routes see the path.

use axum::http::{Request, Uri, uri::PathAndQuery};
use std::borrow::Cow;

/// Which spellings of a request's path [`app`](crate::app) folds into one before its routes see
/// it, which is often called path normalization.
///
/// Warded compares paths exactly, as the client sent them, so a route for `/notes` does not answer
/// `/notes/`. Web servers commonly accept such spellings, and so does `app`, with each rule below
/// on by default. Routes, handlers and extractors such as [`Params`](crate::Params) all see the
/// folded path. Axum's `OriginalUri`, which the router that `app` returns records as a request
/// enters it, keeps the path as the client sent it. The query is never changed.
///
/// | Rule                   | Sent             | Seen       |
/// | ---------------------- | ---------------- | ---------- |
/// | `decode_unreserved`    | `/%61bout`       | `/about`   |
/// | `merge_slashes`        | `/notes//1`      | `/notes/1` |
/// | `resolve_dot_segments` | `/docs/../about` | `/about`   |
/// | `trim_trailing_slash`  | `/notes/`        | `/notes`   |
///
/// They apply in that order, so `/notes/%2E/` is `/notes`, and `/docs//..` is `/`, as with Go's
/// `path.Clean`. Letters keep their case, because paths are case-sensitive; only the digits of
/// escapes become upper-case. A `\` stays a `\`.
///
/// Declare routes with paths that the rules leave as they are: under the default rules, no slash at
/// the end other than the path `/` itself, no `//`, no `.` or `..` segments, letters, digits, `-`,
/// `.`, `_` and `~` unescaped, and other escapes with upper-case digits, as in `/caf%C3%A9`, unless
/// the segment has a `%` that begins no escape. A route for `/notes/` or `/caf%c3%a9` is never
/// selected, because no request reaches the routes with that path.
///
/// Middleware on the router that `app` returns runs before the folding, and sees the path as the
/// client sent it. Middleware that decides by the path, such as a guard for `/admin`, belongs on
/// the destinations, which see the folded path; otherwise, fold before it with [`Paths::fold`], or
/// `//admin` passes the guard and reaches the route for `/admin`.
///
/// Turn a rule off by changing its field, or start from [`Paths::exact`] for none, and pass the
/// rules to [`app_with`](crate::app_with):
///
/// ```
/// use warded_server::{Paths, axum::routing::any, warded::{Router, matchers::exact_path}};
///
/// let routes = Router::new().route(exact_path("/notes/"), any(|| async { "notes" }));
/// let mut paths = Paths::default();
/// paths.trim_trailing_slash = false;
/// let app = warded_server::app_with(routes, paths);
/// # let _: warded_server::axum::Router = app;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Paths {
    /// Decode escapes of letters, digits, `-`, `.`, `_` and `~`, which mean the same as the
    /// character ([RFC 3986 section
    /// 6.2.2.2](https://www.rfc-editor.org/rfc/rfc3986#section-6.2.2.2)), and write the other
    /// escapes with upper-case digits: `/caf%c3%a9` is `/caf%C3%A9`. Other escapes, such as `%2F`,
    /// stay encoded, because decoding them would change the path's meaning. A segment with a `%`
    /// that does not begin an escape keeps its escapes as they are.
    ///
    /// Default: on.
    pub decode_unreserved: bool,
    /// Merge slashes that follow each other into one, anywhere in the path.
    ///
    /// Default: on.
    pub merge_slashes: bool,
    /// Resolve `.` and `..` segments, also escaped ones such as `%2e%2e`, as browsers do before
    /// they send a request ([RFC 3986 section
    /// 5.2.4](https://www.rfc-editor.org/rfc/rfc3986#section-5.2.4)). A `..` at the top is
    /// dropped: `/../about` is `/about`. With `merge_slashes` on, the slashes are merged first, so
    /// `/docs//..` is `/`, where a browser would make `/docs/`.
    ///
    /// Default: on.
    pub resolve_dot_segments: bool,
    /// Remove slashes at the end of a path, other than the path `/` itself.
    ///
    /// A destination that redirects to the path with a slash, such as `tower-http`'s `ServeDir`
    /// for a directory with an `index.html`, then answers its own redirect again and again: turn
    /// this rule off for it.
    ///
    /// Default: on.
    pub trim_trailing_slash: bool,
}

impl Default for Paths {
    /// The four rules above, on. A rule added after 0.1.0 starts off, so that an update does not
    /// change which route answers a request.
    fn default() -> Self {
        Self {
            decode_unreserved: true,
            merge_slashes: true,
            resolve_dot_segments: true,
            trim_trailing_slash: true,
        }
    }
}

impl Paths {
    /// No rule: routes see each path exactly as the client sent it.
    #[must_use]
    pub const fn exact() -> Self {
        Self {
            decode_unreserved: false,
            merge_slashes: false,
            resolve_dot_segments: false,
            trim_trailing_slash: false,
        }
    }

    /// The request with its path folded by these rules, as [`app`](crate::app) folds it.
    ///
    /// Use it in front of middleware that decides by the path, on the router that `app` returns.
    /// A folded path stays the same when it is folded again, so `app` folding it once more
    /// changes nothing. In Axum, the layer added last runs first:
    ///
    /// ```
    /// use axum::{
    ///     body::Body,
    ///     http::{Request, StatusCode},
    ///     middleware::{Next, from_fn},
    ///     response::{IntoResponse, Response},
    ///     routing::any,
    /// };
    /// use tower::util::MapRequestLayer;
    /// use warded_server::{
    ///     Paths,
    ///     warded::{Router, matchers::exact_path},
    /// };
    ///
    /// async fn guard(request: Request<Body>, next: Next) -> Response {
    ///     if request.uri().path().starts_with("/admin") {
    ///         return StatusCode::UNAUTHORIZED.into_response();
    ///     }
    ///     next.run(request).await
    /// }
    ///
    /// let routes = Router::new().route(exact_path("/admin"), any(|| async { "admin" }));
    /// let paths = Paths::default();
    /// let app = warded_server::app_with(routes, paths.clone())
    ///     .layer(from_fn(guard))
    ///     .layer(MapRequestLayer::new(move |request| paths.fold(request)));
    /// # let _: axum::Router = app;
    /// ```
    #[must_use]
    pub fn fold<B>(&self, mut request: Request<B>) -> Request<B> {
        if let Some(folded) = self.fold_uri(request.uri()) {
            tracing::debug!(
                sent = request.uri().path(),
                seen = folded.path(),
                "folded the path"
            );
            *request.uri_mut() = folded;
        }
        request
    }

    /// The URI with its path folded, or `None` when the rules change nothing.
    fn fold_uri(&self, uri: &Uri) -> Option<Uri> {
        let folded = self.fold_path(uri.path())?;
        let path_and_query = match uri.query() {
            Some(query) => format!("{folded}?{query}"),
            None => folded,
        };
        // The folded path has only characters of the original and unreserved ones, and keeps its
        // leading slash, so neither step fails.
        let folded = PathAndQuery::try_from(path_and_query)
            .ok()
            .and_then(|path_and_query| {
                let mut parts = uri.clone().into_parts();
                parts.path_and_query = Some(path_and_query);
                Uri::from_parts(parts).ok()
            });
        if folded.is_none() {
            tracing::error!(%uri, "could not fold the path, and kept it as it was");
        }
        folded
    }

    /// The path with the rules applied, or `None` when they change nothing or it is no path.
    fn fold_path(&self, path: &str) -> Option<String> {
        // `*` of OPTIONS and the empty path of CONNECT are no paths.
        let rest = path.strip_prefix('/')?;
        let escapes = self.decode_unreserved && path.contains('%');
        let repeated = self.merge_slashes && path.contains("//");
        // A dot segment begins with `.` or an escaped one, right after a slash.
        let dot_segments =
            self.resolve_dot_segments && (path.contains("/.") || path.contains("/%"));
        let trailing = self.trim_trailing_slash && path.len() > 1 && path.ends_with('/');
        if !(escapes || repeated || dot_segments || trailing) {
            return None;
        }

        // The path is `/` followed by these, joined with `/`. An empty last one is a slash at the
        // end, and other empty ones are repeated slashes.
        let mut segments: Vec<Cow<'_, str>> = Vec::new();
        let mut pieces = rest.split('/').peekable();
        while let Some(piece) = pieces.next() {
            let last = pieces.peek().is_none();
            // Each segment on its own, so that removing one cannot change how another decodes.
            let piece = if escapes {
                fold_escapes(piece)
            } else {
                Cow::Borrowed(piece)
            };
            // Merging first: an empty segment never reaches the dot segments, so `..` after `//`
            // removes the segment before the slashes.
            if piece.is_empty() && !last && self.merge_slashes {
                continue;
            }
            match dot_segments.then(|| dot_segment(&piece)).flatten() {
                Some(count) => {
                    if count == 2 {
                        segments.pop();
                    }
                    // `/docs/..` is `/`, and `/docs/.` is `/docs/`: a directory, with its slash.
                    if last {
                        segments.push(Cow::Borrowed(""));
                    }
                }
                None => segments.push(piece),
            }
        }
        if self.trim_trailing_slash {
            while segments.len() > 1 && segments.last().is_some_and(|last| last.is_empty()) {
                segments.pop();
            }
        }
        let mut folded = String::with_capacity(path.len());
        for segment in &segments {
            folded.push('/');
            folded.push_str(segment);
        }
        (folded != path).then_some(folded)
    }
}

/// Decode escapes of unreserved characters in a segment, and write the others with upper-case
/// digits.
///
/// A `%` that does not begin an escape leaves the segment as it is: decoding `%%34%31` would make
/// `%41`, an escape that the client did not send.
fn fold_escapes(segment: &str) -> Cow<'_, str> {
    if !segment.contains('%') {
        return Cow::Borrowed(segment);
    }
    let mut pieces = segment.split('%');
    let mut folded = String::with_capacity(segment.len());
    folded.push_str(pieces.next().unwrap_or_default());
    for piece in pieces {
        let Some(digits) = piece
            .get(..2)
            .filter(|digits| digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
        else {
            return Cow::Borrowed(segment);
        };
        let byte = u8::from_str_radix(digits, 16).expect("two hexadecimal digits are a byte");
        if is_unreserved(byte) {
            folded.push(char::from(byte));
        } else {
            folded.push('%');
            folded.push_str(&digits.to_ascii_uppercase());
        }
        folded.push_str(&piece[2..]);
    }
    Cow::Owned(folded)
}

/// Whether a byte is a letter, a digit, `-`, `.`, `_` or `~`: a character that an escape of it
/// means (RFC 3986 section 2.3).
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~".contains(&byte)
}

/// The number of dots of a `.` or `..` segment, in which each dot may be escaped as `%2e`.
fn dot_segment(piece: &str) -> Option<usize> {
    let mut rest = piece;
    let mut dots = 0;
    while !rest.is_empty() && dots < 3 {
        rest = if let Some(after) = rest.strip_prefix('.') {
            after
        } else if rest
            .get(..3)
            .is_some_and(|escape| escape.eq_ignore_ascii_case("%2e"))
        {
            &rest[3..]
        } else {
            return None;
        };
        dots += 1;
    }
    (rest.is_empty() && (1..=2).contains(&dots)).then_some(dots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folded(paths: &Paths, path: &str) -> String {
        paths.fold_path(path).unwrap_or_else(|| path.to_owned())
    }

    #[test]
    fn each_rule_folds_its_spellings() {
        let only = |change: fn(&mut Paths)| {
            let mut paths = Paths::exact();
            change(&mut paths);
            paths
        };
        let cases: &[(Paths, &str, &str)] = &[
            // Unreserved characters are decoded, other escapes are upper-cased.
            (only(|p| p.decode_unreserved = true), "/%61bout", "/about"),
            (
                only(|p| p.decode_unreserved = true),
                "/%7Euser/%2d%2E%5f",
                "/~user/-._",
            ),
            (
                only(|p| p.decode_unreserved = true),
                "/caf%c3%a9",
                "/caf%C3%A9",
            ),
            (
                only(|p| p.decode_unreserved = true),
                "/a%2fb%2F",
                "/a%2Fb%2F",
            ),
            (only(|p| p.decode_unreserved = true), "/100%25", "/100%25"),
            (only(|p| p.decode_unreserved = true), "/%2541", "/%2541"),
            // A `%` that begins no escape leaves its segment alone, and only that one.
            (only(|p| p.decode_unreserved = true), "/%%34%31", "/%%34%31"),
            (only(|p| p.decode_unreserved = true), "/%61%/%61", "/%61%/a"),
            (only(|p| p.decode_unreserved = true), "/%61%6", "/%61%6"),
            (only(|p| p.decode_unreserved = true), "/%61%g1", "/%61%g1"),
            (only(|p| p.decode_unreserved = true), "/%61%+1", "/%61%+1"),
            // Dot segments resolve, also escaped, and never above the top.
            (only(|p| p.resolve_dot_segments = true), "/a/./b", "/a/b"),
            (only(|p| p.resolve_dot_segments = true), "/a/x/../b", "/a/b"),
            (only(|p| p.resolve_dot_segments = true), "/a/%2e%2E/b", "/b"),
            (only(|p| p.resolve_dot_segments = true), "/a/.%2e/b", "/b"),
            (only(|p| p.resolve_dot_segments = true), "/../../b", "/b"),
            (only(|p| p.resolve_dot_segments = true), "/a/..", "/"),
            (only(|p| p.resolve_dot_segments = true), "/a/b/.", "/a/b/"),
            (only(|p| p.resolve_dot_segments = true), "/..", "/"),
            (only(|p| p.resolve_dot_segments = true), "/.", "/"),
            (only(|p| p.resolve_dot_segments = true), "/a//../b", "/a/b"),
            // Not dot segments.
            (
                only(|p| p.resolve_dot_segments = true),
                "/a/.../b",
                "/a/.../b",
            ),
            (
                only(|p| p.resolve_dot_segments = true),
                "/a/.b/..c",
                "/a/.b/..c",
            ),
            (
                only(|p| p.resolve_dot_segments = true),
                "/a/..;/b",
                "/a/..;/b",
            ),
            (
                only(|p| p.resolve_dot_segments = true),
                "/a/%2e%2f/b",
                "/a/%2e%2f/b",
            ),
            (
                only(|p| p.resolve_dot_segments = true),
                "/a/..\\b",
                "/a/..\\b",
            ),
            // Repeated slashes merge, at either end too.
            (only(|p| p.merge_slashes = true), "//a///b//", "/a/b/"),
            (only(|p| p.merge_slashes = true), "//", "/"),
            (only(|p| p.merge_slashes = true), "/a/./b", "/a/./b"),
            // Trailing slashes go, apart from the path `/`.
            (only(|p| p.trim_trailing_slash = true), "/notes/", "/notes"),
            (
                only(|p| p.trim_trailing_slash = true),
                "/notes///",
                "/notes",
            ),
            (only(|p| p.trim_trailing_slash = true), "/", "/"),
            (only(|p| p.trim_trailing_slash = true), "//", "/"),
            (only(|p| p.trim_trailing_slash = true), "//a", "//a"),
            // Together, in order: escapes, repeated slashes, dot segments, the trailing slash.
            (Paths::default(), "/notes/%2E/", "/notes"),
            (Paths::default(), "/a//../b", "/b"),
            (Paths::default(), "//%61/./b//c/", "/a/b/c"),
            (Paths::default(), "/a/%2E%2e", "/"),
            (Paths::default(), "/Notes/", "/Notes"),
            (Paths::default(), "/a\\b/", "/a\\b"),
            (Paths::default(), "/caf%C3%A9", "/caf%C3%A9"),
            (Paths::default(), "/café/", "/café"),
            (Paths::default(), "/%2e%C3%A9/..", "/"),
            // Removing the segment with a stray `%` does not change how the others decode.
            (Paths::default(), "/%/../%61", "/a"),
            (Paths::default(), "/%61/%/..", "/a"),
        ];
        for (paths, path, expected) in cases {
            assert_eq!(folded(paths, path), *expected, "{paths:?} {path}");
        }
        for path in ["/a/./b//c/", "/%61", "/..", "//"] {
            assert_eq!(folded(&Paths::exact(), path), path);
        }
        // Without a leading slash, there is no path to fold.
        for path in ["*", "", "a%61//./", "%2e%2e/"] {
            assert_eq!(Paths::default().fold_path(path), None, "{path}");
        }
    }

    /// The bytes that a path's escapes stand for, with a `%` that begins no escape kept.
    fn decoded(path: &str) -> Vec<u8> {
        let bytes = path.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            // `from_str_radix` alone would take a sign, as in `%+1`.
            let escape = (bytes[index] == b'%')
                .then(|| path.get(index + 1..index + 3))
                .flatten()
                .filter(|digits| digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
                .and_then(|digits| u8::from_str_radix(digits, 16).ok());
            if let Some(byte) = escape {
                decoded.push(byte);
                index += 3;
            } else {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
        decoded
    }

    /// A segment's dots, when it is `.` or `..` with each dot plain or escaped, written plainly; on
    /// its own, so that a fault in `dot_segment` cannot hide in the check of it.
    fn plain_dots(segment: &str) -> Option<&'static str> {
        match segment.to_ascii_lowercase().as_str() {
            "." | "%2e" => Some("."),
            ".." | ".%2e" | "%2e." | "%2e%2e" => Some(".."),
            _ => None,
        }
    }

    #[test]
    fn the_oracles_read_what_they_are_given() {
        assert_eq!(decoded("/%+1%2f%6"), b"/%+1/%6");
        assert_eq!(plain_dots("%2E."), Some(".."));
        assert_eq!(plain_dots("..."), None);
        assert_eq!(remove_dot_segments("/a//../b/./c/.."), "/a/b/");
    }

    /// RFC 3986 section 5.2.4, on a path whose dot segments are written with plain dots.
    fn remove_dot_segments(path: &str) -> String {
        fn pop(output: &mut String) {
            output.truncate(output.rfind('/').unwrap_or(0));
        }
        let mut input = path.to_owned();
        let mut output = String::new();
        while !input.is_empty() {
            if let Some(rest) = input.strip_prefix("../") {
                input = rest.to_owned();
            } else if let Some(rest) = input.strip_prefix("./") {
                input = rest.to_owned();
            } else if let Some(rest) = input.strip_prefix("/./") {
                input = format!("/{rest}");
            } else if input == "/." {
                input = String::from("/");
            } else if let Some(rest) = input.strip_prefix("/../") {
                input = format!("/{rest}");
                pop(&mut output);
            } else if input == "/.." {
                input = String::from("/");
                pop(&mut output);
            } else if input == "." || input == ".." {
                input.clear();
            } else {
                let start = usize::from(input.starts_with('/'));
                let end = input[start..]
                    .find('/')
                    .map_or(input.len(), |end| start + end);
                output.push_str(&input[..end]);
                input.drain(..end);
            }
        }
        output
    }

    fn every_percent_begins_an_escape(segment: &str) -> bool {
        segment.split('%').skip(1).all(|piece| {
            piece
                .get(..2)
                .is_some_and(|digits| digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
        })
    }

    /// Every path from these pieces, checked for what each rule promises.
    #[test]
    fn folding_holds_its_promises() {
        const PIECES: [&str; 10] = ["/", "a", ".", "%2e", "%2f", "%61", "%", "é", "/../", "//"];
        let mut paths = vec![String::from("/")];
        let mut longer = paths.clone();
        for _ in 0..5 {
            longer = longer
                .iter()
                .flat_map(|path| PIECES.map(|piece| format!("{path}{piece}")))
                .collect();
            paths.extend(longer.iter().cloned());
        }
        let rules: Vec<Paths> = (0..16)
            .map(|bits: u8| {
                let mut rules = Paths::exact();
                rules.decode_unreserved = bits & 1 != 0;
                rules.resolve_dot_segments = bits & 2 != 0;
                rules.merge_slashes = bits & 4 != 0;
                rules.trim_trailing_slash = bits & 8 != 0;
                rules
            })
            .collect();
        let mut only_escapes = Paths::exact();
        only_escapes.decode_unreserved = true;
        let mut only_dot_segments = Paths::exact();
        only_dot_segments.resolve_dot_segments = true;
        for path in &paths {
            for rules in &rules {
                let once = folded(rules, path);
                assert!(once.starts_with('/'), "{rules:?} {path} {once}");
                assert_eq!(folded(rules, &once), once, "{rules:?} {path}: not stable");
                let segments: Vec<_> = once[1..].split('/').collect();
                if rules.resolve_dot_segments {
                    assert!(
                        segments
                            .iter()
                            .all(|segment| dot_segment(segment).is_none()),
                        "{rules:?} {path} {once}"
                    );
                }
                if rules.merge_slashes {
                    assert!(!once.contains("//"), "{rules:?} {path} {once}");
                }
                if rules.trim_trailing_slash {
                    assert!(
                        once == "/" || !once.ends_with('/'),
                        "{rules:?} {path} {once}"
                    );
                }
                if rules.decode_unreserved {
                    // In segments whose every `%` begins an escape, only escapes of reserved
                    // characters remain, with upper-case digits.
                    let escapes = once[1..]
                        .split('/')
                        .filter(|segment| every_percent_begins_an_escape(segment))
                        .flat_map(|segment| segment.split('%').skip(1).map(|piece| &piece[..2]));
                    for escape in escapes {
                        let byte = u8::from_str_radix(escape, 16).unwrap();
                        assert!(
                            escape == escape.to_ascii_uppercase() && !is_unreserved(byte),
                            "{rules:?} {path} {once}"
                        );
                    }
                }
                // Folding removes and decodes; it never adds text.
                assert!(once.len() <= path.len(), "{rules:?} {path} {once}");
                // Each rule alone keeps the meaning that it promises.
                if *rules == only_escapes {
                    assert_eq!(decoded(&once), decoded(path), "{path} {once}");
                }
                if *rules == only_dot_segments {
                    let plain: Vec<_> = path[1..]
                        .split('/')
                        .map(|segment| plain_dots(segment).unwrap_or(segment))
                        .collect();
                    let expected = remove_dot_segments(&format!("/{}", plain.join("/")));
                    assert_eq!(once, expected, "{path}");
                }
            }
        }
    }

    #[test]
    fn the_query_and_the_authority_stay() {
        let uri: Uri = "https://example.com//notes/./1/?q=a//b&r=%2e"
            .parse()
            .unwrap();
        let folded = Paths::default().fold_uri(&uri).unwrap();
        assert_eq!(folded, "https://example.com/notes/1?q=a//b&r=%2e");
        let uri: Uri = "/notes/?q=1".parse().unwrap();
        assert_eq!(Paths::default().fold_uri(&uri).unwrap(), "/notes?q=1");
        for uri in [
            "*",
            "example.com:443",
            "/notes?q=/./",
            "https://example.com/",
        ] {
            let uri: Uri = uri.parse().unwrap();
            assert_eq!(Paths::default().fold_uri(&uri), None, "{uri}");
        }
    }
}
