// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// Previous Author: Kostya Shishkov <kostya.shiskov@gmail.com>
//
// This source file includes code originally written for the NihAV
// project. With the author's permission, it has been relicensed for,
// and ported to the Symphonia project.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::audio::AudioBuffer;
use crate::errors::{Result, unsupported_error};
use crate::io::{BitReaderLtr, FiniteBitStream, ReadBitsLtr};
use crate::mpeg_audio::{AudioObjectType, AudioSpecificConfig, strip_adts_header};

mod codebooks;
mod common;
mod cpe;
mod dsp;
mod ics;
mod window;

use common::*;

/// Pure-Rust AAC-LC (Low Complexity, ISO/IEC 14496-3) frame decoder.
///
/// Decodes raw AAC-LC access units (or ADTS-framed AAC-LC packets) for mono
/// and stereo streams into 1024-sample-per-channel `f32` planar PCM buffers.
pub struct AacLcDecoder {
    asc: AudioSpecificConfig,
    pairs: Vec<cpe::ChannelPair>,
    dsp: dsp::Dsp,
    sbinfo: GASubbandInfo,
    buf: AudioBuffer,
}

impl AacLcDecoder {
    /// Creates a new AAC-LC decoder from explicit sample rate and channel count (`1` or `2`).
    ///
    /// # Errors
    /// Returns an error if `channels` is not `1` or `2`, or `sample_rate` is zero.
    pub fn new(sample_rate: u32, channels: u8) -> Result<Self> {
        if sample_rate == 0 {
            return unsupported_error("aac: sample rate must be non-zero");
        }
        if channels == 0 || channels > 2 {
            return unsupported_error("aac: only mono and stereo streams are supported");
        }
        Self::from_asc(AudioSpecificConfig {
            object_type: AudioObjectType::Lc,
            sample_rate,
            channels,
            samples: 1024,
            sbr_present: false,
        })
    }

    /// Creates a new AAC-LC decoder from an MPEG-4 `AudioSpecificConfig` byte slice.
    ///
    /// # Errors
    /// Returns an error if the config is malformed or specifies an unsupported profile.
    pub fn from_audio_specific_config(extra_data: &[u8]) -> Result<Self> {
        let asc = AudioSpecificConfig::read(extra_data)?;
        Self::from_asc(asc)
    }

    fn from_asc(asc: AudioSpecificConfig) -> Result<Self> {
        if asc.object_type != AudioObjectType::Lc
            || asc.sbr_present
            || asc.channels == 0
            || asc.channels > 2
            || asc.samples != 1024
        {
            return unsupported_error("aac: unsupported AAC profile or configuration");
        }

        let sbinfo = GASubbandInfo::find(asc.sample_rate);
        let buf = AudioBuffer::new(asc.sample_rate, usize::from(asc.channels), asc.samples);
        Ok(Self {
            asc,
            pairs: Vec::new(),
            dsp: dsp::Dsp::new(),
            sbinfo,
            buf,
        })
    }

    /// Returns the configured output sample rate in hertz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.asc.sample_rate
    }

    /// Returns the configured output channel count (`1` or `2`).
    #[must_use]
    pub const fn channels(&self) -> u8 {
        self.asc.channels
    }

    /// Resets per-channel overlap-add delay state after a discontinuity.
    pub fn reset(&mut self) {
        for pair in &mut self.pairs {
            pair.reset();
        }
    }

    /// Decodes a single raw AAC-LC access unit (or ADTS-wrapped AAC-LC frame).
    ///
    /// # Errors
    /// Returns an error if the frame is truncated, corrupt, or uses unsupported AAC tools.
    pub fn decode(&mut self, packet: &[u8]) -> Result<&AudioBuffer> {
        let payload = strip_adts_header(packet).map_or(packet, |adts| adts.payload);
        self.buf.clear();
        let mut bs = BitReaderLtr::new(payload);
        if let Err(err) = self.decode_ga(&mut bs) {
            self.buf.clear();
            return Err(err);
        }
        Ok(&self.buf)
    }

    fn set_pair(&mut self, pair_no: usize, channel: usize, pair: bool) -> Result<()> {
        if self.pairs.len() <= pair_no {
            self.pairs
                .push(cpe::ChannelPair::new(pair, channel, self.sbinfo));
        } else {
            validate!(self.pairs[pair_no].channel == channel);
            validate!(self.pairs[pair_no].is_pair == pair);
        }

        let max_channels = usize::from(self.asc.channels);
        validate!(if pair { channel + 1 } else { channel } < max_channels);

        Ok(())
    }

    fn decode_ga<B: ReadBitsLtr + FiniteBitStream>(&mut self, bs: &mut B) -> Result<()> {
        let mut cur_pair = 0;
        let mut cur_ch = 0;
        while bs.bits_left() > 3 {
            let id = bs.read_bits_leq32(3)?;

            match id {
                0 => {
                    let _tag = bs.read_bits_leq32(4)?;
                    self.set_pair(cur_pair, cur_ch, false)?;
                    self.pairs[cur_pair].decode_ga_sce(bs, self.asc.object_type)?;
                    cur_pair += 1;
                    cur_ch += 1;
                }
                1 => {
                    let _tag = bs.read_bits_leq32(4)?;
                    self.set_pair(cur_pair, cur_ch, true)?;
                    self.pairs[cur_pair].decode_ga_cpe(bs, self.asc.object_type)?;
                    cur_pair += 1;
                    cur_ch += 2;
                }
                2 => return unsupported_error("aac: coupling channel element"),
                3 => {
                    let _tag = bs.read_bits_leq32(4)?;
                    self.set_pair(cur_pair, cur_ch, false)?;
                    self.pairs[cur_pair].decode_ga_sce(bs, self.asc.object_type)?;
                    cur_pair += 1;
                    cur_ch += 1;
                }
                4 => {
                    let _id = bs.read_bits_leq32(4)?;
                    let align = bs.read_bool()?;
                    let mut count = bs.read_bits_leq32(8)?;
                    if count == 255 {
                        count += bs.read_bits_leq32(8)?;
                    }
                    if align {
                        bs.realign();
                    }
                    bs.ignore_bits(count * 8)?;
                }
                5 => return unsupported_error("aac: program config"),
                6 => {
                    let mut count = bs.read_bits_leq32(4)? as usize;
                    if count == 15 {
                        count += bs.read_bits_leq32(8)? as usize;
                        count -= 1;
                    }
                    if count > 0 {
                        let _ext_type = bs.read_bits_leq32(4)?;
                        bs.ignore_bits(4)?;
                        for _ in 0..count - 1 {
                            bs.ignore_bits(8)?;
                        }
                    }
                }
                7 => break,
                _ => unreachable!(),
            }
        }
        let rate_idx = GASubbandInfo::find_idx(self.asc.sample_rate);
        for pair in 0..cur_pair {
            self.pairs[pair].synth_audio(&mut self.dsp, &mut self.buf, rate_idx);
        }
        Ok(())
    }
}
