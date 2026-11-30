//! Read-only Baichuan discovery. A camera may reject this query when no external stream is open.
//! A short separate TCP connection keeps that rejection isolated from live media and recording.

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

enum ProbeOutcome {
    Resolved(bool),
    NeedsExternStream,
}

pub fn compatible(
    address: SocketAddr,
    username: &str,
    password: &str,
    channel: u8,
) -> anyhow::Result<bool> {
    if username.len() > reo_proto::USERNAME_CAP || password.len() > reo_proto::PASSWORD_CAP {
        return Ok(false);
    }
    let deadline = Instant::now() + DEADLINE;
    match probe_with_mode(address, username, password, channel, false, deadline)? {
        ProbeOutcome::Resolved(supported) => Ok(supported),
        ProbeOutcome::NeedsExternStream => {
            match probe_with_mode(address, username, password, channel, true, deadline) {
                Ok(ProbeOutcome::Resolved(supported)) => Ok(supported),
                Ok(ProbeOutcome::NeedsExternStream) => Ok(false),
                Err(error) if is_clean_probe_reject(&error) => Ok(false),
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

fn probe_with_mode(
    address: SocketAddr,
    username: &str,
    password: &str,
    channel: u8,
    subscribe_extern: bool,
    deadline: Instant,
) -> anyhow::Result<ProbeOutcome> {
    let now = Instant::now();
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return Ok(ProbeOutcome::Resolved(false));
    }
    let mut socket = TcpStream::connect_timeout(&address, remaining)?;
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
    let mut buffer = vec![0; BUFFER_BYTES];
    let mut received = 0;
    let mut subscribed = !subscribe_extern;
    let mut queried = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(ProbeOutcome::Resolved(false));
        }
        match session.poll_output(&mut buffer)? {
            Output::TcpSend { data } => {
                socket.set_write_timeout(Some(remaining))?;
                socket.write_all(data)?;
            }
            Output::Event(Event::LoggedIn(_)) if !subscribed => {
                session.handle_input(Input::Command(Command::SubscribeStream(
                    StreamSubscription {
                        channel,
                        stream_type: StreamType::Extern,
                        expected_width: 0,
                        expected_height: 0,
                    },
                )))?;
            }
            Output::Event(Event::LoggedIn(_)) if subscribed && !queried => {
                session.handle_input(Input::Command(Command::ReadTalkAbility { channel }))?;
                queried = true;
            }
            Output::Event(Event::StreamSubscribed { .. }) if !queried => {
                subscribed = true;
                session.handle_input(Input::Command(Command::ReadTalkAbility { channel }))?;
                queried = true;
            }
            Output::Event(Event::ReadTalkAbility(ability)) if queried => {
                return Ok(ProbeOutcome::Resolved(
                    super::speaker::select_profile(*ability, channel).is_ok(),
                ));
            }
            Output::Event(Event::CommandFailed { .. }) if queried && !subscribe_extern => {
                return Ok(ProbeOutcome::NeedsExternStream);
            }
            Output::Event(
                Event::LoginFailed(_) | Event::CommandFailed { .. } | Event::SessionTimeout,
            ) => {
                return Ok(ProbeOutcome::Resolved(false));
            }
            Output::Event(_) => {}
            Output::Timeout(_) => {
                // A metadata peer gets one login handshake, optional external handle, and one small ability document.
                if received == BUFFER_BYTES * 4 {
                    return Ok(ProbeOutcome::Resolved(false));
                }
                let limit = BUFFER_BYTES.min(BUFFER_BYTES * 4 - received);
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
                        return Ok(ProbeOutcome::NeedsExternStream);
                    }
                    Err(error) => return Err(error.into()),
                };
                if size == 0 {
                    return Ok(if queried && !subscribe_extern {
                        ProbeOutcome::NeedsExternStream
                    } else {
                        ProbeOutcome::Resolved(false)
                    });
                }
                received += size;
                session.handle_input(Input::TcpData(Instant::now(), &buffer[..size]))?;
            }
        }
    }
}
