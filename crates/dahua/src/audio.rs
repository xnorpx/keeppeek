//! Talkback capability negotiation and G.711 audio framing for Dahua devices.

use crate::auth::Authorization;
use crate::channel::Channel;
use crate::error::{Error, Kind};
use crate::record::{AudioOutputCaps, EncodeConfig};

/// Maximum G.711 payload bytes accepted per talkback frame (200 ms at 8 kHz).
pub const AUDIO_FRAME_BYTES_MAX: usize = 1600;

/// Supported G.711 audio codecs for Dahua two-way talkback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum G711Codec {
    /// G.711 mu-law (`G.711Mu` / `PCMU`).
    Pcmu,
    /// G.711 A-law (`G.711A` / `PCMA`).
    Pcma,
}

impl G711Codec {
    /// Parses a Dahua or standard codec label into a supported G.711 variant.
    pub fn from_dahua_name(name: &str) -> Option<Self> {
        let normalized = name.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "g.711mu" | "g.711u" | "g711mu" | "g711u" | "pcmu" | "ulaw" | "u-law" | "mu-law"
            | "g711_ulaw" => Some(Self::Pcmu),
            "g.711a" | "g711a" | "pcma" | "alaw" | "a-law" | "g711_alaw" => Some(Self::Pcma),
            _ => None,
        }
    }

    /// Returns the Dahua codec identifier string.
    pub const fn dahua_name(self) -> &'static str {
        match self {
            Self::Pcmu => "G.711Mu",
            Self::Pcma => "G.711A",
        }
    }

    /// Returns the HTTP `Content-Type` header value for `audio.cgi?action=postAudio`.
    pub const fn content_type(self) -> &'static str {
        match self {
            Self::Pcmu => "Audio/G.711Mu",
            Self::Pcma => "Audio/G.711A",
        }
    }

    /// Returns the PCM silence byte for this G.711 encoding.
    pub const fn silence_byte(self) -> u8 {
        match self {
            Self::Pcmu => 0xff,
            Self::Pcma => 0xd5,
        }
    }
}

/// Explicitly negotiated talkback codec, sample rate, and target channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TalkbackSelection {
    /// One-based target audio channel.
    pub channel: Channel,
    /// Selected G.711 codec.
    pub codec: G711Codec,
    /// Selected sample rate in Hz.
    pub sample_rate_hz: u32,
}

/// Negotiates G.711 talkback parameters strictly from positive device capability evidence.
///
/// Never guesses talkback support when `output_caps.supported` is `false` or when
/// neither `output_caps` nor `encode_config` positively advertises a G.711 codec
/// and valid sample rate.
///
/// # Errors
/// Returns [`Kind::Unsupported`] when talkback is unsupported, the channel exceeds
/// `channel_count`, or no G.711 PCMU/PCMA codec and sample rate are positively confirmed.
pub fn negotiate_talkback(
    output_caps: &AudioOutputCaps,
    encode_config: Option<&EncodeConfig>,
    channel: Channel,
) -> Result<TalkbackSelection, Error> {
    if !output_caps.supported {
        return Err(Error::new(Kind::Unsupported));
    }
    if output_caps
        .channel_count
        .is_some_and(|count| channel.one_based() > count)
    {
        return Err(Error::new(Kind::Unsupported));
    }
    let enc_candidate = encode_audio_candidate(encode_config, channel);
    let cap_candidates: Vec<(G711Codec, Option<u32>)> = output_caps
        .formats
        .iter()
        .filter_map(|fmt| {
            G711Codec::from_dahua_name(&fmt.codec).map(|codec| (codec, fmt.sample_rate_hz))
        })
        .collect();
    if !output_caps.formats.is_empty() && cap_candidates.is_empty() {
        return Err(Error::new(Kind::Unsupported));
    }
    let (codec, cap_rate) = if !cap_candidates.is_empty() {
        select_from_caps(&cap_candidates, enc_candidate)
    } else if let Some((codec, rate)) = enc_candidate {
        (codec, rate)
    } else {
        return Err(Error::new(Kind::Unsupported));
    };
    let sample_rate_hz = cap_rate
        .or_else(|| pick_supported_rate(&output_caps.sample_rates_hz))
        .or_else(|| enc_candidate.and_then(|(_, rate)| rate))
        .filter(|&rate| matches!(rate, 8_000 | 16_000 | 32_000 | 44_100 | 48_000))
        .ok_or_else(|| Error::new(Kind::Unsupported))?;
    Ok(TalkbackSelection {
        channel,
        codec,
        sample_rate_hz,
    })
}

