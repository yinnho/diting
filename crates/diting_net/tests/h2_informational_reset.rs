use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Copy)]
enum ServerFault {
    RstStream,
    Informational103ThenRstStream,
    GoAway,
}

async fn spawn_h2_fault_server(fault: ServerFault) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind h2 mock");
    let addr = listener.local_addr().expect("local_addr");

    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };

        // Read the 24-byte HTTP/2 client connection preface.
        let mut preface = [0u8; 24];
        if sock.read_exact(&mut preface).await.is_err() {
            return;
        }
        if &preface != b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n" {
            return;
        }

        // Send empty server SETTINGS frame.
        if sock
            .write_all(&[0, 0, 0, 0x04, 0x00, 0, 0, 0, 0])
            .await
            .is_err()
        {
            return;
        }
        let _ = sock.flush().await;

        let mut hdr = [0u8; 9];
        while sock.read_exact(&mut hdr).await.is_ok() {
            let len = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
            let ftype = hdr[3];
            let flags = hdr[4];
            let stream_id = u32::from_be_bytes([hdr[5] & 0x7f, hdr[6], hdr[7], hdr[8]]);

            let mut payload = vec![0u8; len];
            if len > 0 && sock.read_exact(&mut payload).await.is_err() {
                return;
            }

            if ftype == 0x04 && (flags & 0x01) == 0 {
                // ACK client SETTINGS.
                let _ = sock.write_all(&[0, 0, 0, 0x04, 0x01, 0, 0, 0, 0]).await;
                let _ = sock.flush().await;
                continue;
            }

            if ftype == 0x01 && stream_id != 0 {
                let sid = stream_id.to_be_bytes();
                match fault {
                    ServerFault::RstStream => {
                        // RST_STREAM (0x03) with CANCEL (0x08).
                        let frame = [
                            0, 0, 4, 0x03, 0x00, sid[0], sid[1], sid[2], sid[3], 0, 0, 0, 8,
                        ];
                        let _ = sock.write_all(&frame).await;
                        let _ = sock.flush().await;
                    }
                    ServerFault::Informational103ThenRstStream => {
                        // HEADERS (0x01) END_HEADERS (0x04), HPACK literal `:status: 103`.
                        let hpack = [0x08, 0x03, b'1', b'0', b'3'];
                        let mut info_frame = vec![
                            0,
                            0,
                            hpack.len() as u8,
                            0x01,
                            0x04,
                            sid[0],
                            sid[1],
                            sid[2],
                            sid[3],
                        ];
                        info_frame.extend_from_slice(&hpack);
                        let _ = sock.write_all(&info_frame).await;
                        let _ = sock.flush().await;

                        tokio::time::sleep(Duration::from_millis(10)).await;

                        let rst = [
                            0, 0, 4, 0x03, 0x00, sid[0], sid[1], sid[2], sid[3], 0, 0, 0, 8,
                        ];
                        let _ = sock.write_all(&rst).await;
                        let _ = sock.flush().await;
                    }
                    ServerFault::GoAway => {
                        // GOAWAY (0x07), last_stream_id = 0, INTERNAL_ERROR (0x02).
                        let goaway = [
                            0, 0, 8, 0x07, 0x00, 0, 0, 0, 0, // header (stream 0)
                            0, 0, 0, 0, // last_stream_id = 0
                            0, 0, 0, 2, // error_code = INTERNAL_ERROR
                        ];
                        let _ = sock.write_all(&goaway).await;
                        let _ = sock.flush().await;
                    }
                }
                // Keep socket open briefly so client observes the H2 frame rather than EOF.
                tokio::time::sleep(Duration::from_millis(200)).await;
                break;
            }
        }
    });

    addr
}

fn h2_client() -> diting_wire::Client {
    diting_wire::Client::builder()
        .no_proxy()
        .http2_only()
        .build()
        .expect("build h2_only client")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_rst_stream_with_on_informational_does_not_spin_forever() {
    let addr = spawn_h2_fault_server(ServerFault::RstStream).await;
    let client = h2_client();
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_cb = Arc::clone(&seen);

    let req = client
        .get(format!("http://{addr}/rst"))
        .on_informational(move |_| {
            seen_cb.fetch_add(1, Ordering::Relaxed);
        });

    let res = tokio::time::timeout(Duration::from_secs(2), req.send())
        .await
        .expect("H2 RST_STREAM with on_informational must resolve promptly instead of spinning");
    assert!(res.is_err(), "RST_STREAM should surface as an error");
    assert_eq!(seen.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_103_then_rst_stream_invokes_callback_and_exits_without_spinning() {
    let addr = spawn_h2_fault_server(ServerFault::Informational103ThenRstStream).await;
    let client = h2_client();
    let seen = Arc::new(AtomicUsize::new(0));
    let last_status = Arc::new(AtomicU16::new(0));
    let seen_cb = Arc::clone(&seen);
    let status_cb = Arc::clone(&last_status);

    let req = client
        .get(format!("http://{addr}/103-rst"))
        .on_informational(move |status| {
            seen_cb.fetch_add(1, Ordering::Relaxed);
            status_cb.store(status, Ordering::Relaxed);
        });

    let res = tokio::time::timeout(Duration::from_secs(2), req.send())
        .await
        .expect("H2 103 + RST_STREAM must resolve promptly instead of spinning");
    assert!(
        res.is_err(),
        "RST_STREAM after 103 should surface as an error"
    );
    assert_eq!(seen.load(Ordering::Relaxed), 1);
    assert_eq!(last_status.load(Ordering::Relaxed), 103);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn h2_goaway_with_on_informational_does_not_spin_forever() {
    let addr = spawn_h2_fault_server(ServerFault::GoAway).await;
    let client = h2_client();

    let req = client
        .get(format!("http://{addr}/goaway"))
        .on_informational(|_| {});

    let res = tokio::time::timeout(Duration::from_secs(2), req.send())
        .await
        .expect("H2 GOAWAY with on_informational must resolve promptly instead of spinning");
    assert!(res.is_err(), "GOAWAY should surface as an error");
}
