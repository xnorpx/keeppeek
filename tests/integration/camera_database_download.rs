#[path = "../../build_support/camera_database.rs"]
mod camera_database;

use camera_database::{
    download_camera_database_archive, download_camera_database_archive_with_timeout,
};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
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

struct RawHttpServer {
    origin: String,
    served: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RawHttpServer {
    fn served(&self) -> usize {
        self.served.load(Ordering::Acquire)
    }
}

impl Drop for RawHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_request_head(stream: &mut TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 512];
    while request.len() < 8 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn start_raw_http_server(responses: Vec<&'static str>) -> RawHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}/cameras.zip", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let served_thread = Arc::clone(&served);
    let stop_thread = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let mut iter = responses.into_iter().peekable();
        while iter.peek().is_some() && !stop_thread.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    let response = iter.next().unwrap();
                    read_http_request_head(&mut stream);
                    // Record before writing so the client cannot observe the response ahead of the counter.
                    served_thread.fetch_add(1, Ordering::Release);
                    stream.write_all(response.as_bytes()).unwrap();
                    stream.flush().unwrap();
                    let _ = stream.shutdown(Shutdown::Write);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let mut drain = [0_u8; 64];
                    while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("unexpected listener accept failure: {error}"),
            }
        }
    });
    RawHttpServer {
        origin,
        served,
        stop,
        handle: Some(handle),
    }
}

#[test]
fn retries_non_standard_upstream_status_codes_and_returns_success_bytes() {
    let server = start_raw_http_server(vec![
        "HTTP/1.1 618 jwt:expired\r\nContent-Length: 11\r\nConnection: close\r\n\r\njwt:expired",
        "HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\narchive bytes",
    ]);

    let bytes = download_camera_database_archive(&server.origin).unwrap();

    assert_eq!(bytes, b"archive bytes");
    assert_eq!(server.served(), 2);
}

#[test]
fn non_standard_upstream_status_codes_exhaust_the_three_attempt_limit() {
    let response_618 =
        "HTTP/1.1 618 jwt:expired\r\nContent-Length: 11\r\nConnection: close\r\n\r\njwt:expired";
    let server = start_raw_http_server(vec![response_618; 4]);

    let error = download_camera_database_archive(&server.origin).unwrap_err();

    assert!(
        error.to_string().contains("618"),
        "unexpected error: {error}"
    );
    assert_eq!(server.served(), 3);
}

#[test]
fn retries_rate_limit_errors_and_returns_success_bytes() {
    let server = FakeHikvision::builder()
        .digest(false)
        .replies([
            Reply::http(429, "text/plain", "rate limited"),
            Reply::http(200, "application/zip", b"archive bytes"),
        ])
        .start()
        .unwrap();

    let bytes = download_camera_database_archive(&server.origin()).unwrap();

    assert_eq!(bytes, b"archive bytes");
    assert_eq!(server.requests().len(), 2);
}
