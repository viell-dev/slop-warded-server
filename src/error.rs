use std::{error::Error as _, fmt, io, net::SocketAddr, path::PathBuf};

/// The reason that a library beneath the server, such as rustls, gave for a failure.
type Reason = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Why a server could not be configured, started or kept running.
///
/// Both formats are messages for people. `Debug` adds the underlying reasons, because that is how
/// Rust reports an error that `main` returns.
///
/// Reasons from the libraries beneath the server, such as rustls, are boxed. Their types are not
/// part of the API, so that a release can move to a new version of those libraries: read them as
/// text, or follow [`source`](std::error::Error::source). Every variant can gain fields, so match
/// them with `..`:
///
/// ```
/// use warded_server::Error;
///
/// fn advice(error: &Error) -> &'static str {
///     match error {
///         Error::Bind { .. } => "is another copy of the server running?",
///         Error::Read { .. } | Error::Certificate { .. } => "check the certificate files",
///         _ => "see the message",
///     }
/// }
/// ```
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A listener could not be bound to its address.
    #[error("cannot listen on {address} for {listener}")]
    #[non_exhaustive]
    Bind {
        /// What the listener was for, such as `HTTPS over TCP`.
        listener: &'static str,
        /// The requested address.
        address: SocketAddr,
        /// The operating system's reason.
        source: io::Error,
    },
    /// A certificate or private key file could not be read.
    #[error("cannot read {}", path.display())]
    #[non_exhaustive]
    Read {
        /// The file that was read.
        path: PathBuf,
        /// Why reading failed, such as a missing file or one without PEM contents.
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// A certificate and key are unusable, or do not belong together.
    #[error("the certificate and private key cannot be used")]
    #[non_exhaustive]
    Certificate {
        /// What is wrong with them, as rustls reports it.
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// A development certificate could not be generated.
    #[cfg(feature = "self-signed")]
    #[error("cannot generate a development certificate")]
    #[non_exhaustive]
    Generate {
        /// Why it could not be generated.
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// The TLS configuration was refused.
    #[error("cannot configure TLS")]
    #[non_exhaustive]
    Tls {
        /// Why it was refused.
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    /// An environment variable read by [`Server::from_env`](crate::Server::from_env) is invalid.
    #[error("{variable} {reason}")]
    #[non_exhaustive]
    Environment {
        /// The variable's name.
        variable: &'static str,
        /// What is wrong with its value.
        reason: String,
    },
    /// The [development address](crate::Server::development) is not a loopback address.
    #[error(
        "the development address {address} must be a loopback address, such as 127.0.0.1:3000, \
         because it has no TLS"
    )]
    #[non_exhaustive]
    DevelopmentAddress {
        /// The requested address.
        address: SocketAddr,
    },
    /// One of the [`Limits`](crate::Limits) has a value that nothing could be served with.
    #[error("the limit `{field}` is too small or too large")]
    #[non_exhaustive]
    Limit {
        /// The field of `Limits`.
        field: &'static str,
    },
    /// A listener stopped while the server was running.
    #[error("the {listener} listener stopped")]
    #[non_exhaustive]
    Listener {
        /// Which listener stopped.
        listener: &'static str,
        /// Why it stopped.
        source: io::Error,
    },
}

impl Error {
    /// A certificate and key that cannot be used together.
    pub(crate) fn certificate(reason: impl Into<Reason>) -> Self {
        Self::Certificate {
            source: reason.into(),
        }
    }

    /// A TLS configuration that was refused.
    pub(crate) fn tls(reason: impl Into<Reason>) -> Self {
        Self::Tls {
            source: reason.into(),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")?;
        let mut source = self.source();
        while let Some(reason) = source {
            write!(f, ": {reason}")?;
            source = reason.source();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_is_a_message_with_its_reasons() {
        let error = Error::Bind {
            listener: "HTTPS over TCP",
            address: "127.0.0.1:443".parse().unwrap(),
            source: io::Error::other("the reason"),
        };
        assert_eq!(
            format!("{error:?}"),
            "cannot listen on 127.0.0.1:443 for HTTPS over TCP: the reason"
        );
    }

    #[test]
    fn a_boxed_reason_is_the_source_itself() {
        let error = Error::certificate(rustls::Error::NoCertificatesPresented);
        let source = error.source().expect("a source");
        assert!(source.is::<rustls::Error>());
        assert_eq!(
            format!("{error:?}"),
            format!(
                "the certificate and private key cannot be used: {}",
                rustls::Error::NoCertificatesPresented
            )
        );
    }
}
