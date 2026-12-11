//! What Hyper does to the heads of HTTP/2 messages and h3 leaves to the server.

use axum::response::Response;
use h3::ext::Protocol;
use http::{
    HeaderName, HeaderValue,
    header::{CONNECTION, DATE, TE, TRANSFER_ENCODING, UPGRADE},
    request::Parts,
};
use std::time::SystemTime;

/// Fields about an HTTP/1.1 connection, which make an HTTP/3 message malformed (RFC 9114 section
/// 4.2).
const CONNECTION_FIELDS: [HeaderName; 5] = [
    CONNECTION,
    TRANSFER_ENCODING,
    UPGRADE,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
];

/// Check what h3 leaves to the server of a request head, and return the length that it declares for
/// its body.
///
/// Fails when the head is malformed. An application could otherwise forward it as an HTTP/1.1
/// message that means something else, or take it for a request that it is not.
pub(super) fn check(head: &Parts) -> Result<Option<u64>, &'static str> {
    // h3 gives a `:protocol` field that it knows as an extension, whatever the method. It belongs to
    // extended CONNECT (RFC 9220), which a client may use only after
    // `SETTINGS_ENABLE_CONNECT_PROTOCOL`, which the server does not send. Without it, the field is
    // an undefined pseudo-header field, which makes the request malformed (RFC 9114 section 4.3).
    if head.extensions.get::<Protocol>().is_some() {
        return Err("the request head has a :protocol field");
    }
    let headers = &head.headers;
    if CONNECTION_FIELDS
        .iter()
        .any(|name| headers.contains_key(name))
    {
        return Err("the request head has a field about an HTTP/1.1 connection");
    }
    if headers.get_all(TE).iter().any(|value| value != "trailers") {
        return Err("the request head has a TE field other than `trailers`");
    }
    crate::fields::declared_length(headers)
}

/// Make the application's response one that HTTP/3 can carry.
///
/// `context::finish` has replaced an informational status already.
pub(super) fn prepare(mut response: Response) -> Response {
    let headers = response.headers_mut();
    // Middleware written for HTTP/1.1 may add them.
    for name in CONNECTION_FIELDS {
        headers.remove(name);
    }
    headers.entry(DATE).or_insert_with(|| {
        HeaderValue::try_from(httpdate::fmt_http_date(SystemTime::now()))
            .expect("a formatted date is a valid value")
    });
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(fields: &[(&'static str, &'static str)]) -> Parts {
        let mut request = http::Request::builder();
        for (name, value) in fields {
            request = request.header(*name, HeaderValue::from_static(value));
        }
        request.body(()).unwrap().into_parts().0
    }

    #[test]
    fn content_length_is_read_from_well_formed_heads() {
        for (fields, expected) in [
            (&[][..], None),
            (&[("te", "trailers")], None),
            (&[("content-length", "0")], Some(0)),
            (&[("content-length", "12")], Some(12)),
            (
                &[("content-length", "12"), ("content-length", "12")],
                Some(12),
            ),
        ] {
            assert_eq!(check(&head(fields)), Ok(expected), "{fields:?}");
        }
    }

    #[test]
    fn malformed_heads_are_refused() {
        for fields in [
            &[("connection", "close")][..],
            &[("transfer-encoding", "chunked")],
            &[("upgrade", "websocket")],
            &[("keep-alive", "timeout=5")],
            &[("proxy-connection", "keep-alive")],
            &[("te", "gzip")],
            &[("te", "trailers"), ("te", "gzip")],
            &[("content-length", "")],
            &[("content-length", "+1")],
            &[("content-length", "1, 1")],
            &[("content-length", "99999999999999999999")],
            &[("content-length", "1"), ("content-length", "2")],
        ] {
            assert!(check(&head(fields)).is_err(), "{fields:?}");
        }
        for protocol in [
            Protocol::CONNECT_IP,
            Protocol::CONNECT_UDP,
            Protocol::WEB_TRANSPORT,
            Protocol::WEBSOCKET,
        ] {
            let mut head = head(&[]);
            head.extensions.insert(protocol);
            assert!(check(&head).is_err(), "{protocol:?}");
        }
    }
}
