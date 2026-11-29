//! The harness survives losing the race for its port: `free_port()` can only
//! guess, so a server whose port was taken before it bound must be respawned
//! on another one instead of failing the test.

use crate::support::*;

#[tokio::test]
async fn server_moves_to_another_port_when_its_port_is_taken() {
    let dir = scratch("port-race");
    let mut srv = Server::new(&dir);
    // Take the port the harness picked, as a parallel test would.
    let _squatter = std::net::TcpListener::bind(("127.0.0.1", srv.port)).unwrap();
    let taken = srv.port;
    srv.start();
    srv.wait_healthy().await;
    assert_ne!(
        srv.port, taken,
        "server should have moved off the busy port"
    );
    let (s, _) = srv.api().await.get("/vms").await;
    assert_eq!(s, 200);
}