fn encode_audio_candidate(
    encode_config: Option<&EncodeConfig>,
    channel: Channel,
) -> Option<(G711Codec, Option<u32>)> {
    let ch = encode_config?.channel(channel)?;
    let streams = ch.main_formats.values().chain(ch.extra_formats.values());
    for stream in streams {
        if stream.audio.enabled == Some(false) {
            continue;
        }
        if let Some(name) = stream.audio.compression.as_deref()
            && let Some(codec) = G711Codec::from_dahua_name(name)
        {
            return Some((codec, stream.audio.sample_rate_hz));
        }
    }
    None
}

fn select_from_caps(
    cap_candidates: &[(G711Codec, Option<u32>)],
    enc_candidate: Option<(G711Codec, Option<u32>)>,
) -> (G711Codec, Option<u32>) {
    if let Some((enc_codec, _)) = enc_candidate
        && let Some(&matched) = cap_candidates.iter().find(|(codec, _)| *codec == enc_codec)
    {
        return matched;
    }
    if let Some(&preferred_8k) = cap_candidates.iter().find(|(_, rate)| *rate == Some(8_000)) {
        return preferred_8k;
    }
    cap_candidates[0]
}

fn pick_supported_rate(rates: &[u32]) -> Option<u32> {
    if rates.contains(&8_000) {
        return Some(8_000);
    }
    rates
        .iter()
        .copied()
        .find(|&rate| matches!(rate, 8_000 | 16_000 | 32_000 | 44_100 | 48_000))
}

/// Validates a G.711 audio chunk against empty and maximum frame bounds.
///
/// # Errors
/// Rejects empty slices with [`Kind::InvalidInput`] and oversized slices with [`Kind::ResponseTooLarge`].
pub const fn validate_g711_chunk(samples: &[u8]) -> Result<&[u8], Error> {
    if samples.is_empty() {
        return Err(Error::new(Kind::InvalidInput));
    }
    if samples.len() > AUDIO_FRAME_BYTES_MAX {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    Ok(samples)
}

/// Frames G.711 samples to `frame_bytes`, padding any short tail with codec silence.
///
/// # Errors
/// Rejects empty inputs, zero or oversized `frame_bytes`, or inputs longer than `frame_bytes`.
pub fn frame_g711(codec: G711Codec, samples: &[u8], frame_bytes: usize) -> Result<Vec<u8>, Error> {
    let samples = validate_g711_chunk(samples)?;
    if frame_bytes == 0 || frame_bytes > AUDIO_FRAME_BYTES_MAX || samples.len() > frame_bytes {
        return Err(Error::new(Kind::InvalidInput));
    }
    let mut framed = Vec::with_capacity(frame_bytes);
    framed.extend_from_slice(samples);
    framed.resize(frame_bytes, codec.silence_byte());
    Ok(framed)
}

/// Maximum byte size allowed for the initial `postAudio` HTTP/1.1 request head.
pub const POST_AUDIO_HEAD_BYTES_MAX: usize = 8192 + 1024;

/// Formats HTTP/1.1 request headers for `audio.cgi?action=postAudio&httptype=singlepart`.
///
/// # Errors
/// Rejects invalid host headers (empty or containing control bytes), missing length framing,
/// or headers exceeding [`POST_AUDIO_HEAD_BYTES_MAX`].
pub fn post_audio_request_head(
    host_header: &str,
    channel: Channel,
    codec: G711Codec,
    authorization: Option<&Authorization>,
    chunked: bool,
    content_length: Option<usize>,
) -> Result<String, Error> {
    if host_header.is_empty()
        || host_header.len() > 512
        || host_header.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(Error::new(Kind::InvalidInput));
    }
    if !chunked && content_length.is_none() {
        return Err(Error::new(Kind::InvalidInput));
    }
    let mut head = format!(
        "POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel={} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Content-Type: {}\r\n",
        channel.one_based(),
        codec.content_type()
    );
    if let Some(auth) = authorization {
        head.push_str(&format!("Authorization: {}\r\n", auth.as_str()));
    }
    if chunked {
        head.push_str("Transfer-Encoding: chunked\r\n");
    } else if let Some(length) = content_length {
        head.push_str(&format!("Content-Length: {length}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    if head.len() > POST_AUDIO_HEAD_BYTES_MAX {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    Ok(head)
}

/// Encodes one HTTP/1.1 chunked transfer-encoding frame for `samples`.
///
/// # Errors
/// Rejects empty or oversized sample slices.
pub fn encode_http_chunk(samples: &[u8]) -> Result<Vec<u8>, Error> {
    let samples = validate_g711_chunk(samples)?;
    let prefix = format!("{:x}\r\n", samples.len());
    let mut out = Vec::with_capacity(prefix.len() + samples.len() + 2);
    out.extend_from_slice(prefix.as_bytes());
    out.extend_from_slice(samples);
    out.extend_from_slice(b"\r\n");
    Ok(out)
}
