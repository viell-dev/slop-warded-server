//! Clients and applications that misbehave.

mod common;

use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, Version, header},
    response::Response,
    routing::{get as axum_get, post},
};
use common::{
    Authority, BoxError, Client, DATA, HTTP2_PREFACE, Running, UNKNOWN, VERSIONS, channel, chunk,
    frame, get, headers_frame, request, text,
};
use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{mpsc, watch},
    task::JoinSet,
};
use warded_server::Limits;

/// `H3_NO_ERROR` and `H3_EXCESSIVE_LOAD` (RFC 9114 section 8.1).
const NO_ERROR: quinn::VarInt = quinn::VarInt::from_u32(0x100);
const EXCESSIVE_LOAD: quinn::VarInt = quinn::VarInt::from_u32(0x107);

/// A `content-length` field: its name from the static table and a literal value.
fn content_length(value: &str) -> Vec<u8> {
    let mut field = vec![0x54, value.len().try_into().unwrap()];
    field.extend_from_slice(value.as_bytes());
    field
}

/// A field with a literal name and value, each shorter than 127 bytes.
fn field(name: &str, value: &str) -> Vec<u8> {
    // The length of the name begins in the last three bits of the first byte.
    let mut field = match name.len() {
        length @ ..7 => vec![0x20 | length as u8],
        length => vec![0x27, (length - 7).try_into().unwrap()],
    };
    field.extend_from_slice(name.as_bytes());
    field.push(value.len().try_into().unwrap());
    field.extend_from_slice(value.as_bytes());
    field
}

/// Send bytes on a request stream, end it, and return everything the server sends back.
async fn raw(quic: &quinn::Connection, bytes: &[u8]) -> Result<Vec<u8>, BoxError> {
    common::soon(async {
        let (mut send, mut receive) = quic.open_bi().await?;
        send.write_all(bytes).await?;
        send.finish()?;
        Ok(receive.read_to_end(1 << 20).await?)
    })
    .await
}

/// Whether the server reset the request stream as malformed, with `H3_MESSAGE_ERROR`.
fn is_malformed(response: &Result<Vec<u8>, BoxError>) -> bool {
    let malformed = h3::error::Code::H3_MESSAGE_ERROR.value();
    response.as_ref().is_err_and(|error| {
        matches!(error.downcast_ref(), Some(quinn::ReadToEndError::Read(quinn::ReadError::Reset(code)))
            if code.into_inner() == malformed)
    })
}

/// Whether a raw response begins with a HEADERS frame whose status field is this one.
///
/// h3 encodes the statuses used here as an index into QPACK's static table, or with their name
/// from it and a literal value.
fn has_status(response: &[u8], status: StatusCode) -> bool {
    let indexed = match status {
        StatusCode::OK => Some(0xd9),
        StatusCode::BAD_REQUEST => Some(0xff),
        _ => None,
    };
    let literal = status.as_str().as_bytes();
    let head = &response[..response.len().min(24)];
    head.first() == Some(&1)
        && (indexed.is_some_and(|byte| head.contains(&byte))
            || head.windows(literal.len()).any(|window| window == literal)
            || huffman(status)
                .is_some_and(|coded| head.windows(coded.len()).any(|window| window == coded)))
}

/// The Huffman coding of a status, where h3 uses it.
fn huffman(status: StatusCode) -> Option<&'static [u8]> {
    match status {
        StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE => Some(&[0x69, 0x90, 0xff]),
        _ => None,
    }
}

fn echo() -> axum::Router {
    axum::Router::new()
        .route("/", axum_get(|| async { "fine" }))
        .route("/echo", post(|body: Bytes| async move { body }))
}

#[tokio::test]
async fn an_oversized_head_is_refused() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    for version in [Version::HTTP_11, Version::HTTP_2] {
        let mut client = Client::connect(version, running.https, &authority)
            .await
            .unwrap();
        let mut request = get("/");
        let value = HeaderValue::try_from("x".repeat(40_000)).unwrap();
        request.headers_mut().insert("x-large", value);
        let response = client.send(request).await.unwrap();
        let expected = StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE;
        assert_eq!(response.status(), expected, "{version:?}");
    }
}

/// Hyper's own limit lets through up to about twice as much, depending on the limit and on what
/// the connection carried before.
#[tokio::test]
async fn an_http1_head_above_the_limit_is_refused() {
    // Without whitespace before the values, which is not counted.
    const FIRST: &str = "GET / HTTP/1.1\r\nhost:localhost\r\n\r\n";
    const ORIGIN: &str = "GET / HTTP/1.1\r\nhost:localhost\r\nconnection:close\r\nx-large:";
    // The parser adds a slash, which is not the client's.
    const ABSOLUTE: &str =
        "GET http://localhost HTTP/1.1\r\nhost:localhost\r\nconnection:close\r\nx-large:";
    const END: &str = "\r\n\r\n";

    let authority = Authority::new();
    for limit in [10_000, 32 * 1024] {
        let mut limits = Limits::default();
        limits.head_bytes = limit;
        let server = common::server(&authority)
            .limits(limits)
            .serve_http((Ipv4Addr::LOCALHOST, 0).into());
        let running = Running::start(server, echo());
        let limit = limit as usize;
        for (start, size, expected) in [
            (ORIGIN, limit, "200"),
            (ORIGIN, limit + 1, "431"),
            (ORIGIN, limit * 3 / 2, "431"),
            (ABSOLUTE, limit, "200"),
            (ABSOLUTE, limit * 3 / 2, "431"),
        ] {
            let value = "x".repeat(size - start.len() - END.len());
            for before in ["", FIRST] {
                let requests = format!("{before}{start}{value}{END}");
                let replies = common::cleartext(running.http.unwrap(), &requests).await;
                let last = replies.rsplit("HTTP/1.1 ").next().unwrap();
                assert!(
                    last.starts_with(expected),
                    "{size} bytes with a limit of {limit}: {last}"
                );
            }
        }
    }
}

