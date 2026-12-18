//! A loopback listener that carries each helper process's connection
//! over the target's transport.
//!
//! The helper dials a TCP address itself and takes no stream, so it
//! cannot reach a route only `Transport::open` reaches, such as an SSH
//! forward. It dials this listener instead, and every connection it
//! opens becomes a stream from `Transport::open`. Only this user's
//! processes are carried: the helper is a child process, not this one,
//! so the owner check the in-process relays use, which on Windows names
//! this process alone, would refuse it. Where no owner can be named,
//! as on macOS, the relay carries no one and the login fails closed.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use tablepro_core::{DriverError, Transport, TransportError};
use tablepro_net::ClientRelay;
use tokio_util::sync::CancellationToken;

/// The listener and its connections, all closed when it drops or is
/// stopped. One relay serves every helper client of a connection: the
/// workspace session, each editor tab and each streamed read dial the
/// same port, and each dial opens its own stream over the transport.
#[derive(Debug)]
pub(crate) struct Relay {
    port: u16,
    stop: CancellationToken,
    failure: Arc<Mutex<Option<TransportError>>>,
}

impl Relay {
    pub(crate) fn start(transport: Arc<dyn Transport>) -> Result<Self, DriverError> {
        let relay = ClientRelay::bind().map_err(|error| {
            DriverError::Transport(TransportError::Unreachable {
                endpoint: transport.service_endpoint().clone(),
                detail: format!("the local relay could not listen: {error}"),
            })
        })?;
        let port = relay.port();
        let stop = CancellationToken::new();
        let failure = Arc::new(Mutex::new(None));
        tokio::spawn(serve(relay, transport, stop.clone(), failure.clone()));
        Ok(Self { port, stop, failure })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Why the transport last failed to open a stream, which says more
    /// than the closed connection the helper saw.
    pub(crate) fn take_failure(&self) -> Option<TransportError> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Close the listener and every connection it carries, as the
    /// connection that owns it closes.
    pub(crate) fn stop(&self) {
        self.stop.cancel();
    }

    /// A failed helper login, explained by the transport where it
    /// failed to open the stream: the helper saw only a closed
    /// connection, which reads as a server error. An answer from the
    /// server itself, a refused login or a TLS failure, stands.
    pub(crate) fn explain(&self, error: DriverError) -> DriverError {
        match error {
            DriverError::Auth { .. }
            | DriverError::LoginRefused(_)
            | DriverError::Tls { .. }
            | DriverError::Cancelled
            | DriverError::Config(_) => {
                let _ = self.take_failure();
                error
            }
            other => match self.take_failure() {
                Some(failure) => DriverError::Transport(failure),
                None => other,
            },
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn serve(
    relay: ClientRelay,
    transport: Arc<dyn Transport>,
    stop: CancellationToken,
    failure: Arc<Mutex<Option<TransportError>>>,
) {
    // Dropping the serve future closes every connection it relayed,
    // and the relay with it, so stopping frees the port too.
    let serving = relay.serve(
        |peer, local| tablepro_net::loopback_peer_is_this_user(peer, local),
        move || {
            let transport = transport.clone();
            let failure = failure.clone();
            async move {
                transport.open().await.map_err(|error| {
                    let detail = error.to_string();
                    *failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
                    io::Error::other(detail)
                })
            }
        },
    );
    tokio::select! {
        () = stop.cancelled() => {}
        () = serving => {}
    }
}

// Only Linux and Windows name a loopback connection's owner; elsewhere the relay serves no one.
#[cfg(test)]
#[cfg(any(target_os = "linux", windows))]
mod tests {
    use std::net::Ipv4Addr;
    use std::time::Duration;

    use tablepro_core::{LivenessPolicy, NetworkEndpoint};
    use tablepro_net::DirectTcpTransport;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpSocket, TcpStream};

    use super::*;

    async fn echo_server() -> NetworkEndpoint {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut reader, mut writer) = stream.split();
                    let _ = tokio::io::copy(&mut reader, &mut writer).await;
                });
            }
        });
        NetworkEndpoint::new("127.0.0.1", port).unwrap()
    }

    #[tokio::test]
    async fn two_clients_of_this_user_reach_the_server_through_one_relay() {
        let transport = Arc::new(DirectTcpTransport::new(echo_server().await, &LivenessPolicy::DESKTOP));
        let relay = Relay::start(transport).unwrap();

        for word in [b"workspace".as_slice(), b"editor".as_slice()] {
            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, relay.port())).await.unwrap();
            client.write_all(word).await.unwrap();
            let mut reply = vec![0_u8; word.len()];
            tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut reply))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply, word);
        }
    }

    #[tokio::test]
    async fn a_failed_open_is_kept_for_the_connect_to_report() {
        // Bound and never listening: on Windows a dropped listener's port went to another test's relay.
        let refusing = TcpSocket::new_v4().unwrap();
        refusing.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let endpoint = NetworkEndpoint::new("127.0.0.1", refusing.local_addr().unwrap().port()).unwrap();
        let relay = Relay::start(Arc::new(DirectTcpTransport::new(endpoint, &LivenessPolicy::DESKTOP))).unwrap();

        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, relay.port())).await.unwrap();
        let mut byte = [0_u8; 1];
        // Windows retries a refused connect for about two seconds, longer on a busy runner, so
        // the wait is the transport's own connect timeout plus room to close the stream.
        let within = LivenessPolicy::DESKTOP.connect_timeout + Duration::from_secs(5);
        let read = tokio::time::timeout(within, client.read(&mut byte)).await.unwrap();

        assert!(
            matches!(read, Ok(0) | Err(_)),
            "the relay kept a refused stream open: {read:?}"
        );
        assert!(matches!(relay.take_failure(), Some(TransportError::Refused { .. })));
    }

    #[tokio::test]
    async fn stopping_the_relay_closes_its_connections() {
        let transport = Arc::new(DirectTcpTransport::new(echo_server().await, &LivenessPolicy::DESKTOP));
        let relay = Relay::start(transport).unwrap();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, relay.port())).await.unwrap();
        client.write_all(b"x").await.unwrap();
        let mut byte = [0_u8; 1];
        client.read_exact(&mut byte).await.unwrap();

        relay.stop();
        let read = tokio::time::timeout(Duration::from_secs(5), client.read(&mut byte))
            .await
            .unwrap();

        assert!(
            matches!(read, Ok(0) | Err(_)),
            "a connection outlived its relay: {read:?}"
        );
    }
}
