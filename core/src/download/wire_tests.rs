use super::*;
use crate::DownloadError;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::test_support::{self as support, Workspace, response, runtime};

async fn decode(raw: Vec<u8>, stall: bool) -> reqwest::Response {
    let (client, mut origin) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(origin.read_u8().await.unwrap());
        }
        let _ = origin.write_all(&raw).await;
        if stall {
            std::future::pending::<()>().await;
        }
    });
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(client))
        .await
        .unwrap();
    tokio::spawn(connection);
    let request = hyper::Request::builder()
        .uri("/")
        .body(reqwest::Body::from(""))
        .unwrap();
    sender
        .send_request(request)
        .await
        .unwrap()
        .map(reqwest::Body::wrap)
        .into()
}

fn run(
    raw: Vec<u8>,
    config: DownloadConfig,
    stall: bool,
    race: bool,
) -> Result<(DownloadResult, Vec<u8>), DownloadError> {
    let workspace = Workspace::new();
    let path = workspace.output();
    let result = runtime().block_on(async {
        let response = decode(raw, stall).await;
        consume(
            response,
            Stage::create(&path).unwrap(),
            &config,
            |state| {
                assert!(state.written <= state.received);
                if race && state.written == 0 && state.received == 0 {
                    std::fs::write(&path, b"competing creator").unwrap();
                }
            },
            Instant::now(),
        )
        .await
    });
    if race {
        assert_eq!(std::fs::read(&path).unwrap(), b"competing creator");
    }
    assert_eq!(workspace.entries(), usize::from(result.is_ok() || race));
    result.map(|result| (result, std::fs::read(path).unwrap()))
}

#[test]
fn framed_stream_matches_file_and_digest() {
    let bytes = support::payload();
    let headers = format!("Content-Length: {}\r\n", bytes.len());
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(&bytes).into();
    let config = DownloadConfig {
        trusted_sha256: Some(hash),
        ..Default::default()
    };
    let (result, file) = run(response("200 OK", &headers, &bytes), config, false, false).unwrap();
    assert_eq!(file, bytes);
    assert_eq!(result.sha256, hash);
    assert_eq!(result.verification, Verification::TrustedSha256);
}

#[test]
fn short_and_malformed_bodies_leave_no_output() {
    for (headers, body, expected_length) in [
        ("Content-Length: 7\r\n", "short", 7),
        ("Transfer-Encoding: chunked\r\n", "bogus\r\n", 3),
        ("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n", 3),
    ] {
        let config = DownloadConfig {
            trusted_length: Some(expected_length),
            ..Default::default()
        };
        assert!(matches!(
            run(
                response("200 OK", headers, body.as_bytes()),
                config,
                false,
                false
            ),
            Err(DownloadError::Body)
        ));
    }
}

#[test]
fn empty_file_and_checked_chunked_stream() {
    let (result, file) = run(
        response("200 OK", "Content-Length: 0\r\n", b""),
        Default::default(),
        false,
        false,
    )
    .unwrap();
    assert_eq!(result.written, 0);
    assert!(file.is_empty());
    let (_, file) = run(
        response(
            "200 OK",
            "Transfer-Encoding: chunked\r\n",
            b"1\r\na\r\n2\r\nbc\r\n0\r\n\r\n",
        ),
        Default::default(),
        false,
        false,
    )
    .unwrap();
    assert_eq!(file, b"abc");
}