#[tokio::test]
async fn an_http2_preface_can_arrive_in_pieces() {
    /// The type of the first frame that the server sends.
    async fn first_frame(mut stream: impl AsyncRead + AsyncWrite + Unpin, pieces: &[&[u8]]) -> u8 {
        for piece in pieces {
            stream.write_all(piece).await.unwrap();
            stream.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut header = [0; 9];
        common::soon(stream.read_exact(&mut header)).await.unwrap();
        header[3]
    }

    const SETTINGS: u8 = 4;
    let authority = Authority::new();
    let server = common::server(&authority).serve_http((Ipv4Addr::LOCALHOST, 0).into());
    let running = Running::start(server, echo());
    let settings = [0, 0, 0, SETTINGS, 0, 0, 0, 0, 0];
    // After the method, inside and after the version, and before the last byte.
    for length in [3, 12, 18, 23] {
        let (start, rest) = HTTP2_PREFACE.split_at(length);
        let pieces = [start, rest, &settings];
        let cleartext = TcpStream::connect(running.http.unwrap()).await.unwrap();
        cleartext.set_nodelay(true).unwrap();
        assert_eq!(first_frame(cleartext, &pieces).await, SETTINGS, "{length}");
        let https = common::tls(running.https, &authority, b"h2").await.unwrap();
        assert_eq!(first_frame(https, &pieces).await, SETTINGS, "{length}");
    }
}

#[tokio::test]
async fn a_small_http3_head_that_decodes_to_a_large_one_is_refused() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let (_endpoint, _) = common::quic(running.https, &authority).await.unwrap();
    let mut client = common::http3(running.https, &authority).await.unwrap();
    // Each byte is a whole strict-transport-security field.
    let accordion = headers_frame("GET", "/", &[0xfa; 2_000]);
    let response = raw(&client.quic, &accordion).await.unwrap();
    assert!(
        has_status(&response, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE),
        "{response:02x?}"
    );
    // The control: a head within the limit, and other requests on the same connection.
    let response = raw(&client.quic, &headers_frame("GET", "/", &[0xfa; 20])).await;
    assert!(has_status(&response.unwrap(), StatusCode::OK));
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn a_malformed_http3_body_is_not_a_complete_one() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let accepted = [
        // Complete bodies, with and without a declared length.
        [
            headers_frame("POST", "/echo", &[]),
            frame(DATA, 5, b"hello"),
        ]
        .concat(),
        [
            headers_frame("POST", "/echo", &content_length("5")),
            frame(DATA, 5, b"hello"),
        ]
        .concat(),
        [
            headers_frame("POST", "/echo", &content_length("5")),
            frame(DATA, 2, b"he"),
            frame(DATA, 3, b"llo"),
        ]
        .concat(),
        // Empty DATA frames, which h3 takes for the end.
        [
            headers_frame("POST", "/echo", &content_length("5")),
            frame(DATA, 0, b""),
            frame(DATA, 5, b"hello"),
            frame(DATA, 0, b""),
        ]
        .concat(),
        // Frames that mean nothing, which are larger than any limit.
        [
            frame(UNKNOWN, 3_000_000, &[0; 3_000_000]),
            headers_frame("POST", "/echo", &content_length("5")),
            frame(UNKNOWN, 3_000_000, &[0; 3_000_000]),
            frame(DATA, 5, b"hello"),
            frame(UNKNOWN, 3_000_000, &[0; 3_000_000]),
        ]
        .concat(),
    ];
    for bytes in accepted {
        let client = common::http3(running.https, &authority).await.unwrap();
        let response = raw(&client.quic, &bytes).await.unwrap();
        assert!(has_status(&response, StatusCode::OK), "{bytes:02x?}");
        // Grease frames may surround the DATA frame.
        assert!(response.windows(5).any(|window| window == b"hello"));
    }
    let malformed = [
        // The stream ends inside a DATA frame: without any of it, and with a part.
        [headers_frame("POST", "/echo", &[]), frame(DATA, 22, b"")].concat(),
        [
            headers_frame("POST", "/echo", &[]),
            frame(DATA, 22, b"hello"),
        ]
        .concat(),
        // The body is shorter and longer than declared.
        [
            headers_frame("POST", "/echo", &content_length("6")),
            frame(DATA, 5, b"hello"),
        ]
        .concat(),
        [
            headers_frame("POST", "/echo", &content_length("4")),
            frame(DATA, 5, b"hello"),
        ]
        .concat(),
        // The stream ends inside a frame that means nothing.
        [
            headers_frame("POST", "/echo", &[]),
            frame(DATA, 5, b"hello"),
            frame(UNKNOWN, 5, b"rest"),
        ]
        .concat(),
    ];
    for bytes in malformed {
        let client = common::http3(running.https, &authority).await.unwrap();
        // Either an error response or an HTTP/3 error, but never the echo of a partial body.
        if let Ok(response) = raw(&client.quic, &bytes).await {
            assert!(!has_status(&response, StatusCode::OK), "{response:02x?}");
        }
    }
    // Nothing above harmed the server.
    let mut client = common::http3(running.https, &authority).await.unwrap();
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn a_malformed_http3_head_does_not_reach_the_application() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let mut client = common::http3(running.https, &authority).await.unwrap();
    let with_body = |more: &[u8]| {
        [
            headers_frame("POST", "/echo", more),
            frame(DATA, 5, b"hello"),
        ]
        .concat()
    };
    // The control: a Host field that names the host of :authority.
    let response = raw(&client.quic, &with_body(&field("host", "localhost"))).await;
    assert!(has_status(&response.unwrap(), StatusCode::OK));
    let two = |one: Vec<u8>, other: Vec<u8>| [one, other].concat();
    for more in [
        field("transfer-encoding", "chunked"),
        two(content_length("5"), content_length("6")),
        content_length("+5"),
        field("x-tenant", "acme "),
        field("x-tenant", "\tacme"),
        // Several Host fields.
        two(field("host", "localhost"), field("host", "other.example")),
        two(field("host", "localhost"), field("host", "localhost")),
        // h3 knows these, and puts them in the extensions of a POST.
        field(":protocol", "webtransport"),
        field(":protocol", "connect-udp"),
        // Repeated pseudo-header fields.
        field(":path", "/admin"),
        field(":authority", "localhost"),
    ] {
        let bytes = with_body(&more);
        let response = raw(&client.quic, &bytes).await;
        assert!(is_malformed(&response), "{more:02x?}: {response:?}");
    }
    // A :path of only a query, and the control with a path.
    for path in ["?q=1", "?"] {
        let response = raw(&client.quic, &headers_frame("GET", path, &[])).await;
        assert!(is_malformed(&response), "{path}: {response:?}");
    }
    let response = raw(&client.quic, &headers_frame("GET", "/?q=1", &[])).await;
    assert!(has_status(&response.unwrap(), StatusCode::OK));
    // GET / over https, with the :authority after another field.
    let host = [&[0x50, 9][..], b"localhost"].concat();
    let block = [
        &[0, 0, 0xd7, 0xd1, 0xc1][..],
        &field("x-tenant", "acme"),
        &host,
    ]
    .concat();
    let response = raw(&client.quic, &frame(1, block.len() as u64, &block)).await;
    assert!(is_malformed(&response), "{response:?}");
    // GET / over https, without :authority or Host, which h3 refuses itself, and with an
    // :authority that is not a host.
    let invalid = [&[0x50, 4][..], b"a[b]"].concat();
    for authority in [&[][..], &invalid] {
        let block = [&[0, 0, 0xd7, 0xd1][..], authority, &[0xc1]].concat();
        let bytes = frame(1, block.len() as u64, &block);
        assert!(raw(&client.quic, &bytes).await.is_err(), "{block:02x?}");
    }
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn a_truncated_http3_body_leaves_its_connection_usable() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let mut client = common::http3(running.https, &authority).await.unwrap();
    let truncated = [headers_frame("POST", "/echo", &[]), frame(DATA, 22, b"")].concat();
    let response = raw(&client.quic, &truncated).await.unwrap();
    assert!(
        has_status(&response, StatusCode::BAD_REQUEST),
        "{response:02x?}"
    );
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn an_http3_client_can_finish_a_body_that_is_not_read() {
    let authority = Authority::new();
    let app = axum::Router::new().fallback(|| async { "unread" });
    let running = Running::start(common::server(&authority), app);
    let client = common::http3(running.https, &authority).await.unwrap();
    let (mut send, mut receive) = client.quic.open_bi().await.unwrap();
    send.write_all(&headers_frame("POST", "/", &[]))
        .await
        .unwrap();
    let head = common::soon(receive.read_chunk(1024, true)).await.unwrap();
    assert!(has_status(&head.unwrap().bytes, StatusCode::OK));
    // More than all windows together.
    let body = frame(DATA, 12_000_000, &vec![0; 12_000_000]);
    common::soon(send.write_all(&body)).await.unwrap();
    send.finish().unwrap();
    // It was not told to stop.
    assert_eq!(common::soon(send.stopped()).await.unwrap(), None);
}

#[tokio::test]
async fn an_http3_client_can_finish_after_trailers_that_are_not_read() {
    let authority = Authority::new();
    let app = axum::Router::new()
        .route("/unread", post(|| async {}))
        .route(
            "/data",
            post(|request: axum::extract::Request| async {
                let mut body = request.into_body();
                assert_eq!(chunk(&mut body).await.unwrap(), "hello");
            }),
        );
    let running = Running::start(common::server(&authority), app);
    let client = common::http3(running.https, &authority).await.unwrap();
    for path in ["/unread", "/data"] {
        let (mut send, mut receive) = client.quic.open_bi().await.unwrap();
        // x: y, with a literal name and value.
        let trailers = frame(1, 6, &[0, 0, 0x21, b'x', 1, b'y']);
        let request = [
            headers_frame("POST", path, &[]),
            frame(DATA, 5, b"hello"),
            trailers,
        ];
        // The trailers are incomplete for longer than the client may be silent.
        let request = request.concat();
        let (last, request) = request.split_last().unwrap();
        send.write_all(&request[..request.len() - 3]).await.unwrap();
        let response = common::soon(receive.read_to_end(1024)).await.unwrap();
        assert!(has_status(&response, StatusCode::OK), "{response:02x?}");
        for byte in &request[request.len() - 3..] {
            tokio::time::sleep(Duration::from_secs(2)).await;
            send.write_all(&[*byte]).await.unwrap();
        }
        send.write_all(&[*last]).await.unwrap();
        send.finish().unwrap();
        assert_eq!(common::soon(send.stopped()).await.unwrap(), None, "{path}");
    }
}

#[tokio::test]
async fn dropping_a_partly_read_http3_body_does_not_fail_the_request() {
    let authority = Authority::new();
    let app = axum::Router::new().fallback(|request: axum::extract::Request| async {
        // Leaves a read in progress.
        let mut body = request.into_body();
        let first = chunk(&mut body).await.unwrap();
        assert!(first.starts_with(b"first"));
        "enough"
    });
    let running = Running::start(common::server(&authority), app);
    let client = common::http3(running.https, &authority).await.unwrap();
    let (mut send, mut receive) = client.quic.open_bi().await.unwrap();
    let request = [
        headers_frame("POST", "/", &[]),
        frame(DATA, 5, b"first"),
        frame(DATA, 6, b"second"),
    ];
    send.write_all(&request.concat()).await.unwrap();
    let response = common::soon(receive.read_to_end(1024)).await.unwrap();
    assert!(has_status(&response, StatusCode::OK), "{response:02x?}");
    // The client does not finish, and is told after a while that it need not.
    let code = common::soon(send.stopped()).await.unwrap();
    assert_eq!(code, Some(NO_ERROR));
}

/// Send the beginning of a frame that declares a length beyond any limit, and return the code with
/// which the server stops it.
async fn stopped(quic: &quinn::Connection, before: &[u8], kind: u8) -> Option<quinn::VarInt> {
    let (mut send, _receive) = quic.open_bi().await.unwrap();
    send.write_all(before).await.unwrap();
    send.write_all(&frame(kind, 1 << 29, &[0; 1_000]))
        .await
        .unwrap();
    common::soon(send.stopped()).await.unwrap()
}

#[tokio::test]
async fn an_http3_frame_that_declares_too_much_is_refused_before_it_arrives() {
    const HEADERS: u8 = 1;
    const SETTINGS: u8 = 4;

    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let mut client = common::http3(running.https, &authority).await.unwrap();
    // A head, and trailers after a body.
    let head = headers_frame("POST", "/echo", &[]);
    let body = [head, frame(DATA, 5, b"hello")].concat();
    for before in [&[][..], &body] {
        let code = stopped(&client.quic, before, HEADERS).await;
        assert_eq!(code, Some(EXCESSIVE_LOAD));
    }
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");

    // A control stream, whose connection fails with it.
    let (_endpoint, quic) = common::quic(running.https, &authority).await.unwrap();
    let mut control = quic.open_uni().await.unwrap();
    let settings = frame(SETTINGS, 1 << 29, &[0; 1_000]);
    let beginning = [&[0][..], &settings].concat();
    control.write_all(&beginning).await.unwrap();
    common::soon(quic.closed()).await;
}

#[tokio::test]
async fn a_head_within_twice_the_limit_gets_a_response() {
    let authority = Authority::new();
    let mut limits = Limits::default();
    limits.head_bytes = 1_000;
    let running = Running::start(common::server(&authority).limits(limits), echo());
    let client = common::http3(running.https, &authority).await.unwrap();
    // x: a literal name and a value of three times 126 bytes.
    let field = [&[0x21, b'x', 126][..], &[b'x'; 126]].concat();
    for (fields, status) in [
        (2, StatusCode::OK),
        (10, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE),
    ] {
        let head = headers_frame("GET", "/", &field.repeat(fields));
        let response = raw(&client.quic, &head).await.unwrap();
        assert!(has_status(&response, status), "{response:02x?}");
    }
    let head = headers_frame("GET", "/", &field.repeat(20));
    assert!(raw(&client.quic, &head).await.is_err());
}

/// Send on all streams until the server does not let the client send more, and count the bytes.
async fn send_until_full(streams: Vec<quinn::SendStream>, data: Bytes) -> (usize, JoinSet<()>) {
    let sent = Arc::new(AtomicUsize::new(0));
    let mut sending = JoinSet::new();
    for mut stream in streams {
        let (data, sent) = (data.clone(), sent.clone());
        sending.spawn(async move {
            let mut rest = &data[..];
            while !rest.is_empty() {
                let written = stream.write(rest).await.unwrap();
                rest = &rest[written..];
                sent.fetch_add(written, Ordering::Relaxed);
            }
            // Ending it would let the handler go on.
            std::future::pending::<()>().await;
        });
    }
    common::soon(async {
        let mut before = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            match sent.load(Ordering::Relaxed) {
                now if now == before => return (now, sending),
                now => before = now,
            }
        }
    })
    .await
}

