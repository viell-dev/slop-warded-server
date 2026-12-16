//! What every listener does to requests before the application sees them, and to its responses.

use crate::{Limits, fields};
use axum::{
    body::{Body, Bytes, HttpBody},
    extract::ConnectInfo,
    http::{
        HeaderMap, HeaderValue, Method, Request, StatusCode, Version,
        header::{CONTENT_LENGTH, COOKIE, TRANSFER_ENCODING},
    },
    response::{IntoResponse, Response},
};
use futures_util::{
    FutureExt,
    future::{BoxFuture, Either, Then},
};
use http_body::{Frame, SizeHint};
use std::{
    convert::Infallible,
    future::{Ready, ready},
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};
use tower::{Service, util::MapResponse};

/// How the connection that carried a request was secured.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Security {
    /// TLS over TCP, or QUIC.
    Https,
    /// Plain TCP.
    Cleartext,
}

type Finish = fn(Response) -> Response;

/// A finished response, once what it needs before its head goes out is done.
type Finished =
    Either<Ready<Result<Response, Infallible>>, BoxFuture<'static, Result<Response, Infallible>>>;

type Routed = Then<
    <MapResponse<axum::Router, Finish> as Service<Request<Body>>>::Future,
    Finished,
    fn(Result<Response, Infallible>) -> Finished,
>;

/// The application as seen by one connection.
#[derive(Clone)]
pub(crate) struct Connection {
    app: axum::Router,
    peer: SocketAddr,
    security: Security,
    http1_head_bytes: usize,
}

impl Connection {
    pub(crate) fn new(
        app: axum::Router,
        peer: SocketAddr,
        security: Security,
        limits: &Limits,
    ) -> Self {
        Self {
            app,
            peer: canonical(peer),
            security,
            http1_head_bytes: limits.http1_head_bytes(),
        }
    }
}

impl<B> Service<Request<B>> for Connection
where
    B: HttpBody<Data = Bytes> + Send + 'static,
    B::Error: Into<axum::BoxError>,
{
    type Response = Response;
    type Error = Infallible;
    /// A refusal, or the application's response.
    type Future = Either<Ready<Result<Response, Infallible>>, Routed>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        <axum::Router as Service<Request<Body>>>::poll_ready(&mut self.app, cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let finish = finisher(request.method(), request.version());
        let before_head: fn(_) -> Finished = if fields::is_http1(request.version()) {
            read_declared_empty
        } else {
            |response| Either::Left(ready(response))
        };
        let (mut parts, body) = request.into_parts();
        // h2 and the HTTP/3 bridge refuse theirs themselves.
        if fields::is_http1(parts.version) && fields::http1_length(&parts) > self.http1_head_bytes {
            tracing::debug!("a request head above the limit was refused");
            let refusal = StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE.into_response();
            return Either::Left(ready(Ok(finish(refusal))));
        }
        // Before the application and its routes. The HTTP/3 bridge refuses such heads itself, as
        // stream errors.
        if parts.version != Version::HTTP_3
            && let Err(reason) = fields::check_request(&mut parts)
        {
            tracing::debug!(reason, "a malformed request was refused");
            let refusal = (
                StatusCode::BAD_REQUEST,
                format!("Malformed request: {reason}.\n"),
            );
            return Either::Left(ready(Ok(finish(refusal.into_response()))));
        }
        let mut request = Request::from_parts(parts, Body::new(body));
        let extensions = request.extensions_mut();
        extensions.insert(ConnectInfo(self.peer));
        #[cfg(feature = "warded")]
        extensions.insert(match self.security {
            Security::Https => warded::TransportSecurity::Https,
            Security::Cleartext => warded::TransportSecurity::Unsecure,
        });
        #[cfg(not(feature = "warded"))]
        let _ = self.security;
        if matches!(request.version(), Version::HTTP_2 | Version::HTTP_3) {
            join_cookies(request.headers_mut());
        }
        let routed = MapResponse::new(self.app.clone(), finish).call(request);
        Either::Right(routed.then(before_head))
    }
}