#[test]
fn chunked_metadata_survives_length_normalization() {
    let raw = response(
        "200 OK",
        "Transfer-Encoding: chunked\r\nContent-Length: 99\r\n",
        b"1\r\na\r\n0\r\n\r\n",
    );
    runtime().block_on(async {
        let workspace = Workspace::new();
        let response = decode(raw, false).await;
        assert!(response.headers().contains_key("transfer-encoding"));
        assert!(!response.headers().contains_key("content-length"));
        assert_eq!(
            http::length(response.headers(), &Default::default()).unwrap(),
            None
        );
        let result = consume(
            response,
            Stage::create(&workspace.output()).unwrap(),
            &Default::default(),
            |_| {},
            Instant::now(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(result.destination).unwrap(), b"a");
    });
}

#[test]
fn unsupported_headers_are_rejected_before_writing() {
    for headers in [
        "Content-Length: 1\r\nContent-Length: 1\r\n",
        "Transfer-Encoding: gzip, chunked\r\n",
    ] {
        let config = DownloadConfig {
            trusted_length: Some(1),
            ..Default::default()
        };
        assert!(matches!(
            run(response("200 OK", headers, b"x"), config, false, false),
            Err(DownloadError::Framing(_))
        ));
    }
}

#[test]
fn close_delimited_needs_independent_evidence() {
    let raw = response("200 OK", "", b"hello");
    assert!(matches!(
        run(raw.clone(), Default::default(), false, false),
        Err(DownloadError::Framing(_))
    ));
    assert!(matches!(
        run(
            raw.clone(),
            DownloadConfig {
                trusted_length: Some(4),
                ..Default::default()
            },
            false,
            false
        ),
        Err(DownloadError::Length)
    ));
    assert_eq!(
        run(
            raw,
            DownloadConfig {
                trusted_length: Some(5),
                ..Default::default()
            },
            false,
            false
        )
        .unwrap()
        .1,
        b"hello"
    );
}

#[test]
fn disk_output_survives_destination_race() {
    assert!(matches!(
        run(
            response("200 OK", "Content-Length: 1\r\n", b"a"),
            Default::default(),
            false,
            true
        ),
        Err(DownloadError::DestinationExists)
    ));
}

#[test]
fn existing_regular_destination_is_preserved() {
    let workspace = Workspace::new();
    let path = workspace.output();
    std::fs::write(&path, b"existing").unwrap();
    let mut stage = Stage::create(&path).unwrap();
    stage.write(b"new").unwrap();
    assert!(matches!(
        stage.publish(3, None),
        Err(DownloadError::DestinationExists)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"existing");
}

#[test]
fn destination_is_validated_before_network_io() {
    let workspace = Workspace::new();
    let missing = workspace.output().join("file");
    let result = runtime().block_on(download(
        "http://127.0.0.1:1/fixture",
        &missing,
        &Default::default(),
        |_| {},
    ));
    assert!(
        matches!(result, Err(DownloadError::Storage(error)) if error.kind() == std::io::ErrorKind::NotFound)
    );
}

#[test]
fn dangling_destination_symlink_is_rejected_at_publication() {
    for preexisting in [true, false] {
        let workspace = Workspace::new();
        let path = workspace.output();
        let missing = path.with_file_name("missing");
        let add_link = || std::os::unix::fs::symlink(&missing, &path).unwrap();
        if preexisting {
            add_link();
        }
        let mut stage = Stage::create(&path).unwrap();
        stage.write(b"new").unwrap();
        if !preexisting {
            add_link();
        }
        assert!(matches!(
            stage.publish(3, None),
            Err(DownloadError::DestinationExists)
        ));
        assert_eq!(std::fs::read_link(&path).unwrap(), missing);
        assert!(!missing.exists());
    }
}

#[test]
fn directory_replacement_keeps_publication_and_returned_path_in_the_bound_directory() {
    let workspace = Workspace::new();
    let chosen = workspace.output();
    let moved = chosen.with_file_name("renamed");
    std::fs::create_dir(&chosen).unwrap();
    let mut stage = Stage::create(&chosen.join("output")).unwrap();
    stage.write(b"bound").unwrap();
    std::fs::rename(&chosen, &moved).unwrap();
    std::fs::create_dir(&chosen).unwrap();
    std::fs::write(chosen.join("output"), b"other directory").unwrap();
    let (actual, _) = stage.publish(5, None).unwrap();
    assert_eq!(actual, moved.canonicalize().unwrap().join("output"));
    assert_eq!(std::fs::read(actual).unwrap(), b"bound");
    assert_eq!(
        std::fs::read(chosen.join("output")).unwrap(),
        b"other directory"
    );
}

#[test]
fn removed_destination_directory_fails_without_publishing_into_replacement() {
    let workspace = Workspace::new();
    let chosen = workspace.output();
    std::fs::create_dir(&chosen).unwrap();
    let path = chosen.join("output");
    let mut stage = Stage::create(&path).unwrap();
    stage.write(b"bound").unwrap();
    std::fs::remove_dir(&chosen).unwrap();
    std::fs::create_dir(&chosen).unwrap();
    assert!(matches!(
        stage.publish(5, None),
        Err(DownloadError::DestinationUnavailable)
    ));
    assert!(!path.exists());
}

#[test]
fn clone_failure_leaves_directory_contents_untouched() {
    let workspace = Workspace::new();
    let existing = workspace.output();
    std::fs::write(&existing, b"preserve me").unwrap();
    let impossible_name = existing.with_file_name("a".repeat(1024));
    let mut stage = Stage::create(&impossible_name).unwrap();
    stage.write(b"new").unwrap();
    assert!(matches!(
        stage.publish(3, None),
        Err(DownloadError::Storage(error)) if error.kind() == std::io::ErrorKind::InvalidFilename
    ));
    assert_eq!(std::fs::read(existing).unwrap(), b"preserve me");
    assert_eq!(workspace.entries(), 1);
}

#[test]
fn local_callback_and_storage_delays_do_not_expire_body_deadline() {
    let workspace = Workspace::new();
    let path = workspace.output();
    let budget = Duration::from_millis(100);
    let config = DownloadConfig {
        no_progress_timeout: budget,
        ..Default::default()
    };
    let mut stage = Stage::create(&path).unwrap();
    stage.write_delay = budget * 2;
    let raw = response(
        "200 OK",
        "Transfer-Encoding: chunked\r\n",
        b"1\r\na\r\n1\r\nb\r\n0\r\n\r\n",
    );
    let result = runtime()
        .block_on(async {
            consume(
                decode(raw, false).await,
                stage,
                &config,
                |progress| {
                    if progress.written == 1 && progress.received == 1 {
                        std::thread::sleep(budget * 2);
                    }
                },
                Instant::now(),
            )
            .await
        })
        .unwrap();
    assert_eq!(std::fs::read(result.destination).unwrap(), b"ab");
    assert!(result.elapsed > budget * 4);
}

#[test]
fn body_timeout_after_partial_write() {
    let config = DownloadConfig {
        no_progress_timeout: Duration::from_millis(100),
        ..Default::default()
    };
    assert!(matches!(
        run(
            response("200 OK", "Content-Length: 2\r\n", b"a"),
            config,
            true,
            false
        ),
        Err(DownloadError::BodyTimeout)
    ));
}

#[test]
fn reject_status_encoding_hash_and_size() {
    for (status, headers) in [
        ("404 Missing", ""),
        ("206 Partial Content", ""),
        ("200 OK", "Content-Encoding: gzip\r\n"),
        ("200 OK", "Content-Range: bytes 0-0/2\r\n"),
    ] {
        assert!(
            run(
                response(status, headers, b"x"),
                Default::default(),
                false,
                false
            )
            .is_err()
        );
    }
    let raw = response("200 OK", "Content-Length: 1\r\n", b"x");
    assert!(matches!(
        run(
            raw,
            DownloadConfig {
                trusted_sha256: Some([0; 32]),
                ..Default::default()
            },
            false,
            false
        ),
        Err(DownloadError::Digest)
    ));
    let config = DownloadConfig {
        max_bytes: 1,
        trusted_sha256: Some([0; 32]),
        ..Default::default()
    };
    assert!(matches!(
        run(response("200 OK", "", b"xx"), config, false, false),
        Err(DownloadError::Limit)
    ));
}
