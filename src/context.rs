//! What every listener does to requests before the application sees them, and to its responses.

use crate::fields;
use axum::{
    body::{Body, Bytes, HttpBody},
    extract::ConnectInfo,
    http::{
        HeaderMap, HeaderValue, Method, Request, StatusCode, Version,
        header::{CONTENT_LENGTH, COOKIE, TRANSFER_ENCODING},
    },
    response::{IntoResponse, Response},
};
use futures_util::future::Either;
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

type Routed = <MapResponse<axum::Router, Finish> as Service<Request<Body>>>::Future;

/// The application as seen by one connection.
#[derive(Clone)]
pub(crate) struct Connection {
    app: axum::Router,
    peer: SocketAddr,
    security: Security,
}

impl Connection {
    pub(crate) fn new(app: axum::Router, peer: SocketAddr, security: Security) -> Self {
        Self {
            app,
            peer: canonical(peer),
            security,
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
        let (mut parts, body) = request.into_parts();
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
        Either::Right(MapResponse::new(self.app.clone(), finish).call(request))
    }
}

/// How to finish the response to a request: by its method, and whether HTTP/1 carries it.
fn finisher(method: &Method, version: Version) -> Finish {
    match (method, fields::is_http1(version)) {
        (&Method::HEAD, true) => finish_head::<true>,
        (&Method::HEAD, false) => finish_head::<false>,
        (&Method::CONNECT, true) => finish_connect::<true>,
        (&Method::CONNECT, false) => finish_connect::<false>,
        (_, true) => finish::<true>,
        (_, false) => finish::<false>,
    }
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
            let length = response.body().size_hint().exact();
            frame::<HTTP1>(response.headers_mut(), length);
            if !response.body().is_end_stream()
                && let Ok(Some(declared)) = fields::declared_length(response.headers())
            {
                // Hyper's HTTP/1.1 sends no content after a length of 0, and drops the body
                // without reading it. In chunks, it reads the body, which fails if it has content.
                if HTTP1 && declared == 0 && length.is_none() {
                    response.headers_mut().remove(CONTENT_LENGTH);
                }
                response = response.map(|body| Body::new(DeclaredLength::new(body, declared)));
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
/// Over HTTP/1, a `Transfer-Encoding` of the application's is its choice of framing, which takes
/// precedence over a length (RFC 9112 section 6.3). Hyper then sends the content in chunks, with
/// its trailers and any other coding. Without the `Content-Length` that Axum's handlers add beside
/// it, Hyper does not close the connection. HTTP/2 and HTTP/3 have no `Transfer-Encoding`.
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
/// and the HTTP/3 bridge resets its stream.
struct DeclaredLength {
    body: Body,
    declared: u64,
    /// What the declared length leaves to come.
    remaining: u64,
    /// The data that reaches the length, held until the body ends. Hyper's HTTP/1.1 takes it for
    /// the last, and drops the body without asking whether more comes.
    last: Option<Bytes>,
    /// Set once the body has ended, to the trailers that are still to give.
    ended: Option<Option<HeaderMap>>,
}

impl DeclaredLength {
    fn new(body: Body, declared: u64) -> Self {
        Self {
            body,
            declared,
            remaining: declared,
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
        if self.remaining == 0 {
            self.last = Some(data);
            return Ok(None);
        }
        Ok(Some(data))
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
                Some(Err(error)) => return Poll::Ready(Some(Err(error))),
            };
            match next {
                Ok(Some(frame)) => return Poll::Ready(Some(Ok(frame))),
                // The data that reached the length is held, or the body ended without trailers.
                Ok(None) => {}
                Err(error) => {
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
        self.body.size_hint()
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

    #[tokio::test]
    async fn content_fails_unless_it_has_its_declared_length() {
        use http_body_util::{BodyExt, StreamBody};

        let trailers = || HeaderMap::from_iter([(COOKIE, HeaderValue::from_static("a=1"))]);
        let stream = |pieces: &[&'static str], with_trailers: bool| {
            let data = pieces.iter().map(|piece| Frame::data(Bytes::from(*piece)));
            let frames: Vec<Result<_, Infallible>> = data
                .chain(with_trailers.then(|| Frame::trailers(trailers())))
                .map(Ok)
                .collect();
            Body::new(StreamBody::new(futures_util::stream::iter(frames)))
        };
        let declaring = |body: Body, declared: u64| {
            let mut response = Response::new(body);
            response
                .headers_mut()
                .insert(CONTENT_LENGTH, declared.into());
            finish::<false>(response).into_body()
        };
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
            for with_trailers in [false, true] {
                let body = declaring(stream(pieces, with_trailers), declared);
                let collected = body.collect().await;
                let case = format!("{pieces:?} {declared} {with_trailers}");
                assert_eq!(collected.is_ok(), complete, "{case}");
                if let Ok(collected) = collected {
                    assert_eq!(collected.trailers().is_some(), with_trailers, "{case}");
                    assert_eq!(collected.to_bytes(), pieces.concat(), "{case}");
                }
            }
        }
        // The protocols ask for the end of content that is short, and get the failure.
        assert!(!declaring(stream(&[], false), 3).is_end_stream());
        // Hyper's HTTP/1.1 sends data that reaches the length as the last, so it comes once the
        // content has ended, as the end.
        let mut body = declaring(stream(&["abc", "d"], false), 3);
        assert!(body.frame().await.unwrap().is_err());
        let mut body = declaring(stream(&["abc"], false), 3);
        let last = body.frame().await.unwrap().unwrap();
        assert_eq!(last.into_data().unwrap(), "abc");
        assert!(body.is_end_stream());
    }

    #[tokio::test]
    async fn content_of_known_length_is_checked_too() {
        use http_body_util::BodyExt;

        /// Content shorter than its size hint says.
        struct Short(Option<Bytes>);

        impl HttpBody for Short {
            type Data = Bytes;
            type Error = Infallible;

            fn poll_frame(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
                Poll::Ready(self.0.take().map(|data| Ok(Frame::data(data))))
            }

            fn size_hint(&self) -> SizeHint {
                SizeHint::with_exact(3)
            }
        }

        let response = finish::<false>(Response::new(Body::new(Short(Some("ab".into())))));
        assert_eq!(response.headers()[CONTENT_LENGTH], "3");
        assert!(response.into_body().collect().await.is_err());
    }

    #[test]
    fn content_declared_empty_goes_in_chunks_over_http1() {
        let response = || {
            let stream = futures_util::stream::empty::<Result<Bytes, Infallible>>();
            let mut response = Response::new(Body::from_stream(stream));
            response.headers_mut().insert(CONTENT_LENGTH, 0.into());
            response
        };
        // Hyper would send the length, and drop the content without reading it.
        assert!(
            !finish::<true>(response())
                .headers()
                .contains_key(CONTENT_LENGTH)
        );
        assert_eq!(finish::<false>(response()).headers()[CONTENT_LENGTH], "0");
        // Content that is known to be empty keeps its length.
        let mut empty = Response::new(Body::empty());
        empty.headers_mut().insert(CONTENT_LENGTH, 0.into());
        assert_eq!(finish::<true>(empty).headers()[CONTENT_LENGTH], "0");
    }

    #[test]
    fn mapped_addresses_become_ipv4() {
        let mapped = "[::ffff:192.0.2.1]:443".parse().unwrap();
        assert_eq!(canonical(mapped), "192.0.2.1:443".parse().unwrap());
        let native = "[2001:db8::1]:443".parse().unwrap();
        assert_eq!(canonical(native), native);
    }
}