/// Read content that its response declares to be empty before the head goes out over HTTP/1, and
/// answer 500 if it has some.
///
/// Hyper's HTTP/1.1 sends nothing after `Content-Length: 0`, and drops the body without reading
/// it, so a client would take the empty response for the whole of the content. Leaving out the
/// length would not do: an HTTP/1.0 client takes the end of the connection for the end of the
/// content.
fn read_declared_empty(response: Result<Response, Infallible>) -> Finished {
    let Ok(response) = response;
    if response.body().is_end_stream() || fields::declared_length(response.headers()) != Ok(Some(0))
    {
        return Either::Left(ready(Ok(response)));
    }
    Either::Right(Box::pin(async move {
        let (parts, mut body) = response.into_parts();
        let first = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await;
        // `DeclaredLength` fails content, and HTTP/1 has no trailers after a length.
        Ok(match first {
            Some(Err(error)) => {
                tracing::error!(
                    %error,
                    "the content failed before the head went out, and the response is a 500"
                );
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
            None | Some(Ok(_)) => Response::from_parts(parts, Body::empty()),
        })
    }))
}

/// How to finish the response to a request: by its method, and whether HTTP/1 carries it.
fn finisher(method: &Method, version: Version) -> Finish {
    if matches!(version, Version::HTTP_09 | Version::HTTP_10) {
        return match *method {
            Method::HEAD => |response| finish_head::<true>(without_chunks(response)),
            Method::CONNECT => |response| finish_connect::<true>(without_chunks(response)),
            _ => |response| finish::<true>(without_chunks(response)),
        };
    }
    match (method, fields::is_http1(version)) {
        (&Method::HEAD, true) => finish_head::<true>,
        (&Method::HEAD, false) => finish_head::<false>,
        (&Method::CONNECT, true) => finish_connect::<true>,
        (&Method::CONNECT, false) => finish_connect::<false>,
        (_, true) => finish::<true>,
        (_, false) => finish::<false>,
    }
}

/// Take off an application's `Transfer-Encoding`, before HTTP/1.0, which has no chunks.
///
/// Hyper would drop it, and frame the content by its size hint, which `finish` would not check: a
/// failure after the last data would go unseen, as would content that its size hint misstates.
fn without_chunks(mut response: Response) -> Response {
    response.headers_mut().remove(TRANSFER_ENCODING);
    response
}

/// Give a response the framing of its content, and no content or framing that its status rules
/// out (RFC 9110 sections 8.6, 15.2, 15.3.5, 15.3.6 and 15.4.5). An informational status becomes
/// a 500, apart from a 101 over HTTP/1. `HTTP1` says whether HTTP/1 carries it.
///
/// Of the protocol implementations, only Hyper's HTTP/1.1 does most of this. It sends a length that
/// the application declares for content of known length, which it checks only in debug builds, by
/// panicking.
fn finish<const HTTP1: bool>(mut response: Response) -> Response {
    let status = response.status();
    // The one final response cannot be informational. Hyper answers 500 for one over HTTP/1.1 and
    // closes the connection, and resets the stream over HTTP/2. A 101 is how Hyper upgrades an
    // HTTP/1.1 connection, and HTTP/2 and HTTP/3 have none.
    if status.is_informational() && !(HTTP1 && status == StatusCode::SWITCHING_PROTOCOLS) {
        tracing::error!(%status, "the application responded with an informational status");
        response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    match response.status() {
        StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED => {
            *response.body_mut() = Body::empty();
            // Axum's is about the body that it saw, and would be 0 for an empty one.
            response.headers_mut().remove(CONTENT_LENGTH);
        }
        StatusCode::RESET_CONTENT => {
            *response.body_mut() = Body::empty();
            let headers = response.headers_mut();
            headers.remove(TRANSFER_ENCODING);
            headers.insert(CONTENT_LENGTH, 0.into());
        }
        status if status.is_informational() => without_content(&mut response),
        _ => {
            let body = response.body();
            // Whatever the size hint says, a body that has ended has no content.
            let length = if body.is_end_stream() {
                Some(0)
            } else {
                body.size_hint().exact()
            };
            frame::<HTTP1>(response.headers_mut(), length);
            if !response.body().is_end_stream()
                && let Ok(Some(declared)) = fields::declared_length(response.headers())
            {
                let checked = |body| Body::new(DeclaredLength::new(body, declared, HTTP1));
                response = response.map(checked);
            }
        }
    }
    response
}

/// Take the content off the response to a HEAD request, and keep what is known of its framing.
///
/// Axum does for its handlers, but the application can be any service.
fn finish_head<const HTTP1: bool>(mut response: Response) -> Response {
    let status = response.status();
    let no_content = matches!(
        status,
        StatusCode::NO_CONTENT | StatusCode::RESET_CONTENT | StatusCode::NOT_MODIFIED
    );
    if status.is_informational() || no_content {
        return finish::<HTTP1>(response);
    }
    let length = match response.body().size_hint().exact() {
        // Taken off already, so the application's length is that of the content to GET.
        None | Some(0) => None,
        length => length,
    };
    frame::<HTTP1>(response.headers_mut(), length);
    *response.body_mut() = Body::empty();
    response
}

/// A successful response to CONNECT begins a tunnel, and has neither content nor framing (RFC 9110
/// section 8.6, RFC 9112 section 6.1). Hyper closes the connection without a response when it has.
fn finish_connect<const HTTP1: bool>(mut response: Response) -> Response {
    if response.status().is_success() {
        without_content(&mut response);
        response
    } else {
        finish::<HTTP1>(response)
    }
}

/// Take off the content of a response that can have none, and the fields that would frame it.
///
/// Hyper sends a `Content-Length` of an informational response, and panics in debug builds when it
/// is not the length of the content.
fn without_content(response: &mut Response) {
    *response.body_mut() = Body::empty();
    let headers = response.headers_mut();
    headers.remove(CONTENT_LENGTH);
    headers.remove(TRANSFER_ENCODING);
}

/// Frame content of this length, or of an unknown one.
///
/// Over HTTP/1.1, a `Transfer-Encoding` of the application's is its choice of framing, which takes
/// precedence over a length (RFC 9112 section 6.3). Hyper then sends the content in chunks, with
/// its trailers and any other coding. Without the `Content-Length` that Axum's handlers add beside
/// it, Hyper does not close the connection. `finisher` takes it off before HTTP/1.0, and HTTP/2 and
/// HTTP/3 have none.
fn frame<const HTTP1: bool>(headers: &mut HeaderMap, length: Option<u64>) {
    if HTTP1 && headers.contains_key(TRANSFER_ENCODING) {
        headers.remove(CONTENT_LENGTH);
        return;
    }
    headers.remove(TRANSFER_ENCODING);
    match length {
        Some(length) => declare_length(headers, length),
        None => keep_declared_length(headers),
    }
}

/// Declare the length of the content, in place of any other that the application declared.
///
/// Hyper would send the application's, which the client then waits for or cuts the content at.
fn declare_length(headers: &mut HeaderMap, length: u64) {
    if headers.contains_key(CONTENT_LENGTH) && fields::declared_length(headers) != Ok(Some(length))
    {
        let declared: Vec<_> = headers.get_all(CONTENT_LENGTH).iter().collect();
        tracing::warn!(
            ?declared,
            length,
            "the application declared a Content-Length that its content does not have"
        );
    }
    headers.insert(CONTENT_LENGTH, length.into());
}

/// Keep the length that the application declared for content of unknown length, as one field, if
/// it is valid. `DeclaredLength` checks the content against it as it goes out.
fn keep_declared_length(headers: &mut HeaderMap) {
    match fields::declared_length(headers) {
        Ok(None) => {}
        Ok(Some(length)) => {
            headers.insert(CONTENT_LENGTH, length.into());
        }
        Err(_) => {
            let declared: Vec<_> = headers.get_all(CONTENT_LENGTH).iter().collect();
            tracing::warn!(
                ?declared,
                "the application declared an invalid Content-Length"
            );
            headers.remove(CONTENT_LENGTH);
        }
    }
}

/// Content that has to have the length that its response declares.
///
/// Otherwise a client can take part of the content for the whole: h2 and h3 send what comes after
/// any length, and Hyper's HTTP/1.1 cuts off what is longer than it. Content of known length is
/// checked too, since its size hint is only the body's word. Failing the body ends the response as
/// a failure on every protocol: Hyper closes an HTTP/1.1 connection and resets an HTTP/2 stream,
/// and the HTTP/3 bridge resets its stream. Over HTTP/1, `read_declared_empty` reads content
/// declared to be empty.
struct DeclaredLength {
    body: Body,
    declared: u64,
    /// What the declared length leaves to come.
    remaining: u64,
    /// Whether HTTP/1 carries the content. Hyper's HTTP/1.1 sends data that reaches the length as
    /// the last, and drops the body without asking whether more comes, so that data is held until
    /// the body ends. HTTP/2 and HTTP/3 send it at once, and fail the stream after it.
    http1: bool,
    /// The data held.
    last: Option<Bytes>,
    /// Set once the body has ended or failed, to the trailers that are still to give.
    ended: Option<Option<HeaderMap>>,
}

impl DeclaredLength {
    fn new(body: Body, declared: u64, http1: bool) -> Self {
        Self {
            body,
            declared,
            remaining: declared,
            http1,
            last: None,
            ended: None,
        }
    }

    /// Count data against the length, and give what can go out now.
    fn count(&mut self, data: Bytes) -> Result<Option<Bytes>, &'static str> {
        self.remaining = self
            .remaining
            .checked_sub(data.len() as u64)
            .ok_or("the content is longer than its Content-Length")?;
        if self.remaining == 0 && self.http1 {
            self.last = Some(data);
            return Ok(None);
        }
        Ok(Some(data))
    }

    /// Give nothing more, after a failure.
    fn stop(&mut self) {
        self.last = None;
        self.ended = Some(None);
    }

    /// End the content, with any trailers, and give what goes out next.
    fn end(&mut self, trailers: Option<HeaderMap>) -> Result<Option<Frame<Bytes>>, &'static str> {
        if self.remaining > 0 {
            return Err("the content is shorter than its Content-Length");
        }
        Ok(match self.last.take() {
            Some(last) => {
                self.ended = Some(trailers);
                Some(Frame::data(last))
            }
            None => {
                self.ended = Some(None);
                trailers.map(Frame::trailers)
            }
        })
    }
}

