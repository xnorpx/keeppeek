use super::*;
use native_tls::{TlsConnector, TlsStream};
use rcgen::{KeyIdMethod, PKCS_RSA_SHA256, PublicKeyData, SerialNumber, SignatureAlgorithm};
use rsa::pkcs1::EncodeRsaPublicKey as _;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey as _;
use rsa::sha2::{Digest as _, Sha256};
use rsa::signature::{SignatureEncoding as _, Signer as _};
use rsa::{BoxedUint, PrivateKey};
use std::net::Shutdown;

struct RsaCertKey {
    private_key: PrivateKey,
    public_pkcs1: Vec<u8>,
}

impl RsaCertKey {
    fn from_private(private_key: PrivateKey) -> Self {
        let public_pkcs1 = private_key
            .to_public_key()
            .to_pkcs1_der()
            .unwrap()
            .as_bytes()
            .to_vec();
        Self {
            private_key,
            public_pkcs1,
        }
    }

    fn from_prime_tails(p_tail: [u8; 3], q_tail: [u8; 3]) -> Self {
        let mut p = [0_u8; 128];
        p[0] = 0xc0;
        p[125..128].copy_from_slice(&p_tail);
        let mut q = [0_u8; 128];
        q[0] = 0xc0;
        q[125..128].copy_from_slice(&q_tail);
        let private_key = PrivateKey::from_p_q(
            BoxedUint::from_be_slice(&p, 1024).unwrap(),
            BoxedUint::from_be_slice(&q, 1024).unwrap(),
            BoxedUint::from(65_537_u32),
        )
        .unwrap();
        Self::from_private(private_key)
    }

    fn from_pkcs8_pem(pem_str: &str) -> Self {
        Self::from_private(PrivateKey::from_pkcs8_pem(pem_str).unwrap())
    }

    fn prepare_params(&self, params: &mut rcgen::CertificateParams) {
        let mut serial = rand::random::<[u8; 16]>().to_vec();
        serial[0] = (serial[0] & 0x7f) | 0x01;
        params.serial_number = Some(SerialNumber::from(serial));
        let spki_digest = Sha256::digest(self.subject_public_key_info());
        params.key_identifier_method = KeyIdMethod::PreSpecified(spki_digest.to_vec());
    }
}

impl PublicKeyData for RsaCertKey {
    fn der_bytes(&self) -> &[u8] {
        &self.public_pkcs1
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_RSA_SHA256
    }
}

impl rcgen::SigningKey for RsaCertKey {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        Ok(SigningKey::<Sha256>::new(self.private_key.clone())
            .sign(msg)
            .to_vec())
    }
}

fn server<F>(handler: F) -> (Server<F>, native_tls::Certificate)
where
    F: Send + Sync + 'static + Fn(&crate::Request) -> Response,
{
    let now = time::OffsetDateTime::now_utc();
    let mut ca = rcgen::CertificateParams::new(vec![]).unwrap();
    ca.distinguished_name
        .push(rcgen::DnType::CommonName, "Rouille Test CA");
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
    ca.not_before = now - time::Duration::days(1);
    ca.not_after = now + time::Duration::days(2);
    let ca_key = RsaCertKey::from_prime_tails([1, 21, 39], [2, 39, 89]);
    ca_key.prepare_params(&mut ca);
    let root = ca.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca, ca_key);

    let mut leaf = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    leaf.distinguished_name
        .push(rcgen::DnType::CommonName, "localhost");
    leaf.not_before = now - time::Duration::hours(1);
    leaf.not_after = now + time::Duration::days(1);
    leaf.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    leaf.key_usages = vec![
        rcgen::KeyUsagePurpose::DigitalSignature,
        rcgen::KeyUsagePurpose::KeyEncipherment,
    ];
    // Reuse the public fixture key across processes for the Windows native TLS key container.
    let key_pem = include_str!("test_private_key.pem");
    let key = RsaCertKey::from_pkcs8_pem(key_pem);
    key.prepare_params(&mut leaf);
    let certificate = leaf.signed_by(&key, &issuer).unwrap();
    let server = Server::new_ssl(
        "127.0.0.1:0",
        handler,
        certificate.pem().into_bytes(),
        key_pem.as_bytes().to_vec(),
    )
    .unwrap();
    (
        server,
        native_tls::Certificate::from_der(root.der()).unwrap(),
    )
}

