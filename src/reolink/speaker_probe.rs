//! Read-only Baichuan discovery. A camera may reject this query when no external stream is open.
//! A short separate TCP connection keeps that rejection isolated from live media and recording.

use crate::cameras::TalkbackDuplexMode;
use reo_proto::{
    EncryptionMode, LoginParams,
    session::{BcSession, BcSessionConfig, Command, Event, Input, Output},
    stream::{StreamSubscription, StreamType},
};
use std::{
    io::{ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

const DEADLINE: Duration = Duration::from_secs(3);
const BUFFER_BYTES: usize = 16 * 1024;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbedSpeakerProfile {
    pub duplex: TalkbackDuplexMode,
    pub sample_rate_hz: u32,
}

enum ProbeOutcome {
    Resolved(Option<ProbedSpeakerProfile>),
    NeedsExternStream,
}

#[cfg(test)]
pub fn compatible(
    address: SocketAddr,
    username: &str,
    password: &str,
    channel: u8,
) -> anyhow::Result<bool> {
    probe(address, username, password, channel).map(|profile| profile.is_some())
}

/// Probes Baichuan `TalkAbility` and returns the negotiated duplex and sample rate.
/// Half-duplex reporting is UNTESTED ON HARDWARE.
pub fn probe(
    address: SocketAddr,
    username: &str,
    password: &str,
    channel: u8,
) -> anyhow::Result<Option<ProbedSpeakerProfile>> {
    if username.len() > reo_proto::USERNAME_CAP || password.len() > reo_proto::PASSWORD_CAP {
        return Ok(None);
    }
    let deadline = Instant::now() + DEADLINE;
    match probe_with_mode(address, username, password, channel, false, deadline)? {
        ProbeOutcome::Resolved(supported) => Ok(supported),
        ProbeOutcome::NeedsExternStream => {
            match probe_with_mode(address, username, password, channel, true, deadline) {
                Ok(ProbeOutcome::Resolved(supported)) => Ok(supported),
                Ok(ProbeOutcome::NeedsExternStream) => Ok(None),
                Err(error) if is_clean_probe_reject(&error) => Ok(None),
                Err(error) => Err(error),
            }
        }
    }
}

fn is_clean_probe_reject(error: &anyhow::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some_and(|io| {
        matches!(
            io.kind(),
            ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::UnexpectedEof
                | ErrorKind::TimedOut
                | ErrorKind::WouldBlock
        )
    })
}

fn open_probe_session(
    address: SocketAddr,
    username: &str,
    password: &str,
    channel: u8,
    remaining: Duration,
) -> anyhow::Result<(TcpStream, BcSession)> {
    let now = Instant::now();
    let socket = TcpStream::connect_timeout(&address, remaining)?;
    let mut session = BcSession::new(
        BcSessionConfig {
            tcp_recv_buf_size: BUFFER_BYTES,
            tcp_send_buf_size: BUFFER_BYTES,
            keepalive_channel: channel,
            ..BcSessionConfig::default_client()
        },
        now,
    );
    session.handle_input(Input::Command(Command::Login(LoginParams::new(
        username,
        password,
        EncryptionMode::BcEncrypt,
    ))))?;
    Ok((socket, session))
}

fn close_extern_stream(
    session: &mut BcSession,
    socket: &mut TcpStream,
    buffer: &mut [u8],
    extern_stream_id: Option<u32>,
) {
    let Some(stream_id) = extern_stream_id else {
        return;
    };
    if session
        .handle_input(Input::Command(Command::UnsubscribeStream { stream_id }))
        .is_err()
    {
        return;
    }
    while let Ok(Output::TcpSend { data }) = session.poll_output(buffer) {
        if socket.write_all(data).is_err() {
            break;
        }
    }
}

fn read_probe_socket(
    socket: &mut TcpStream,
    buffer: &mut [u8],
    received: &mut usize,
    remaining: Duration,
    queried: bool,
    subscribe_extern: bool,
    session: &mut BcSession,
) -> anyhow::Result<Option<ProbeOutcome>> {
    // A metadata peer gets one login handshake, optional external handle, and one small ability document.
    if *received == BUFFER_BYTES * 4 {
        return Ok(Some(ProbeOutcome::Resolved(None)));
    }
    let limit = BUFFER_BYTES.min(BUFFER_BYTES * 4 - *received);
    socket.set_read_timeout(Some(remaining))?;
    let size = match socket.read(&mut buffer[..limit]) {
        Ok(size) => size,
        Err(error)
            if queried
                && !subscribe_extern
                && matches!(
                    error.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof
                ) =>
        {
            return Ok(Some(ProbeOutcome::NeedsExternStream));
        }
        Err(error) => return Err(error.into()),
    };
    if size == 0 {
        return Ok(Some(if queried && !subscribe_extern {
            ProbeOutcome::NeedsExternStream
        } else {
            ProbeOutcome::Resolved(None)
        }));
    }
    *received += size;
    session.handle_input(Input::TcpData(Instant::now(), &buffer[..size]))?;
    Ok(None)
}

struct ProbeState {
    channel: u8,
    subscribe_extern: bool,
    subscribed: bool,
    extern_stream_id: Option<u32>,
    queried: bool,
}

fn handle_probe_event(
    event: Event,
    state: &mut ProbeState,
    session: &mut BcSession,
) -> anyhow::Result<Option<ProbeOutcome>> {
    match event {
        Event::LoggedIn(_) if !state.subscribed => {
            session.handle_input(Input::Command(Command::SubscribeStream(
                StreamSubscription {
                    channel: state.channel,
                    stream_type: StreamType::Extern,
                    expected_width: 0,
                    expected_height: 0,
                },
            )))?;
        }
        Event::LoggedIn(_) if state.subscribed && !state.queried => {
            session.handle_input(Input::Command(Command::ReadTalkAbility {
                channel: state.channel,
            }))?;
            state.queried = true;
        }
        Event::StreamSubscribed {
            stream_id,
            stream_type: StreamType::Extern,
            ..
        } if !state.queried => {
            state.subscribed = true;
            state.extern_stream_id = Some(stream_id);
            session.handle_input(Input::Command(Command::ReadTalkAbility {
                channel: state.channel,
            }))?;
            state.queried = true;
        }
        Event::ReadTalkAbility(ability) if state.queried => {
            let profile = super::speaker::select_profile(*ability, state.channel)
                .ok()
                .map(|config| {
                    let duplex = if config.is_full_duplex() {
                        TalkbackDuplexMode::FullDuplex
                    } else if reo_proto::talk::is_half_duplex_mode(&config.duplex) {
                        // UNTESTED ON HARDWARE: half-duplex talkback handling.
                        TalkbackDuplexMode::HalfDuplex
                    } else {
                        TalkbackDuplexMode::Unknown
                    };
                    ProbedSpeakerProfile {
                        duplex,
                        sample_rate_hz: config.audio_profile.sample_rate,
                    }
                });
            return Ok(Some(ProbeOutcome::Resolved(profile)));
        }
        Event::CommandFailed { .. } if state.queried && !state.subscribe_extern => {
            return Ok(Some(ProbeOutcome::NeedsExternStream));
        }
        Event::LoginFailed(_) | Event::CommandFailed { .. } | Event::SessionTimeout => {
            return Ok(Some(ProbeOutcome::Resolved(None)));
        }
        _ => {}
    }
    Ok(None)
}

fn probe_with_mode(
    address: SocketAddr,
    username: &str,
    password: &str,
    channel: u8,
    subscribe_extern: bool,
    deadline: Instant,
) -> anyhow::Result<ProbeOutcome> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(ProbeOutcome::Resolved(None));
    }
    let (mut socket, mut session) =
        open_probe_session(address, username, password, channel, remaining)?;
    let mut buffer = vec![0; BUFFER_BYTES];
    let mut received = 0;
    let mut state = ProbeState {
        channel,
        subscribe_extern,
        subscribed: !subscribe_extern,
        extern_stream_id: None,
        queried: false,
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            close_extern_stream(
                &mut session,
                &mut socket,
                &mut buffer,
                state.extern_stream_id,
            );
            return Ok(ProbeOutcome::Resolved(None));
        }
        match session.poll_output(&mut buffer)? {
            Output::TcpSend { data } => {
                socket.set_write_timeout(Some(remaining))?;
                socket.write_all(data)?;
            }
            Output::Event(event) => {
                if let Some(outcome) = handle_probe_event(event, &mut state, &mut session)? {
                    close_extern_stream(
                        &mut session,
                        &mut socket,
                        &mut buffer,
                        state.extern_stream_id,
                    );
                    return Ok(outcome);
                }
            }
            Output::Timeout(_) => {
                if let Some(outcome) = read_probe_socket(
                    &mut socket,
                    &mut buffer,
                    &mut received,
                    remaining,
                    state.queried,
                    subscribe_extern,
                    &mut session,
                )? {
                    close_extern_stream(
                        &mut session,
                        &mut socket,
                        &mut buffer,
                        state.extern_stream_id,
                    );
                    return Ok(outcome);
                }
            }
        }
    }
}