impl HttpBody for DeclaredLength {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        loop {
            if let Some(trailers) = &mut this.ended {
                return Poll::Ready(
                    trailers
                        .take()
                        .map(|trailers| Ok(Frame::trailers(trailers))),
                );
            }
            let next = match std::task::ready!(Pin::new(&mut this.body).poll_frame(cx)) {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) if data.is_empty() => continue,
                    Ok(data) => this.count(data).map(|data| data.map(Frame::data)),
                    Err(frame) => match frame.into_trailers() {
                        Ok(trailers) => this.end(Some(trailers)),
                        Err(_) => continue,
                    },
                },
                None => this.end(None),
                Some(Err(error)) => {
                    this.stop();
                    return Poll::Ready(Some(Err(error)));
                }
            };
            match next {
                Ok(Some(frame)) => return Poll::Ready(Some(Ok(frame))),
                // The data that reached the length is held, or the body ended without trailers.
                Ok(None) => {}
                Err(error) => {
                    this.stop();
                    tracing::warn!(
                        declared = this.declared,
                        error,
                        "the application's content does not have its declared Content-Length"
                    );
                    return Poll::Ready(Some(Err(axum::Error::new(error))));
                }
            }
        }
    }

    /// Not before the length is reached, so that the protocol asks for the end and fails it.
    fn is_end_stream(&self) -> bool {
        match &self.ended {
            Some(trailers) => trailers.is_none(),
            None => self.remaining == 0 && self.last.is_none() && self.body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        if self.ended.is_some() {
            return SizeHint::with_exact(0);
        }
        let held = self.last.as_ref().map_or(0, |last| last.len() as u64);
        let body = self.body.size_hint();
        let mut hint = SizeHint::new();
        hint.set_lower(body.lower().saturating_add(held));
        if let Some(upper) = body.upper() {
            hint.set_upper(upper.saturating_add(held));
        }
        hint
    }
}

