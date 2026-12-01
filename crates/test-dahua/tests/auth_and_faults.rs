use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::time::Duration;

use test_dahua::{AuthMode, DeviceProfile, FakeDahua, Reply};

fn digest_get(origin: &str, path: &str, user: &str, pass: &str) -> (u16, String) {
    let url = format!("{origin}{path}");
    let permissive: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    let mut resp = permissive.get(&url).call().unwrap();
    let status = resp.status().as_u16();
    if status != 401 {
        return (status, resp.body_mut().read_to_string().unwrap());
    }
    let www_auth = resp
        .headers()
        .get("www-authenticate")
        .expect("401 must include WWW-Authenticate")
        .to_str()
        .unwrap()
        .to_owned();
    let (code, body, next_challenge) =
        digest_get_once(&permissive, &url, path, user, pass, &www_auth, "cnonce-0");
    if code == 401
        && let Some(challenge) = next_challenge
        && challenge.to_ascii_lowercase().contains("stale=true")
    {
        let (retry_code, retry_body, _) =
            digest_get_once(&permissive, &url, path, user, pass, &challenge, "cnonce-1");
        return (retry_code, retry_body);
    }
    (code, body)
}

fn digest_get_once(
    agent: &ureq::Agent,
    url: &str,
    path: &str,
    user: &str,
    pass: &str,
    www_auth: &str,
    cnonce: &str,
) -> (u16, String, Option<String>) {
    let params = www_auth
        .strip_prefix("Digest ")
        .expect("expected Digest challenge");
    let mut prompt = digest_auth::parse(params).unwrap();
    let mut ctx = digest_auth::AuthContext::new_with_method(
        user,
        pass,
        path,
        None::<&[u8]>,
        digest_auth::HttpMethod::GET,
    );
    ctx.set_custom_cnonce(cnonce);
    let authz = prompt.respond(&ctx).unwrap().to_string();
    let mut resp = agent
        .get(url)
        .header("Authorization", &authz)
        .call()
        .unwrap();
    let status = resp.status().as_u16();
    let challenge = resp
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let body = resp.body_mut().read_to_string().unwrap();
    (status, body, challenge)
}

#[test]
fn digest_auth_and_stale_nonce_retry_succeed() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ipc_t54ir_ze_s3())
        .credentials("admin", "secret123")
        .stale_nonces(1)
        .start()
        .unwrap();

    let (status, body) = digest_get(
        &fake.origin(),
        "/cgi-bin/magicBox.cgi?action=getSystemInfo",
        "admin",
        "secret123",
    );
    assert_eq!(status, 200);
    assert!(body.contains("deviceType=IPC-T54IR-ZE-S3"));

    let requests = fake.requests();
    assert!(requests.len() >= 3);
    assert!(!requests[0].authenticated());
    assert!(!requests[1].authenticated());
    assert!(requests.last().unwrap().authenticated());
}

#[test]
fn bad_credentials_are_rejected_and_trigger_429_lockout() {
    let fake = FakeDahua::builder()
        .credentials("admin", "correct")
        .lockout_after(2)
        .start()
        .unwrap();

    let (status1, _) = digest_get(
        &fake.origin(),
        "/cgi-bin/magicBox.cgi?action=getSystemInfo",
        "admin",
        "wrong",
    );
    assert_eq!(status1, 401);

    let (status2, _) = digest_get(
        &fake.origin(),
        "/cgi-bin/magicBox.cgi?action=getSystemInfo",
        "admin",
        "wrong",
    );
    assert_eq!(status2, 429);

    let (status3, _) = digest_get(
        &fake.origin(),
        "/cgi-bin/magicBox.cgi?action=getSystemInfo",
        "admin",
        "correct",
    );
    assert_eq!(status3, 429);

    fake.set_locked_out(false);
    let (status4, _) = digest_get(
        &fake.origin(),
        "/cgi-bin/magicBox.cgi?action=getSystemInfo",
        "admin",
        "correct",
    );
    assert_eq!(status4, 200);
}