#[tokio::test]
async fn unread_http3_requests_do_not_fill_the_memory() {
    let authority = Authority::new();
    let app = axum::Router::new().fallback(|request: axum::extract::Request| async {
        let _unread = request;
        std::future::pending::<()>().await;
    });
    let running = Running::start(common::server(&authority), app);
    let client = common::http3(running.https, &authority).await.unwrap();
    // Nothing reads what DATAGRAM frames would bring.
    assert_eq!(client.quic.max_datagram_size(), None);

    let (mut streams, mut responses) = (Vec::new(), Vec::new());
    for _ in 0..12 {
        let (mut send, receive) = client.quic.open_bi().await.unwrap();
        send.write_all(&headers_frame("POST", "/", &[]))
            .await
            .unwrap();
        streams.push(send);
        responses.push(receive);
    }
    let data = frame(DATA, 1 << 29, &[0; 1_200_000]);
    let (sent, _sending) = send_until_full(streams, data.into()).await;
    // All streams together hold 10 MB of these 14 MB.
    assert!((8_000_000..11_000_000).contains(&sent), "{sent}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http3_requests_in_small_packets_do_not_fill_the_memory() {
    const STREAMS: usize = 8;

    let authority = Authority::new();
    let (release, released) = watch::channel(false);
    let (report, mut reports) = mpsc::unbounded_channel();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (mut released, report) = (released.clone(), report.clone());
        async move {
            let mut body = request.into_body();
            released.wait_for(|released| *released).await.unwrap();
            report.send(chunk(&mut body).await.unwrap().len()).unwrap();
            std::future::pending::<()>().await;
        }
    });
    let running = Running::start(common::server(&authority), app);
    let client = common::http3(running.https, &authority).await.unwrap();

    // Quinn keeps the content of many small packets as one piece.
    let data = frame(DATA, 60, &[0; 60]).repeat(8);
    let (mut streams, mut responses, mut sent) = (Vec::new(), Vec::new(), 0);
    for _ in 0..STREAMS {
        let (mut send, receive) = client.quic.open_bi().await.unwrap();
        send.write_all(&headers_frame("POST", "/", &[]))
            .await
            .unwrap();
        for _ in 0..2_100 {
            let frames = client.quic.stats().frame_tx.stream;
            send.write_all(&data).await.unwrap();
            sent += data.len();
            while client.quic.stats().frame_tx.stream == frames {
                tokio::task::yield_now().await;
            }
        }
        streams.push(send);
        responses.push(receive);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Reading a little must not make room for a lot.
    release.send(true).unwrap();
    let mut read = 0;
    for _ in 0..STREAMS {
        read += common::soon(reports.recv()).await.unwrap();
    }
    let data = frame(DATA, 1 << 29, &[0; 3_000_000]);
    let (more, _sending) = send_until_full(streams, data.into()).await;
    let unread = sent + more - read;
    assert!((8_000_000..11_000_000).contains(&unread), "{unread}");
}

