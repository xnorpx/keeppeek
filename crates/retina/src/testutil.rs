// Copyright (C) The Retina Authors
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod fake_camera;

#[cfg(test)]
use bytes::Bytes;
use pretty_hex::{HexConfig, PrettyHex as _};
use std::sync::OnceLock;
#[cfg(test)]
use std::{
    sync::Once,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
static INIT_LOGGING: Once = Once::new();
static FINDER: OnceLock<memchr::memmem::Finder> = OnceLock::new();

pub const NONASCII_HEX_CONFIG: HexConfig = HexConfig {
    title: true,
    ascii: false,
    width: 16,
    group: 4,
    chunk: 1,
    max_bytes: usize::MAX,
    display_offset: 0,
};

pub struct InvalidAvccFrame<'i> {
    reason: &'static str,
    data: &'i [u8],
}

impl std::fmt::Debug for InvalidAvccFrame<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvalidAvccFrame")
            .field("reason", &self.reason)
            .field("data", &self.data.hex_conf(NONASCII_HEX_CONFIG))
            .finish()
    }
}

pub fn validate_avcc_frame(data: &[u8]) -> Result<(), InvalidAvccFrame<'_>> {
    let finder = FINDER.get_or_init(|| memchr::memmem::Finder::new(&[0, 0][..]));
    let mut remaining = data;
    while let Some((len, rest)) = remaining.split_first_chunk() {
        let len = u32::from_be_bytes(*len);
        let Some((nal, rest)) = rest.split_at_checked(len as usize) else {
            return Err(InvalidAvccFrame {
                reason: "ends mid-NAL",
                data,
            });
        };
        let body = match nal {
            [] => {
                return Err(InvalidAvccFrame {
                    reason: "NAL has zero length",
                    data,
                });
            }
            [_hdr, .., 0] => {
                return Err(InvalidAvccFrame {
                    reason: "NAL has trailing zero",
                    data,
                });
            }
            [_hdr, body @ ..] => body,
        };
        for i in finder.find_iter(body) {
            if body.get(i + 2).is_some_and(|b| [0, 1, 2].contains(b)) {
                return Err(InvalidAvccFrame {
                    reason: "NAL body has forbidden Annex B byte sequence",
                    data,
                });
            }
        }
        remaining = rest;
    }
    if !remaining.is_empty() {
        return Err(InvalidAvccFrame {
            reason: "frame ends mid-NAL length prefix",
            data,
        });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) struct HexDebug(pub(crate) Vec<u8>);

#[cfg(test)]
impl std::cmp::PartialEq for HexDebug {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

#[cfg(test)]
impl std::cmp::Eq for HexDebug {}

#[cfg(test)]
impl std::fmt::Debug for HexDebug {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        pretty_hex::pretty_hex_write(f, &self.0)
    }
}

#[cfg(test)]
macro_rules! assert_eq_hex {
    ($left:expr, $right:expr) => {{
        pretty_assertions::assert_eq!(
            $crate::testutil::HexDebug(Vec::from(AsRef::<[u8]>::as_ref(&$left))),
            $crate::testutil::HexDebug(Vec::from(AsRef::<[u8]>::as_ref(&$right))),
        );
    }};
}

#[cfg(test)]
macro_rules! assert_eq_hexes {
    ($left:expr, $right:expr) => {{
        let left = $left
            .iter()
            .map(|x| $crate::testutil::HexDebug(Vec::from(AsRef::<[u8]>::as_ref(x))))
            .collect::<Vec<_>>();
        let right = $right
            .iter()
            .map(|x| $crate::testutil::HexDebug(Vec::from(AsRef::<[u8]>::as_ref(x))))
            .collect::<Vec<_>>();
        pretty_assertions::assert_eq!(left, right);
    }};
}

#[cfg(test)]
pub(crate) use {assert_eq_hex, assert_eq_hexes};

#[cfg(test)]
pub(crate) fn init_logging() {
    struct TestLogger;

    impl log::Log for TestLogger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::max_level()
        }

        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::sink(),
                    format_args!(
                        "[{}] {}: {}\n",
                        record.level(),
                        record.target(),
                        record.args()
                    ),
                );
            }
        }

        fn flush(&self) {}
    }

    static LOGGER: TestLogger = TestLogger;

    INIT_LOGGING.call_once(|| {
        if log::set_logger(&LOGGER).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    });
}

#[cfg(test)]
pub(crate) fn response(raw: &'static [u8]) -> (crate::rtsp::msg::Response, Bytes) {
    use crate::rtsp::inputs::{Contiguous, Input as _, Slice as _};
    let mut parser = crate::rtsp::parse::Parser::default();
    let mut input = Contiguous::new(raw, false);
    let (msg, body_slice) = parser.feed(&mut input).unwrap().unwrap();
    assert!(input.is_empty(), "not all bytes consumed");
    match msg {
        crate::rtsp::msg::Message::Response(r) => {
            let body_cow = body_slice.to_cow();
            let body = Bytes::copy_from_slice(&body_cow);
            (r, body)
        }
        _ => panic!("unexpected message type"),
    }
}

/// Deterministic no-I/O driver for the SANS-I/O RTSP core.
#[cfg(test)]
pub(crate) struct ScriptedDriver {
    client: crate::client::core::RtspClient,
    monotonic_base: Instant,
    wall_base: SystemTime,
}

#[cfg(test)]
impl ScriptedDriver {
    pub(crate) fn new(client: crate::client::core::RtspClient) -> Self {
        Self {
            client,
            monotonic_base: Instant::now(),
            wall_base: UNIX_EPOCH,
        }
    }

    pub(crate) fn time(&self, offset: Duration) -> crate::client::core::Time {
        crate::client::core::Time {
            monotonic: self.monotonic_base + offset,
            wall: self.wall_base + offset,
        }
    }

    pub(crate) fn handle(
        &mut self,
        input: crate::client::core::Input<'_>,
    ) -> Result<Vec<crate::client::core::Output>, crate::client::core::CoreError> {
        self.client.handle_input(input)?;
        Ok(self.drain())
    }

    pub(crate) fn client(&self) -> &crate::client::core::RtspClient {
        &self.client
    }

    pub(crate) fn drain(&mut self) -> Vec<crate::client::core::Output> {
        let mut outputs = Vec::new();
        loop {
            let output = self.client.poll_output();
            let done = matches!(output, crate::client::core::Output::Timeout(_));
            outputs.push(output);
            if done {
                return outputs;
            }
        }
    }
}
