//! Harness check for the lost-commit proxy. It needs no container.

mod common;

use common::{Phases, spawn_commit_dropping_proxy};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

/// A failed upstream connect must close that client's connection and leave
/// the proxy accepting, not end its accept loop.
#[tokio::test]
async fn the_proxy_keeps_accepting_after_an_upstream_connect_failure() {
    // An address nothing listens on: bind a port, then release it.
    let released = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let upstream = released.local_addr().expect("address").to_string();
    drop(released);
    let proxy_port = spawn_commit_dropping_proxy(upstream, Phases::start()).await;

    for attempt in 1..=2 {
        let mut client = TcpStream::connect(("127.0.0.1", proxy_port))
            .await
            .unwrap_or_else(|e| panic!("attempt {attempt}: the proxy stopped accepting: {e}"));
        let mut byte = [0_u8; 1];
        let closed = timeout(Duration::from_secs(5), client.read(&mut byte))
            .await
            .unwrap_or_else(|_| panic!("attempt {attempt}: the client was left open"));
        assert!(
            matches!(closed, Ok(0) | Err(_)),
            "attempt {attempt}: expected the connection closed, got {closed:?}"
        );
    }
}
