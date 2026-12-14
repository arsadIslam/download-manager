#![cfg(target_os = "macos")]

mod support;

use download_manager_core::{
    DownloadConfig, DownloadError, DownloadResult, Verification, download,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, ToSocketAddrs};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use support::{Workspace, payload, response, runtime};

const ROOT: &[u8] = include_bytes!("fixtures/root.pem");
const LEAF: &[u8] = include_bytes!("fixtures/server.pem");
const KEY: &[u8] = include_bytes!("fixtures/server-key.pem");

fn serve(mut stream: impl Read + Write, raw: &[u8], stall: bool) -> io::Result<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        request.push(byte[0]);
        assert!(request.len() <= 16384);
    }
    assert!(
        String::from_utf8(request)
            .unwrap()
            .to_ascii_lowercase()
            .contains("\r\naccept-encoding: identity\r\n")
    );
    stream.write_all(raw)?;
    stream.flush()?;
    if stall {
        let _ = stream.read(&mut [0]);
    }
    Ok(())
}

fn listener(raw: Vec<u8>, tls: bool, stall: bool) -> (String, thread::JoinHandle<io::Result<()>>) {
    listen_on((Ipv4Addr::LOCALHOST, 0), raw, tls, stall)
}

fn listen_on(
    address: impl ToSocketAddrs,
    raw: Vec<u8>,
    tls: bool,
    stall: bool,
) -> (String, thread::JoinHandle<io::Result<()>>) {
    let server =
        TcpListener::bind(address).expect("loopback acceptance requires TCP bind permission");
    let address = server.local_addr().unwrap();
    server.set_nonblocking(true).unwrap();
    let worker = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let socket = loop {
            match server.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(error) => return Err(error),
            }
        };
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
        if tls {
            let config = ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from_pem_slice(LEAF).unwrap()],
                    PrivateKeyDer::from_pem_slice(KEY).unwrap(),
                )
                .unwrap();
            let connection = ServerConnection::new(Arc::new(config)).unwrap();
            serve(StreamOwned::new(connection, socket), &raw, stall)
        } else {
            serve(socket, &raw, stall)
        }
    });
    (
        format!(
            "{}://{address}/download",
            if tls { "https" } else { "http" }
        ),
        worker,
    )
}

fn fetch(
    raw: Vec<u8>,
    config: DownloadConfig,
    tls: bool,
    stall: bool,
) -> Result<(DownloadResult, Vec<u8>), DownloadError> {
    let workspace = Workspace::new();
    let (url, server) = listener(raw, tls, stall);
    let path = workspace.output();
    let result = runtime().block_on(download(&url, &path, &config, |progress| {
        assert!(progress.written <= progress.received)
    }));
    let served = server.join().unwrap();
    if result.is_ok() {
        served.unwrap();
    }
    assert_eq!(workspace.entries(), usize::from(result.is_ok()));
    result.map(|result| (result, fs::read(path).unwrap()))
}

fn known(bytes: &[u8]) -> Vec<u8> {
    response(
        "200 OK",
        &format!("Content-Length: {}\r\n", bytes.len()),
        bytes,
    )
}

#[test]
fn successful_http_exact_bytes() {
    let bytes = payload();
    let (result, file) = fetch(known(&bytes), Default::default(), false, false).unwrap();
    assert_eq!(file, bytes);
    assert_eq!(result.written, file.len() as u64);
    assert_eq!(result.verification, Verification::LocalReadback);
}

#[test]
fn https_with_private_test_root() {
    let config = DownloadConfig {
        trusted_root_pem: Some(ROOT.to_vec()),
        ..Default::default()
    };
    assert_eq!(
        fetch(known(b"secure"), config, true, false).unwrap().1,
        b"secure"
    );
}

#[test]
fn rejects_untrusted_tls() {
    assert!(matches!(
        fetch(known(b"private"), Default::default(), true, false),
        Err(DownloadError::Connect)
    ));
}

#[test]
fn trusted_root_still_rejects_wrong_host() {
    let workspace = Workspace::new();
    let (url, server) = listen_on((Ipv6Addr::LOCALHOST, 0), known(b"secure"), true, false);
    let config = DownloadConfig {
        trusted_root_pem: Some(ROOT.to_vec()),
        ..Default::default()
    };
    let result = runtime().block_on(download(&url, workspace.output(), &config, |_| {}));
    assert!(matches!(result, Err(DownloadError::Connect)));
    assert!(server.join().unwrap().is_err());
    assert_eq!(workspace.entries(), 0);
}

#[test]
fn zero_length() {
    assert!(
        fetch(known(b""), Default::default(), false, false)
            .unwrap()
            .1
            .is_empty()
    );
}

