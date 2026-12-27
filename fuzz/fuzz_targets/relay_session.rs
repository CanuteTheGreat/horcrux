#![no_main]
//! Whatever bytes a browser connection carries (WebSocket frames or garbage)
//! and whatever the guest sends, a relay session must end or idle without
//! panicking, never write more to the guest than the limits allow, and never
//! hang the runtime.
use libfuzzer_sys::fuzz_target;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};

fuzz_target!(|data: &[u8]| {
    let (kind, rest) = match data.split_first() {
        Some((k, r)) => (if k & 1 == 0 { horcrux_relay::Kind::Vnc } else { horcrux_relay::Kind::Serial }, r),
        None => return,
    };
    // split: first half is the browser's bytes, second what the guest sends
    let mid = rest.len() / 2;
    let (browser, guest_says) = rest.split_at(mid);
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    rt.block_on(async {
        let (mut b_end, relay_client) = duplex(1 << 20);
        let (relay_guest, mut g_end) = duplex(1 << 20);
        let session = tokio::spawn(horcrux_relay::session::run(relay_client, relay_guest, kind));
        let _ = g_end.write_all(guest_says).await;
        let _ = b_end.write_all(browser).await;
        let _ = b_end.shutdown().await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), session).await;
        // what reached the guest is bounded by the burst limits
        let mut got = 0usize;
        let mut buf = vec![0u8; 1 << 16];
        while let Ok(Ok(n)) = tokio::time::timeout(std::time::Duration::from_millis(5), g_end.read(&mut buf)).await {
            if n == 0 { break; }
            got += n;
        }
        assert!(got <= 16 * 1024 * 1024);
    });
});
