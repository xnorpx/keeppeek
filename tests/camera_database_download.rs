#[path = "../build_support/camera_database.rs"]
mod camera_database;

use camera_database::{
    download_camera_database_archive, download_camera_database_archive_with_timeout,
};
use std::{
    io,
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use test_hikvision::{FakeHikvision, Reply};

#[test]
fn retries_server_errors_and_returns_success_bytes() {
    let server = FakeHikvision::builder()
        .digest(false)
        .replies([
            Reply::http(500, "text/plain", "unavailable"),
            Reply::http(200, "application/zip", b"archive bytes"),
        ])
        .start()
        .unwrap();

    let bytes = download_camera_database_archive(&server.origin()).unwrap();

    assert_eq!(bytes, b"archive bytes");
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn does_not_retry_client_errors() {
    let server = FakeHikvision::builder()
        .digest(false)
        .replies([
            Reply::http(404, "text/plain", "missing"),
            Reply::http(200, "application/zip", b"archive bytes"),
        ])
        .start()
        .unwrap();

    let error = download_camera_database_archive(&server.origin()).unwrap_err();

    assert!(error.to_string().contains("404"));
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn server_errors_exhaust_the_existing_three_attempt_limit() {
    let server = FakeHikvision::builder()
        .digest(false)
        .replies([
            Reply::http(503, "text/plain", "unavailable"),
            Reply::http(503, "text/plain", "unavailable"),
            Reply::http(503, "text/plain", "unavailable"),
            Reply::http(200, "application/zip", b"archive bytes"),
        ])
        .start()
        .unwrap();

    let error = download_camera_database_archive(&server.origin()).unwrap_err();

    assert!(error.to_string().contains("503"));
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn stalled_downloads_time_out_and_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let mut held_streams = Vec::new();
        while !stop_thread.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => held_streams.push(stream),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("unexpected listener accept failure: {error}"),
            }
        }
        held_streams.len()
    });

    let started = Instant::now();
    let url = format!("http://{address}/cameras.zip");
    let error = download_camera_database_archive_with_timeout(&url, Duration::from_millis(200))
        .unwrap_err();
    let elapsed = started.elapsed();

    stop.store(true, Ordering::Release);
    let accepted = handle.join().unwrap();

    assert!(error.to_string().contains("camera database"));
    assert_eq!(accepted, 3);
    assert!(
        elapsed < Duration::from_secs(15),
        "stalled download took too long: {elapsed:?}"
    );
}