#[test]
fn chunked_unknown_length_without_independent_digest() {
    assert_eq!(
        fetch(
            response(
                "200 OK",
                "Transfer-Encoding: chunked\r\n",
                b"2\r\nab\r\n1\r\nc\r\n0\r\n\r\n"
            ),
            Default::default(),
            false,
            false
        )
        .unwrap()
        .1,
        b"abc"
    );
}

#[test]
fn truncated_body_and_stage_cleanup() {
    assert!(matches!(
        fetch(
            response("200 OK", "Content-Length: 8\r\n", b"short"),
            Default::default(),
            false,
            false
        ),
        Err(DownloadError::Body)
    ));
}

#[test]
fn malformed_chunking() {
    assert!(matches!(
        fetch(
            response("200 OK", "Transfer-Encoding: chunked\r\n", b"badsize\r\n"),
            DownloadConfig {
                trusted_length: Some(3),
                ..Default::default()
            },
            false,
            false
        ),
        Err(DownloadError::Body)
    ));
}

#[test]
fn invalid_urls() {
    let workspace = Workspace::new();
    for input in ["???", "file:///etc/hosts", "ftp://example.invalid/"] {
        assert!(matches!(
            runtime().block_on(download(
                input,
                workspace.output(),
                &Default::default(),
                |_| {}
            )),
            Err(DownloadError::InvalidUrl)
        ));
    }
    assert_eq!(workspace.entries(), 0);
}

#[test]
fn error_status() {
    assert!(matches!(
        fetch(
            response("404 Missing", "Content-Length: 0\r\n", b""),
            Default::default(),
            false,
            false
        ),
        Err(DownloadError::Status(404))
    ));
}

#[test]
fn unsolicited_partial() {
    assert!(matches!(
        fetch(
            response(
                "206 Partial Content",
                "Content-Length: 1\r\nContent-Range: bytes 0-0/2\r\n",
                b"a"
            ),
            Default::default(),
            false,
            false
        ),
        Err(DownloadError::Status(206))
    ));
}

#[test]
fn unexpected_content_encoding() {
    assert!(matches!(
        fetch(
            response(
                "200 OK",
                "Content-Encoding: gzip\r\nContent-Length: 1\r\n",
                b"a"
            ),
            Default::default(),
            false,
            false
        ),
        Err(DownloadError::Framing(_))
    ));
}

#[test]
fn maximum_size() {
    assert!(matches!(
        fetch(
            known(b"abc"),
            DownloadConfig {
                max_bytes: 2,
                ..Default::default()
            },
            false,
            false
        ),
        Err(DownloadError::Limit)
    ));
}

fn conflict(preexisting: bool) {
    let workspace = Workspace::new();
    let path = workspace.output();
    if preexisting {
        fs::write(&path, b"owned by someone else").unwrap();
    }
    let (url, server) = listener(known(b"new"), false, false);
    let result = runtime().block_on(download(&url, &path, &Default::default(), |state| {
        if !preexisting && state.received == 0 && state.written == 0 {
            fs::File::create_new(&path)
                .unwrap()
                .write_all(b"owned by someone else")
                .unwrap();
        }
    }));
    server.join().unwrap().unwrap();
    assert!(matches!(result, Err(DownloadError::DestinationExists)));
    assert_eq!(fs::read(path).unwrap(), b"owned by someone else");
    assert_eq!(workspace.entries(), 1);
}

#[test]
fn existing_destination() {
    conflict(true);
}
#[test]
fn destination_creation_race() {
    conflict(false);
}

#[test]
fn trusted_digest_matches() {
    let hash = Sha256::digest(b"abc").into();
    let config = DownloadConfig {
        trusted_sha256: Some(hash),
        ..Default::default()
    };
    let (result, _) = fetch(known(b"abc"), config, false, false).unwrap();
    assert_eq!(result.sha256, hash);
    assert_eq!(result.verification, Verification::TrustedSha256);
}

#[test]
fn trusted_digest_mismatch() {
    let config = DownloadConfig {
        trusted_sha256: Some([0; 32]),
        ..Default::default()
    };
    assert!(matches!(
        fetch(known(b"abc"), config, false, false),
        Err(DownloadError::Digest)
    ));
}

#[test]
fn open_connection_stalls() {
    let config = DownloadConfig {
        no_progress_timeout: Duration::from_millis(250),
        ..Default::default()
    };
    assert!(matches!(
        fetch(
            response("200 OK", "Content-Length: 2\r\n", b"a"),
            config,
            false,
            true
        ),
        Err(DownloadError::BodyTimeout)
    ));
}