#[tokio::test]
async fn a_piece_of_an_http3_body_does_not_keep_its_packet() {
    let authority = Authority::new();
    let app = axum::Router::new().fallback(|request: axum::extract::Request| async {
        let mut body = request.into_body();
        let piece = chunk(&mut body).await.unwrap();
        drop(body);
        let memory = piece.try_into_mut().unwrap().capacity();
        assert!(memory <= 64, "{memory}");
    });
    let running = Running::start(common::server(&authority), app);
    let client = common::http3(running.https, &authority).await.unwrap();
    let request = [
        headers_frame("POST", "/", &[]),
        frame(DATA, 1, b"a"),
        frame(UNKNOWN, 1_000, &[0; 1_000]),
    ];
    let response = raw(&client.quic, &request.concat()).await.unwrap();
    assert!(has_status(&response, StatusCode::OK), "{response:02x?}");
}

#[tokio::test]
async fn an_http3_connection_outlives_abandoned_request_heads() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let mut client = common::http3(running.https, &authority).await.unwrap();
    // Far above 1 000, where the server once gave up, as some may still be on their way at the end.
    for _ in 0..2_000 {
        let (mut send, _receive) = common::soon(client.quic.open_bi()).await.unwrap();
        send.write_all(&[1]).await.unwrap();
        send.reset(0x10c_u32.into()).unwrap();
    }
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn an_http3_connection_outlives_requests_that_are_answered_without_the_application() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let mut client = common::http3(running.https, &authority).await.unwrap();
    let oversized = headers_frame("GET", "/", &[0xfa; 2_000]);
    // A field name in upper case.
    let malformed = headers_frame("GET", "/", &[0x21, b'X', 1, b'x']);
    for _ in 0..1_001 {
        let response = raw(&client.quic, &oversized).await.unwrap();
        let expected = StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE;
        assert!(has_status(&response, expected), "{response:02x?}");
        assert!(raw(&client.quic, &malformed).await.is_err());
    }
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn a_failed_response_body_is_not_a_complete_one() {
    let authority = Authority::new();
    let app = axum::Router::new().fallback(|| async {
        let (mut sender, body) = channel();
        tokio::spawn(async move {
            sender.send_data("the beginning".into()).await.unwrap();
            // Let the beginning go out on its own.
            tokio::time::sleep(Duration::from_millis(50)).await;
            sender.abort("the source failed".into());
        });
        Response::new(body)
    });
    let running = Running::start(common::server(&authority), app);
    for version in VERSIONS {
        let mut client = Client::connect(version, running.https, &authority)
            .await
            .unwrap();
        let mut body = client.get("/").await.unwrap().into_body();
        assert_eq!(chunk(&mut body).await.unwrap(), "the beginning");
        assert!(text(Response::new(body)).await.is_err(), "{version:?}");
    }
}