#[test]
fn basic_auth_mode_accepts_basic_and_rejects_bad_creds() {
    let fake = FakeDahua::builder()
        .auth_mode(AuthMode::Basic)
        .credentials("test", "pw")
        .start()
        .unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();

    let unauth = agent
        .get(&format!(
            "{}/cgi-bin/magicBox.cgi?action=getSoftwareVersion",
            fake.origin()
        ))
        .call()
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);
    assert!(
        unauth
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("Basic ")
    );

    // "test:pw" -> dGVzdDpwdw==
    let mut ok = agent
        .get(&format!(
            "{}/cgi-bin/magicBox.cgi?action=getSoftwareVersion",
            fake.origin()
        ))
        .header("Authorization", "Basic dGVzdDpwdw==")
        .call()
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    assert!(ok.body_mut().read_to_string().unwrap().contains("version="));

    let bad = agent
        .get(&format!(
            "{}/cgi-bin/magicBox.cgi?action=getSoftwareVersion",
            fake.origin()
        ))
        .header("Authorization", "Basic dGVzdDp3cm9uZw==")
        .call()
        .unwrap();
    assert_eq!(bad.status().as_u16(), 401);
}

#[test]
fn redirect_vendor_error_endpoint_failure_and_delay_faults() {
    let fake = FakeDahua::builder()
        .digest(false)
        .redirect_to("http://169.254.169.254/latest/meta-data/")
        .start()
        .unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();

    let redir = agent
        .get(&format!(
            "{}/cgi-bin/magicBox.cgi?action=getSystemInfo",
            fake.origin()
        ))
        .call()
        .unwrap();
    assert_eq!(redir.status().as_u16(), 302);
    assert_eq!(
        redir.headers().get("location").unwrap().to_str().unwrap(),
        "http://169.254.169.254/latest/meta-data/"
    );

    fake.set_redirect(None);
    fake.set_endpoint_reply("/cgi-bin/encode.cgi", Reply::vendor_error("Bad Request!"))
        .unwrap();
    let mut vendor_err = agent
        .get(&format!(
            "{}/cgi-bin/encode.cgi?action=getConfigCaps",
            fake.origin()
        ))
        .call()
        .unwrap();
    assert_eq!(vendor_err.status().as_u16(), 200);
    assert_eq!(
        vendor_err.body_mut().read_to_string().unwrap(),
        "Error\r\nBad Request!\r\n"
    );

    fake.set_endpoint_reply(
        "/cgi-bin/encode.cgi",
        Reply::http(404, "text/plain", "Not Found"),
    )
    .unwrap();
    let not_found = agent
        .get(&format!(
            "{}/cgi-bin/encode.cgi?action=getConfigCaps",
            fake.origin()
        ))
        .call()
        .unwrap();
    assert_eq!(not_found.status().as_u16(), 404);

    fake.clear_endpoint_reply("/cgi-bin/encode.cgi");
    let recovered = agent
        .get(&format!(
            "{}/cgi-bin/encode.cgi?action=getConfigCaps",
            fake.origin()
        ))
        .call()
        .unwrap();
    assert_eq!(recovered.status().as_u16(), 200);

    // Delayed + hold-open reply shuts down cleanly when FakeDahua drops.
    fake.enqueue(
        Reply::raw(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n".to_vec())
            .then(Duration::from_millis(30), b"OK".to_vec())
            .hold_open(),
    )
    .unwrap();
    let mut stream = TcpStream::connect(fake.address()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(
            b"GET /cgi-bin/magicBox.cgi?action=getSystemInfo HTTP/1.1\r\nHost: dahua\r\n\r\n",
        )
        .unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut buf = [0_u8; 64];
    let n = stream.read(&mut buf).unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200 OK"));
    drop(fake);
}

#[test]
fn rejects_non_loopback_bind_address() {
    let err = FakeDahua::builder()
        .bind_ip(Ipv4Addr::new(192, 168, 1, 50))
        .start()
        .unwrap_err();
    assert!(err.to_string().contains("loopback"));
}