#[test]
fn redirect_limit() {
    let config = DownloadConfig {
        max_redirects: 0,
        ..Default::default()
    };
    assert!(matches!(
        fetch(
            response(
                "302 Found",
                "Location: /again\r\nContent-Length: 0\r\n",
                b""
            ),
            config,
            false,
            false
        ),
        Err(DownloadError::Redirect)
    ));
}

#[test]
fn https_downgrade() {
    let unsecured = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    unsecured.set_nonblocking(true).unwrap();
    let location = format!(
        "Location: http://{}/plain\r\nContent-Length: 0\r\n",
        unsecured.local_addr().unwrap()
    );
    let config = DownloadConfig {
        trusted_root_pem: Some(ROOT.to_vec()),
        ..Default::default()
    };
    assert!(matches!(
        fetch(response("302 Found", &location, b""), config, true, false),
        Err(DownloadError::Redirect)
    ));
    assert!(matches!(unsecured.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
}

#[test]
fn redirect_limit_allows_exactly_one_hop() {
    let (destination, server) = listener(known(b"redirected"), false, false);
    let location = format!("Location: {destination}\r\nContent-Length: 0\r\n");
    let config = DownloadConfig {
        max_redirects: 1,
        ..Default::default()
    };
    let result = fetch(
        response("302 Found", &location, b""),
        config.clone(),
        false,
        false,
    );
    server.join().unwrap().unwrap();
    assert_eq!(result.unwrap().1, b"redirected");
    let (second, server) = listener(
        response(
            "302 Found",
            "Location: /third\r\nContent-Length: 0\r\n",
            b"",
        ),
        false,
        false,
    );
    let location = format!("Location: {second}\r\nContent-Length: 0\r\n");
    let result = fetch(response("302 Found", &location, b""), config, false, false);
    server.join().unwrap().unwrap();
    assert!(matches!(result, Err(DownloadError::Redirect)));
}

#[test]
fn slow_headers_expire_independent_of_body_budget() {
    let config = DownloadConfig {
        header_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    assert!(matches!(
        fetch(Vec::new(), config, false, true),
        Err(DownloadError::HeaderTimeout)
    ));
}

#[test]
fn slow_progress_after_body_data_does_not_expire_the_next_read() {
    let workspace = Workspace::new();
    let bytes = payload();
    let config = DownloadConfig {
        no_progress_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let (url, server) = listener(known(&bytes), false, false);
    let mut delayed = false;
    let result = runtime().block_on(download(&url, workspace.output(), &config, |state| {
        if !delayed && state.written > 0 {
            delayed = true;
            thread::sleep(config.no_progress_timeout * 2);
        }
    }));
    server.join().unwrap().unwrap();
    assert!(delayed);
    assert_eq!(fs::read(result.unwrap().destination).unwrap(), bytes);
}

#[test]
fn request_failure_redacts_url_in_display_and_debug() {
    let workspace = Workspace::new();
    let (url, server) = listener(b"not an HTTP response\r\n\r\n".to_vec(), false, false);
    let url = format!("{url}?signature=test-private-marker");
    let error = runtime()
        .block_on(download(
            &url,
            workspace.output(),
            &Default::default(),
            |_| {},
        ))
        .unwrap_err();
    server.join().unwrap().unwrap();
    assert!(matches!(error, DownloadError::Transport));
    let rendered = format!("{error} {error:?}");
    assert!(!rendered.contains("test-private-marker"));
    assert!(!rendered.contains(&url));
}

#[test]
fn managed_download_publishes_an_exact_https_payload_and_reopens_completed() {
    use download_manager_core::{DownloadManager, DownloadState, ManagerConfig};
    let workspace = Workspace::new();
    let queue = workspace.output().with_file_name("queue");
    let bytes = payload();
    let (url, peer) = listener(known(&bytes), true, false);
    let configuration = ManagerConfig {
        transfer: DownloadConfig {
            trusted_root_pem: Some(ROOT.to_vec()),
            ..Default::default()
        },
        ..Default::default()
    };
    runtime().block_on(async {
        let manager = DownloadManager::open(&queue, configuration).await.unwrap();
        let id = manager.add(url, workspace.output()).await.unwrap();
        manager.start(id).await.unwrap();
        let completed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let snapshot = manager.snapshot(id).await.unwrap();
                match snapshot.state {
                    DownloadState::Completed => break snapshot,
                    DownloadState::Failed => panic!("managed transfer failed: {snapshot:?}"),
                    _ => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(fs::read(completed.destination).unwrap(), bytes);
        manager.shutdown().await.unwrap();
        let reopened = DownloadManager::open(queue, Default::default())
            .await
            .unwrap();
        assert_eq!(
            reopened.snapshot(id).await.unwrap().state,
            DownloadState::Completed
        );
        reopened.shutdown().await.unwrap();
    });
    peer.join().unwrap().unwrap();
}

#[test]
fn managed_http_resumes_over_a_real_range_after_pause_or_disconnect() {
    use download_manager_core::{DownloadManager, DownloadState, ManagerConfig, RetryPolicy};
    for pause in [true, false] {
        let workspace = Workspace::new();
        let queue = workspace.output().with_file_name("queue");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("loopback acceptance requires TCP bind permission");
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let peer = thread::spawn(move || -> io::Result<()> {
            for index in 0..2 {
                let deadline = Instant::now() + Duration::from_secs(8);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => return Err(error),
                    }
                };
                socket.set_nonblocking(false)?;
                socket.set_read_timeout(Some(Duration::from_secs(5)))?;
                socket.set_write_timeout(Some(Duration::from_secs(5)))?;
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    let mut next = [0];
                    socket.read_exact(&mut next)?;
                    header.extend(next);
                    assert!(header.len() < 4096);
                }
                let header = String::from_utf8(header).unwrap().to_ascii_lowercase();
                assert!(header.contains("\r\naccept-encoding: identity\r\n"));
                if index == 0 {
                    assert!(!header.contains("\r\nrange:"));
                    socket.write_all(&response(
                        "200 OK",
                        "ETag: \"v1\"\r\nContent-Length: 8\r\n",
                        b"four",
                    ))?;
                    if pause {
                        match socket.read(&mut [0]) {
                            Ok(0) => (),
                            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
                            result => panic!("expected paused connection to stop, got {result:?}"),
                        }
                    }
                } else {
                    assert!(header.contains("\r\nrange: bytes=4-\r\n"), "{header}");
                    assert!(header.contains("\r\nif-range: \"v1\"\r\n"));
                    socket.write_all(&response(
                        "206 Partial Content",
                        "ETag: \"v1\"\r\nContent-Range: bytes 4-7/8\r\nContent-Length: 4\r\n",
                        b"teen",
                    ))?;
                }
            }
            Ok(())
        });
        let config = ManagerConfig {
            transfer: DownloadConfig {
                trusted_sha256: Some(Sha256::digest(b"fourteen").into()),
                ..Default::default()
            },
            checkpoint_bytes: 1,
            retry: RetryPolicy {
                max_retries: 1,
                base_delay: Duration::from_millis(5),
                max_delay: Duration::from_millis(20),
            },
            ..Default::default()
        };
        runtime().block_on(async {
            let mut manager = DownloadManager::open(&queue, config.clone()).await.unwrap();
            let id = manager.add(url, workspace.output()).await.unwrap();
            manager.start(id).await.unwrap();
            if pause {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let snapshot = manager.snapshot(id).await.unwrap();
                        assert_ne!(snapshot.state, DownloadState::Failed, "{snapshot:?}");
                        if snapshot.durable_bytes == 4 {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(3)).await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(
                    manager.pause(id).await.unwrap().state,
                    DownloadState::Paused
                );
                manager.shutdown().await.unwrap();
                manager = DownloadManager::open(&queue, config).await.unwrap();
                manager.resume(id).await.unwrap();
            }
            let final_state = tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    let snapshot = manager.snapshot(id).await.unwrap();
                    assert_ne!(snapshot.state, DownloadState::Failed, "{snapshot:?}");
                    if snapshot.state == DownloadState::Completed {
                        break snapshot;
                    }
                    tokio::time::sleep(Duration::from_millis(3)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(final_state.retry_count, u32::from(!pause));
            assert_eq!(final_state.initial_durable_bytes, 4);
            assert_eq!(final_state.newly_received_bytes, 4);
            assert_eq!(fs::read(final_state.destination).unwrap(), b"fourteen");
            manager.shutdown().await.unwrap();
        });
        peer.join().unwrap().unwrap();
    }
}

#[test]
fn managed_invalid_tls_certificate_does_not_consume_retry_budget() {
    use download_manager_core::{DownloadManager, DownloadState};
    let workspace = Workspace::new();
    let (url, peer) = listener(known(b"private"), true, false);
    runtime().block_on(async {
        let manager = DownloadManager::open(workspace.output(), Default::default())
            .await
            .unwrap();
        let id = manager
            .add(url, workspace.output().with_file_name("private"))
            .await
            .unwrap();
        manager.start(id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = manager.snapshot(id).await.unwrap();
                assert_eq!(snapshot.retry_count, 0);
                if snapshot.state == DownloadState::Failed {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        manager.shutdown().await.unwrap();
    });
    assert!(peer.join().unwrap().is_err());
}