#[tokio::test]
async fn a_client_that_still_sends_gets_the_whole_response() {
    const LENGTH: usize = 1_000_000;

    let authority = Authority::new();
    let app = axum::Router::new().fallback(|| async { vec![b'x'; LENGTH] });
    let server = common::server(&authority).serve_http(([127, 0, 0, 1], 0).into());
    let running = Running::start(server, app);
    let mut stream = tokio::net::TcpStream::connect(running.http.unwrap())
        .await
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    // The system takes what it can of the response, and the server does not read this.
    tokio::time::sleep(Duration::from_millis(200)).await;
    stream.write_all(&[b'x'; 100_000]).await.unwrap();
    let mut response = Vec::new();
    loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let mut piece = [0; 10_000];
        match common::soon(stream.read(&mut piece)).await.unwrap() {
            0 => break,
            length => response.extend_from_slice(&piece[..length]),
        }
    }
    let end_of_head = response.windows(4).position(|end| end == b"\r\n\r\n");
    let content = &response[end_of_head.unwrap() + 4..];
    assert!(content == [b'x'; LENGTH], "{}", content.len());
    drop(stream);
    common::soon(async {
        let mut client = Client::connect(Version::HTTP_11, running.https, &authority)
            .await
            .unwrap();
        client.get("/").await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_client_that_does_not_close_is_disconnected() {
    let authority = Authority::new();
    let mut limits = Limits::default();
    limits.connections = 1;
    let server = common::server(&authority)
        .limits(limits)
        .serve_http(([127, 0, 0, 1], 0).into());
    let running = Running::start(server, echo());
    let connect = || tokio::net::TcpStream::connect(running.http.unwrap());
    let mut stream = connect().await.unwrap();
    let request = b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    stream.write_all(request).await.unwrap();
    let mut response = Vec::new();
    common::soon(stream.read_to_end(&mut response))
        .await
        .unwrap();
    assert!(response.starts_with(b"HTTP/1.1 200"));
    // Its slot comes back although it keeps its side open.
    common::soon(async {
        loop {
            let mut next = connect().await.unwrap();
            let mut response = Vec::new();
            let answered = next.write_all(request).await.is_ok()
                && next.read_to_end(&mut response).await.is_ok()
                && response.starts_with(b"HTTP/1.1 200");
            if answered {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    drop(stream);
}

#[tokio::test]
async fn a_response_that_does_not_match_its_length_is_not_a_complete_one() {
    let authority = Authority::new();
    let declared = |length: &'static str, pieces: &'static [&'static str]| {
        axum_get(move || async move { ([(header::CONTENT_LENGTH, length)], stream(pieces)) })
    };
    let app = axum::Router::new()
        .route("/short", declared("5", &["abc"]))
        .route("/long", declared("2", &["abc"]))
        // Hyper's HTTP/1.1 takes data that reaches the length for the last, and a length of 0 for
        // no content to read.
        .route("/split", declared("3", &["abc", "d"]))
        .route("/zero", declared("0", &["abc"]))
        .route(
            "/hinted",
            axum_get(|| async { Hinted::body(0, &[Ok("x")]) }),
        )
        // HTTP/1.0 has no chunks, and frames this by its size hint.
        .route(
            "/chunked",
            axum_get(|| async {
                let content = Hinted::body(3, &[Ok("abc"), Err("the content failed")]);
                ([(header::TRANSFER_ENCODING, "chunked")], content)
            }),
        )
        .route("/right", declared("3", &["ab", "c"]))
        .route("/empty", declared("0", &[]));
    fn stream(pieces: &'static [&'static str]) -> Body {
        let (mut sender, body) = channel();
        tokio::spawn(async move {
            for piece in pieces {
                if sender.send_data((*piece).into()).await.is_err() {
                    break;
                }
            }
        });
        body
    }
    /// Content with this exact size hint.
    struct Hinted(
        u64,
        std::collections::VecDeque<Result<&'static str, &'static str>>,
    );
    impl Hinted {
        fn body(exact: u64, frames: &[Result<&'static str, &'static str>]) -> Body {
            Body::new(Self(exact, frames.iter().copied().collect()))
        }
    }
    impl http_body::Body for Hinted {
        type Data = Bytes;
        type Error = BoxError;

        fn poll_frame(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, BoxError>>> {
            let frame = self.1.pop_front().map(|frame| {
                frame
                    .map(|data| http_body::Frame::data(data.into()))
                    .map_err(BoxError::from)
            });
            std::task::Poll::Ready(frame)
        }

        fn size_hint(&self) -> http_body::SizeHint {
            http_body::SizeHint::with_exact(self.0)
        }
    }
    let server = common::server(&authority).serve_http(([127, 0, 0, 1], 0).into());
    let running = Running::start(server, app);
    let cases = [
        ("/short", None),
        ("/long", None),
        ("/split", None),
        ("/zero", None),
        ("/hinted", None),
        ("/chunked", None),
        ("/right", Some("abc")),
        ("/empty", Some("")),
    ];
    /// The content of a 200, or how the response failed.
    async fn outcome(response: Result<Response, BoxError>) -> String {
        let failure = |error: BoxError| match error.downcast_ref::<h3::error::StreamError>() {
            Some(h3::error::StreamError::RemoteTerminate { code, .. }) => code.to_string(),
            _ => "failed".to_owned(),
        };
        match response {
            Ok(response) if response.status() == StatusCode::OK => {
                text(response).await.unwrap_or_else(failure)
            }
            Ok(response) => response.status().to_string(),
            Err(error) => failure(error),
        }
    }
    for version in VERSIONS {
        for (path, expected) in cases {
            let mut client = Client::connect(version, running.https, &authority)
                .await
                .unwrap();
            let failed = match (version, path) {
                // Content declared to be empty is read before the head.
                (Version::HTTP_11, "/zero" | "/hinted") => "500 Internal Server Error",
                (Version::HTTP_3, _) => "H3_INTERNAL_ERROR",
                _ => "failed",
            };
            let actual = outcome(client.get(path).await).await;
            assert_eq!(actual, expected.unwrap_or(failed), "{version:?} {path}");
        }
    }
    // HTTP/1.0 ends content without a length with the connection, which cannot show a failure, so
    // these have one. `/chunked` fails before its head goes out, which closes the connection.
    for (path, head) in [
        ("/zero", Some("500 Internal Server Error")),
        ("/hinted", Some("500 Internal Server Error")),
        ("/chunked", None),
        ("/empty", Some("200 OK")),
    ] {
        let request = format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
        let response = common::cleartext(running.http.unwrap(), &request).await;
        let Some(status) = head else {
            assert_eq!(response, "", "{path}");
            continue;
        };
        let (head, content) = response.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        assert_eq!(lines.next(), Some(&*format!("HTTP/1.0 {status}")), "{path}");
        assert!(
            lines.any(|line| line == "content-length: 0"),
            "{path}: {head}"
        );
        assert_eq!(content, "", "{path}");
    }
    // What HTTP/2 sends, which a client that checks lengths, as Hyper's does, cannot show: a
    // reset with INTERNAL_ERROR, and not the end of the stream.
    for (path, expected) in cases {
        let block = common::http2_get(path);
        let exchange = common::raw_http2_exchange(running.http.unwrap(), &block).await;
        let expected = expected.map(|content| (Some(200), content.as_bytes().to_vec()));
        assert_eq!(exchange, expected.ok_or(2), "{path}");
    }
}

#[tokio::test]
async fn a_panicking_handler_fails_only_its_request() {
    async fn panicking() {
        panic!("expected by the test")
    }

    let authority = Authority::new();
    let app = echo().route("/panic", axum_get(panicking));
    let running = Running::start(common::server(&authority), app);
    for version in VERSIONS {
        let mut client = Client::connect(version, running.https, &authority)
            .await
            .unwrap();
        assert!(client.get("/panic").await.is_err(), "{version:?}");
        // HTTP/1.1 has only its connection to report the failure with.
        if version == Version::HTTP_11 {
            client = Client::connect(version, running.https, &authority)
                .await
                .unwrap();
        }
        let response = client.get("/").await.unwrap();
        assert_eq!(text(response).await.unwrap(), "fine", "{version:?}");
    }
}

#[tokio::test]
async fn the_connection_limit_covers_every_protocol() {
    let authority = Authority::new();
    for held in VERSIONS {
        let mut limits = Limits::default();
        limits.connections = 1;
        let server = common::server(&authority).limits(limits);
        let running = Running::start(server, echo());
        let mut client = Client::connect(held, running.https, &authority)
            .await
            .unwrap();
        client.get("/").await.unwrap();
        for refused in VERSIONS {
            let result = Client::connect(refused, running.https, &authority).await;
            assert!(result.is_err(), "{refused:?} beside {held:?}");
        }
        match client {
            Client::Http3(client) => client.close().await,
            tcp => drop(tcp),
        }
        // The slot comes back once the server sees the connection close.
        common::soon(async {
            while Client::connect(held, running.https, &authority)
                .await
                .is_err()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
    }
}

#[tokio::test]
async fn stalled_clients_are_disconnected() {
    let authority = Authority::new();
    let mut limits = Limits::default();
    limits.handshake_timeout = Duration::from_secs(1);
    limits.head_timeout = Duration::from_secs(1);
    let running = Running::start(common::server(&authority).limits(limits), echo());

    // No TLS handshake.
    let mut stream = tokio::net::TcpStream::connect(running.https).await.unwrap();
    assert_eq!(common::soon(stream.read(&mut [0; 16])).await.unwrap(), 0);

    // A QUIC handshake without room for the server's control stream.
    let config = authority.client_config(b"h3");
    let config = quinn::crypto::rustls::QuicClientConfig::try_from(config).unwrap();
    let mut config = quinn::ClientConfig::new(std::sync::Arc::new(config));
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_uni_streams(0_u8.into())
        .keep_alive_interval(Some(Duration::from_millis(50)));
    config.transport_config(std::sync::Arc::new(transport));
    let endpoint = quinn::Endpoint::client(([127, 0, 0, 1], 0).into()).unwrap();
    let quic = endpoint
        .connect_with(config, running.https, "localhost")
        .unwrap()
        .await
        .unwrap();
    common::soon(quic.closed()).await;

    // A partial HTTP/1.1 head.
    let mut stream = common::tls(running.https, &authority, b"http/1.1")
        .await
        .unwrap();
    stream.write_all(b"GET / HTTP/1.1\r\nHost:").await.unwrap();
    let mut answer = Vec::new();
    let _ = common::soon(stream.read_to_end(&mut answer)).await;
    assert!(!answer.starts_with(b"HTTP/1.1 200"));

    // A partial HTTP/3 head, on a connection that stays usable.
    let mut client = common::http3(running.https, &authority).await.unwrap();
    let (mut send, mut receive) = client.quic.open_bi().await.unwrap();
    let head = headers_frame("GET", "/", &[]);
    send.write_all(&head[..head.len() - 1]).await.unwrap();
    let answer = common::soon(receive.read_to_end(1024)).await;
    assert!(answer.is_err() || answer.unwrap().is_empty());
    let response = common::send_http3(&mut client.send, get("/"))
        .await
        .unwrap();
    assert_eq!(text(response).await.unwrap(), "fine");
}

#[tokio::test]
async fn quic_clients_prove_their_address_when_slots_run_low() {
    let authority = Authority::new();
    let mut limits = Limits::default();
    limits.connections = 4;
    let running = Running::start(common::server(&authority).limits(limits), echo());
    // A long header packet of QUIC version 1 and the type Retry (RFC 9000 section 17.2.5).
    let is_retry = |first: u8| first & 0xf0 == 0xf0;
    let mut held = Vec::new();
    for retried in [false, false, true, true] {
        let (address, reply) = common::first_reply(running.https).await;
        let mut client = common::http3(address, &authority).await.unwrap();
        let response = common::send_http3(&mut client.send, get("/"))
            .await
            .unwrap();
        assert_eq!(text(response).await.unwrap(), "fine");
        assert_eq!(is_retry(reply.await.unwrap()), retried, "{}", held.len());
        held.push(client);
    }
    assert!(common::http3(running.https, &authority).await.is_err());
}

#[tokio::test]
async fn silent_clients_are_disconnected() {
    let authority = Authority::new();
    let mut limits = Limits::default();
    limits.idle_timeout = Duration::from_millis(300);
    let running = Running::start(common::server(&authority).limits(limits), echo());

    let client = common::http3(running.https, &authority).await.unwrap();
    common::soon(client.quic.closed()).await;

    // An HTTP/2 client that sends a request and then answers no pings.
    let mut stream = common::tls(running.https, &authority, b"h2").await.unwrap();
    stream
        .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
        .await
        .unwrap();
    stream
        .write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    // HEADERS that end the stream: GET, https, / and a literal :authority.
    let head = [0x82, 0x87, 0x84, 0x41, 1, b'a'];
    stream
        .write_all(&[0, 0, head.len() as u8, 1, 5, 0, 0, 0, 1])
        .await
        .unwrap();
    stream.write_all(&head).await.unwrap();
    let mut received = Vec::new();
    let _ = common::soon(stream.read_to_end(&mut received)).await;
    assert!(!received.is_empty());
}

#[tokio::test]
async fn early_data_is_not_accepted() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let mut config = authority.client_config(b"h3");
    config.enable_early_data = true;
    let config = quinn::crypto::rustls::QuicClientConfig::try_from(config).unwrap();
    let config = quinn::ClientConfig::new(std::sync::Arc::new(config));
    let endpoint = quinn::Endpoint::client(([127, 0, 0, 1], 0).into()).unwrap();
    let connect = || {
        endpoint
            .connect_with(config.clone(), running.https, "localhost")
            .unwrap()
    };
    // The first connection gets a ticket for the second to resume with.
    let first = common::soon(connect()).await.unwrap();
    let mut settings = common::soon(first.accept_uni()).await.unwrap();
    settings.read_exact(&mut [0; 1]).await.unwrap();
    assert!(connect().into_0rtt().is_err());
}

#[tokio::test]
async fn other_protocols_are_refused() {
    let authority = Authority::new();
    let running = Running::start(common::server(&authority), echo());
    let connector =
        tokio_rustls::TlsConnector::from(std::sync::Arc::new(authority.client_config(b"spdy/3")));
    let stream = tokio::net::TcpStream::connect(running.https).await.unwrap();
    let name = "localhost".try_into().unwrap();
    assert!(connector.connect(name, stream).await.is_err());

    let config = authority.client_config(b"not-http");
    let config = quinn::crypto::rustls::QuicClientConfig::try_from(config).unwrap();
    let endpoint = quinn::Endpoint::client(([127, 0, 0, 1], 0).into()).unwrap();
    let config = quinn::ClientConfig::new(std::sync::Arc::new(config));
    let connecting = endpoint
        .connect_with(config, running.https, "localhost")
        .unwrap();
    assert!(common::soon(connecting).await.is_err());
}

#[tokio::test]
async fn forwarding_fields_do_not_change_the_security_context() {
    let authority = Authority::new();
    let app = axum::Router::new().fallback(
        |axum::Extension(security): axum::Extension<warded::TransportSecurity>| async move {
            format!("{security:?}")
        },
    );
    let server = common::server(&authority).serve_http(([127, 0, 0, 1], 0).into());
    let running = Running::start(server, app);
    let response = common::cleartext(
        running.http.unwrap(),
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         X-Forwarded-Proto: https\r\nForwarded: proto=https\r\n\r\n",
    )
    .await;
    assert!(response.ends_with("Unsecure"), "{response}");
    for version in VERSIONS {
        let mut client = Client::connect(version, running.https, &authority)
            .await
            .unwrap();
        let mut request = request("GET", "/", Body::empty());
        let value = HeaderValue::from_static("proto=http");
        request.headers_mut().insert(header::FORWARDED, value);
        let response = client.send(request).await.unwrap();
        assert_eq!(text(response).await.unwrap(), "Https");
    }
}