/// An IPv4-mapped address in its IPv4 form, so that an IPv4 client of a dual-stack listener has an
/// IPv4 address.
pub(crate) fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// Give the application one `Cookie` field, as HTTP/1.1 does.
///
/// HTTP/2 and HTTP/3 clients may split the field to compress it better. RFC 9113 section 8.2.3
/// and RFC 9114 section 4.2.1 require joining it before an application sees it; Hyper and h3
/// leave that to the server.
///
/// An empty field holds no cookie (RFC 6265 section 4.2.1), and is left out, so that the value does
/// not end with `; `, which no field value may (RFC 9110 section 5.5).
fn join_cookies(headers: &mut HeaderMap) {
    let mut fields = headers.get_all(COOKIE).iter();
    let (Some(_), Some(_)) = (fields.next(), fields.next()) else {
        return;
    };
    let crumbs: Vec<_> = headers
        .get_all(COOKIE)
        .iter()
        .map(HeaderValue::as_bytes)
        .filter(|crumb| !crumb.is_empty())
        .collect();
    let joined = HeaderValue::from_bytes(&crumbs.join(&b"; "[..]))
        .expect("joined valid field values are a valid value");
    headers.insert(COOKIE, joined);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_cookies_are_joined_in_order() {
        let mut headers = HeaderMap::new();
        for cookie in ["a=1", "b=2; c=3", "d=4"] {
            headers.append(COOKIE, HeaderValue::from_static(cookie));
        }
        join_cookies(&mut headers);
        let cookies: Vec<_> = headers.get_all(COOKIE).iter().collect();
        assert_eq!(cookies, ["a=1; b=2; c=3; d=4"]);
    }

    #[test]
    fn empty_cookie_fields_are_left_out() {
        for (fields, joined) in [
            (&["a=1", ""][..], Some("a=1")),
            (&["", "a=1", "", "b=2"], Some("a=1; b=2")),
            (&["", ""], Some("")),
            // One field is not joined.
            (&[""], Some("")),
            (&[], None),
        ] {
            let mut headers = HeaderMap::new();
            for cookie in fields {
                headers.append(COOKIE, HeaderValue::from_static(cookie));
            }
            join_cookies(&mut headers);
            let cookies: Vec<_> = headers.get_all(COOKIE).iter().collect();
            assert_eq!(cookies, Vec::from_iter(joined), "{fields:?}");
        }
    }

    /// A body of these frames, which fails the test when it is polled after its end or a failure.
    struct Frames {
        frames: std::collections::VecDeque<Result<Frame<Bytes>, &'static str>>,
        exact: Option<u64>,
        ended: bool,
    }

    impl Frames {
        fn new(pieces: &[&'static str], trailers: bool) -> Self {
            let data = pieces.iter().map(|piece| Frame::data(Bytes::from(*piece)));
            let trailers = trailers.then(|| {
                Frame::trailers(HeaderMap::from_iter([(
                    COOKIE,
                    HeaderValue::from_static("a=1"),
                )]))
            });
            Self {
                frames: data.chain(trailers).map(Ok).collect(),
                exact: None,
                ended: false,
            }
        }

        fn failing(mut self) -> Self {
            self.frames.push_back(Err("the content failed"));
            self
        }
    }

    impl HttpBody for Frames {
        type Data = Bytes;
        type Error = &'static str;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, &'static str>>> {
            assert!(!self.ended, "polled after its end");
            let frame = self.frames.pop_front();
            self.ended = frame
                .as_ref()
                .is_none_or(|frame| frame.as_ref().is_ok_and(Frame::is_trailers) || frame.is_err());
            Poll::Ready(frame)
        }

        fn is_end_stream(&self) -> bool {
            self.ended
        }

        fn size_hint(&self) -> SizeHint {
            self.exact.map_or_else(SizeHint::new, SizeHint::with_exact)
        }
    }

    fn declaring<const HTTP1: bool>(body: Frames, declared: u64) -> Body {
        let mut response = Response::new(Body::new(body));
        response
            .headers_mut()
            .insert(CONTENT_LENGTH, declared.into());
        finish::<HTTP1>(response).into_body()
    }

    #[tokio::test]
    async fn content_fails_unless_it_has_its_declared_length() {
        use http_body_util::BodyExt;

        for (pieces, declared, complete) in [
            (&["ab", "c"][..], 3, true),
            (&["abc", ""], 3, true),
            (&[], 0, true),
            (&["ab"], 3, false),
            (&[], 3, false),
            (&["ab", "cd"], 3, false),
            (&["abcd"], 3, false),
            (&["abc", "d"], 3, false),
            (&["a"], 0, false),
        ] {
            for trailers in [false, true] {
                for http1 in [false, true] {
                    let frames = Frames::new(pieces, trailers);
                    let body = if http1 {
                        declaring::<true>(frames, declared)
                    } else {
                        declaring::<false>(frames, declared)
                    };
                    let collected = body.collect().await;
                    let case = format!("{pieces:?} {declared} {trailers} {http1}");
                    assert_eq!(collected.is_ok(), complete, "{case}");
                    if let Ok(collected) = collected {
                        assert_eq!(collected.trailers().is_some(), trailers, "{case}");
                        assert_eq!(collected.to_bytes(), pieces.concat(), "{case}");
                    }
                }
            }
        }
        // The protocols ask for the end of content that is short, and get the failure.
        assert!(!declaring::<false>(Frames::new(&[], false), 3).is_end_stream());
    }

    #[tokio::test]
    async fn data_that_reaches_the_length_waits_for_the_end_over_http1() {
        use http_body_util::BodyExt;

        // Hyper's HTTP/1.1 sends it as the last.
        let mut body = declaring::<true>(Frames::new(&["abc", "d"], false), 3);
        assert!(body.frame().await.unwrap().is_err());
        let mut body = declaring::<true>(Frames::new(&["abc"], true), 3);
        let data = body.frame().await.unwrap().unwrap();
        assert_eq!(data.into_data().unwrap(), "abc");
        assert!(!body.is_end_stream());
        assert!(body.frame().await.unwrap().unwrap().is_trailers());
        assert!(body.is_end_stream());
        // The data held counts, while the rest of the body is still to come.
        let (mut sender, rest) = http_body_util::channel::Channel::<Bytes, Infallible>::new(1);
        sender.try_send(Frame::data("abc".into())).unwrap();
        let mut response = Response::new(Body::new(rest));
        response.headers_mut().insert(CONTENT_LENGTH, 3.into());
        let mut body = finish::<true>(response).into_body();
        assert!(futures_util::FutureExt::now_or_never(body.frame()).is_none());
        assert!(!body.is_end_stream());
        assert_eq!(body.size_hint().lower(), 3);
        drop(sender);
        let data = body.frame().await.unwrap().unwrap();
        assert_eq!(data.into_data().unwrap(), "abc");
        assert!(body.is_end_stream());
        // HTTP/2 and HTTP/3 send it at once, and fail the stream after it.
        let mut body = declaring::<false>(Frames::new(&["abc", "d"], false), 3);
        let data = body.frame().await.unwrap().unwrap();
        assert_eq!(data.into_data().unwrap(), "abc");
        assert!(body.frame().await.unwrap().is_err());
    }

    #[tokio::test]
    async fn content_that_failed_is_not_read_again() {
        use http_body_util::BodyExt;

        for frames in [
            Frames::new(&["ab"], false),
            Frames::new(&["ab"], true),
            Frames::new(&["abcd"], false),
            Frames::new(&["ab"], false).failing(),
            Frames::new(&["abc", "d"], false),
        ] {
            let case = format!("{:?}", frames.frames);
            let mut body = declaring::<true>(frames, 3);
            while let Some(frame) = body.frame().await {
                if frame.is_err() {
                    break;
                }
            }
            assert!(body.is_end_stream(), "{case}");
            assert_eq!(body.size_hint().exact(), Some(0), "{case}");
            assert!(body.frame().await.is_none(), "{case}");
        }
    }

    #[tokio::test]
    async fn content_of_known_length_is_checked_too() {
        use http_body_util::BodyExt;

        let mut short = Frames::new(&["ab"], false);
        short.exact = Some(3);
        let response = finish::<false>(Response::new(Body::new(short)));
        assert_eq!(response.headers()[CONTENT_LENGTH], "3");
        assert!(response.into_body().collect().await.is_err());
        // A body that has ended has no content, whatever its size hint says.
        let mut ended = Frames::new(&[], false);
        ended.ended = true;
        ended.exact = Some(3);
        let mut response = Response::new(Body::new(ended));
        response.headers_mut().insert(CONTENT_LENGTH, 3.into());
        let response = finish::<false>(response);
        assert_eq!(response.headers()[CONTENT_LENGTH], "0");
        assert!(response.body().is_end_stream());
    }

    #[tokio::test]
    async fn http1_0_is_framed_as_without_transfer_encoding() {
        use http_body_util::BodyExt;

        let chunked = || {
            let mut known = Frames::new(&["abc"], false).failing();
            known.exact = Some(3);
            let mut response = Response::new(Body::new(known));
            let headers = response.headers_mut();
            headers.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
            response
        };
        // HTTP/1.1 sends the chunks, and the failure ends them without their last.
        let response = finisher(&Method::GET, Version::HTTP_11)(chunked());
        assert_eq!(response.headers()[TRANSFER_ENCODING], "chunked");
        // HTTP/1.0 sends the length, and fails the content before the data that reaches it.
        for method in [Method::GET, Method::CONNECT] {
            // A failed CONNECT has content, as other responses do.
            let mut response = chunked();
            if method == Method::CONNECT {
                *response.status_mut() = StatusCode::BAD_GATEWAY;
            }
            let response = finisher(&method, Version::HTTP_10)(response);
            assert!(
                !response.headers().contains_key(TRANSFER_ENCODING),
                "{method}"
            );
            assert_eq!(response.headers()[CONTENT_LENGTH], "3", "{method}");
            let mut body = response.into_body();
            assert!(body.frame().await.unwrap().is_err(), "{method}");
        }
        let mut head = chunked();
        head.headers_mut().insert(CONTENT_LENGTH, 3.into());
        let head = finisher(&Method::HEAD, Version::HTTP_10)(head);
        assert!(!head.headers().contains_key(TRANSFER_ENCODING));
        assert_eq!(head.headers()[CONTENT_LENGTH], "3");
    }

    #[tokio::test]
    async fn content_declared_empty_is_read_before_the_head_over_http1() {
        let read = |body: Frames| async move {
            let mut response = Response::new(Body::new(body));
            response.headers_mut().insert(CONTENT_LENGTH, 0.into());
            let Ok(response) = read_declared_empty(Ok(finish::<true>(response))).await;
            response
        };
        for (pieces, trailers) in [(&[][..], false), (&["", ""], true)] {
            let response = read(Frames::new(pieces, trailers)).await;
            assert_eq!(response.status(), StatusCode::OK, "{pieces:?} {trailers}");
            assert_eq!(response.headers()[CONTENT_LENGTH], "0");
            assert!(response.body().is_end_stream());
        }
        for failing in [
            Frames::new(&["abc"], false),
            Frames::new(&[], false).failing(),
        ] {
            let response = read(failing).await;
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        }
        // A size hint of 0 is only the body's word.
        let mut hinted = Frames::new(&["x"], false);
        hinted.exact = Some(0);
        let response = read(hinted).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn mapped_addresses_become_ipv4() {
        let mapped = "[::ffff:192.0.2.1]:443".parse().unwrap();
        assert_eq!(canonical(mapped), "192.0.2.1:443".parse().unwrap());
        let native = "[2001:db8::1]:443".parse().unwrap();
        assert_eq!(canonical(native), native);
    }
}
