//! Properties of the public types that callers rely on without naming them.
//!
//! These are checked when the test compiles, under every combination of features.

use std::{error::Error as StdError, future::Future};
use warded_server::{BoundServer, Error, Limits, Server, Tls};

fn send_sync<T: Send + Sync + 'static>() {}

fn send<F: Future + Send>(_: F) {}

/// Callers move these across tasks and threads, and box `Error` with `?`.
#[test]
fn public_types_can_move_across_tasks() {
    fn error<E: StdError + Send + Sync + 'static>() {}
    error::<Error>();
    send_sync::<Error>();
    send_sync::<Server>();
    send_sync::<BoundServer>();
    send_sync::<Tls>();
    send_sync::<Limits>();
    #[cfg(feature = "files")]
    send_sync::<warded_server::StaticFiles>();
    #[cfg(all(feature = "files", feature = "warded"))]
    send_sync::<warded_server::SinglePageApp>();
    #[cfg(feature = "middleware")]
    send_sync::<warded_server::DefaultMiddleware>();
    #[cfg(feature = "warded")]
    {
        send_sync::<warded_server::Paths>();
        send_sync::<warded_server::Params<String>>();
        send_sync::<warded_server::ParamsRejection>();
    }
}

/// Callers spawn what the server returns. The closure is only compiled, never called.
#[test]
fn futures_can_be_spawned() {
    let _ = |server: Server, [first, second]: [BoundServer; 2], tls: Tls, app: axum::Router| {
        send(server.serve(app.clone()));
        send(first.serve(app.clone()));
        send(second.serve_until(app, warded_server::shutdown_signal()));
        send(warded_server::reload_on_hangup(tls));
    };
}