fn client<F>(server: &Server<F>, fixture_root: native_tls::Certificate) -> TlsStream<TcpStream>
where
    F: Send + Sync + 'static + Fn(&crate::Request) -> Response,
{
    let socket = TcpStream::connect(server.server_addr()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    TlsConnector::builder()
        .disable_built_in_roots(true)
        .add_root_certificate(fixture_root)
        .build()
        .unwrap()
        .connect("localhost", socket)
        .unwrap()
}

fn terminal(client: &mut TlsStream<TcpStream>, deadline: Instant) -> bool {
    let mut buffer = [0; 64 * 1024];
    let mut bytes = 0;
    while bytes <= 64 * 1024 * 1024 + 128 * 1024 && Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || client.get_ref().set_read_timeout(Some(remaining)).is_err() {
            return false;
        }
        match client.read(&mut buffer) {
            Ok(0) => return true,
            Ok(count) => bytes += count,
            Err(error) => {
                return !matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                );
            }
        }
    }
    false
}

#[test]
fn native_tls_request_reports_secure_transport() {
    let (server, root) = server(|request| Response::text(request.is_secure().to_string()));
    let mut client = client(&server, root);
    client
        .write_all(b"GET /secure HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    server.poll_once_timeout(Duration::from_secs(2));
    let body = response_body(&mut client);
    let finished = server.join_timeout(Duration::from_secs(1));
    let _ = client.get_ref().shutdown(Shutdown::Both);
    drop(client);
    assert!(server.join_timeout(Duration::from_secs(2)));
    assert!(finished);
    assert_eq!(body, b"true");
}

#[test]
fn native_tls_abort_releases_slow_reader_and_worker_within_one_deadline() {
    let (handle_tx, handle_rx) = mpsc::sync_channel(1);
    let (dropped_tx, dropped_rx) = mpsc::sync_channel(1);
    let (server, root) = server(move |request| {
        let handle = request.response_abort_handle().unwrap();
        handle.enable_bounded_writes().unwrap();
        handle_tx.send(handle).unwrap();
        tracked_response(64 * 1024 * 1024, dropped_tx.clone())
    });
    let mut client = client(&server, root);
    client
        .write_all(b"GET /large HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    server.poll_once_timeout(Duration::from_secs(2));
    let handle = handle_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(!server.join_timeout(Duration::from_millis(100)));
    let started = Instant::now();
    let deadline = started + Duration::from_secs(1);
    let aborted = handle.abort().unwrap();
    let released = dropped_rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .is_ok();
    let body_elapsed = started.elapsed();
    let finished = server.join_timeout(deadline.saturating_duration_since(Instant::now()));
    let worker_elapsed = started.elapsed();
    let terminated = terminal(&mut client, deadline);
    let socket_elapsed = started.elapsed();
    let _ = client.get_ref().shutdown(Shutdown::Both);
    drop(client);
    assert!(server.join_timeout(Duration::from_secs(2)));
    assert!(aborted);
    assert!(
        released && body_elapsed < Duration::from_secs(1),
        "TLS body release took {body_elapsed:?}"
    );
    assert!(
        finished && worker_elapsed < Duration::from_secs(1),
        "TLS worker release took {worker_elapsed:?}"
    );
    assert!(
        terminated && socket_elapsed < Duration::from_secs(1),
        "TLS socket termination took {socket_elapsed:?}"
    );
    assert!(handle.is_finished().unwrap());
    assert!(!handle.abort().unwrap());
    eprintln!(
        "native TLS cancellation: body={body_elapsed:?}, worker={worker_elapsed:?}, socket={socket_elapsed:?}"
    );
}

#[test]
fn native_tls_completed_handle_preserves_the_next_normal_keepalive_response() {
    let (handle_tx, handle_rx) = mpsc::sync_channel(1);
    let (started_tx, started_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_rx = Mutex::new(release_rx);
    let (server, root) = server(move |request| {
        if request.url() == "/first" {
            let handle = request.response_abort_handle().unwrap();
            handle.enable_bounded_writes().unwrap();
            handle_tx.send(handle).unwrap();
            Response::text("first")
        } else {
            started_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            Response::text("second")
        }
    });
    let mut client = client(&server, root);
    client
        .write_all(b"GET /first HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    server.poll_once_timeout(Duration::from_secs(2));
    let obsolete = handle_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(response_body(&mut client), b"first");
    assert!(server.join_timeout(Duration::from_secs(1)));
    client
        .write_all(b"GET /second HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    server.poll_once_timeout(Duration::from_secs(2));
    started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let finished = obsolete.is_finished().unwrap();
    let aborted = obsolete.abort().unwrap();
    release_tx.send(()).unwrap();
    let body = response_body(&mut client);
    let joined = server.join_timeout(Duration::from_secs(1));
    let _ = client.get_ref().shutdown(Shutdown::Both);
    drop(client);
    assert!(server.join_timeout(Duration::from_secs(2)));
    assert!(finished && !aborted);
    assert_eq!(body, b"second");
    assert!(joined);
}
