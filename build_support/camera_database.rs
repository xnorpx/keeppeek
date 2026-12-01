use std::{io, thread, time::Duration};

const CAMERA_DATABASE_DOWNLOAD_ATTEMPTS: usize = 3;
const CAMERA_DATABASE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Downloads the camera database archive with the default build-time global timeout.
pub fn download_camera_database_archive(url: &str) -> io::Result<Vec<u8>> {
    download_camera_database_archive_with_timeout(url, CAMERA_DATABASE_DOWNLOAD_TIMEOUT)
}

const fn is_retryable_status(status: u16) -> bool {
    // Status codes at or above 500 include non-standard upstream edge errors such as GitHub 618.
    matches!(status, 408 | 429) || status >= 500
}

fn wait_before_retry(attempt: usize, detail: &str) -> bool {
    if attempt >= CAMERA_DATABASE_DOWNLOAD_ATTEMPTS {
        return false;
    }
    eprintln!("camera database download attempt {attempt} failed ({detail}); retrying");
    thread::sleep(Duration::from_secs(attempt as u64));
    true
}

/// Downloads the camera database archive with a bounded global request timeout per attempt.
pub fn download_camera_database_archive_with_timeout(
    url: &str,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    assert!(
        !timeout.is_zero(),
        "camera database download timeout must be nonzero"
    );
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut last_error = None;
    for attempt in 1..=CAMERA_DATABASE_DOWNLOAD_ATTEMPTS {
        let response = match agent.get(url).call() {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(status)) if !is_retryable_status(status) => {
                return Err(io::Error::other(format!(
                    "camera database download returned HTTP {status}"
                )));
            }
            Err(error) => {
                last_error = Some(format!("failed to download camera database: {error}"));
                if wait_before_retry(attempt, &error.to_string()) {
                    continue;
                }
                break;
            }
        };
        if !response.status().is_success() {
            let status = response.status();
            let message = format!("camera database download returned HTTP {status}");
            if is_retryable_status(status.as_u16()) {
                last_error = Some(message);
                if wait_before_retry(attempt, &status.to_string()) {
                    continue;
                }
                break;
            }
            return Err(io::Error::other(message));
        }
        let mut body = response.into_body();
        match body.read_to_vec() {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                last_error = Some(format!("failed to read camera database: {error}"));
                wait_before_retry(attempt, &format!("while reading: {error}"));
            }
        }
    }
    Err(io::Error::other(last_error.unwrap_or_else(|| {
        "failed to download camera database".to_owned()
    })))
}
