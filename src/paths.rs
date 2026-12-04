//! Spellings of a path that mean the same, folded into one before routes see the path.

use axum::http::{Request, Uri, uri::PathAndQuery};
use std::borrow::Cow;

/// Which spellings of a request's path [`app`](crate::app) folds into one before its routes see
/// it.
///
/// Warded compares paths exactly, as the client sent them, so a route for `/notes` does not answer
/// `/notes/`. Web servers commonly accept such spellings, and so does `app`, with each rule below on
/// by default. Routes, handlers and extractors such as [`Params`](crate::Params) all see the folded
/// path; middleware on the router that `app` returns sees the path as the client sent it. The query
/// is never changed.
///
/// | Rule                   | Sent             | Seen       |
/// | ---------------------- | ---------------- | ---------- |
/// | `decode_unreserved`    | `/%61bout`       | `/about`   |
/// | `resolve_dot_segments` | `/docs/../about` | `/about`   |
/// | `merge_slashes`        | `/notes//1`      | `/notes/1` |
/// | `trim_trailing_slash`  | `/notes/`        | `/notes`   |
///
/// They apply in that order, so `/notes/%2E/` is `/notes`. Letter case is never changed, because
/// paths are case-sensitive, and a `\` stays a `\`. Declare routes with the folded spelling: under
/// the default rules, a route for `/notes/` is never selected.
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
    /// Resolve `.` and `..` segments, also escaped ones such as `%2e%2e`, as browsers do before
    /// they send a request ([RFC 3986 section
    /// 5.2.4](https://www.rfc-editor.org/rfc/rfc3986#section-5.2.4)). A `..` at the top is
    /// dropped: `/../about` is `/about`.
    ///
    /// Default: on.
    pub resolve_dot_segments: bool,
    /// Merge slashes that follow each other into one, anywhere in the path.
    ///
    /// Default: on.
    pub merge_slashes: bool,
    /// Remove slashes at the end of a path, other than the path `/` itself.
    ///
    /// Default: on.
    pub trim_trailing_slash: bool,
}

impl Default for Paths {
    /// The four rules above, on. A rule that a later 0.1 release adds starts off, so that an
    /// update does not change which route answers a request.
    fn default() -> Self {
        Self {
            decode_unreserved: true,
            resolve_dot_segments: true,
            merge_slashes: true,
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
            resolve_dot_segments: false,
            merge_slashes: false,
            trim_trailing_slash: false,
        }
    }

    /// The request with its path folded.
    pub(crate) fn fold_request<B>(&self, mut request: Request<B>) -> Request<B> {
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
        let path = uri.path();
        // `*` of OPTIONS and the authority of CONNECT are no paths.
        if !path.starts_with('/') {
            return None;
        }
        let folded = self.fold(path)?;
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

    /// The path with the rules applied, or `None` when they change nothing.
    fn fold(&self, path: &str) -> Option<String> {
        let escapes = self.decode_unreserved && path.contains('%');
        // A dot segment begins with `.` or an escaped one, right after a slash.
        let dots = self.resolve_dot_segments && (path.contains("/.") || path.contains("/%"));
        let repeated = self.merge_slashes && path.contains("//");
        let trailing = self.trim_trailing_slash && path.len() > 1 && path.ends_with('/');
        if !(escapes || dots || repeated || trailing) {
            return None;
        }

        // The path is `/` followed by these, joined with `/`. An empty last one is a slash at the
        // end, and other empty ones are repeated slashes.
        let mut segments: Vec<Cow<'_, str>> = Vec::new();
        let mut pieces = path[1..].split('/').peekable();
        while let Some(piece) = pieces.next() {
            let last = pieces.peek().is_none();
            // Each segment on its own, so that removing one cannot change how another decodes.
            let piece = if escapes {
                fold_escapes(piece)
            } else {
                Cow::Borrowed(piece)
            };
            match dot_segment(&piece) {
                Some(dots) if self.resolve_dot_segments => {
                    if dots == 2 {
                        segments.pop();
                    }
                    // `/docs/..` is `/`, and `/docs/.` is `/docs/`: a directory, with its slash.
                    if last {
                        segments.push(Cow::Borrowed(""));
                    }
                }
                _ if piece.is_empty() && !last && self.merge_slashes => {}
                _ => segments.push(piece),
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
        paths.fold(path).unwrap_or_else(|| path.to_owned())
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
            // Together, in order: escapes, dot segments, repeated slashes, the trailing slash.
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
