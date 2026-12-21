//! Fragmented MP4 output with publishable initialization and media byte ranges.
//!
//! Tracks are fixed when the writer starts. A track may add codec sample descriptions between
//! fragments, and each fragment selects one description for all of its samples. Samples are
//! buffered until the caller flushes a fragment, allowing the caller to choose keyframe-aligned
//! boundaries. Each returned range has been flushed to the underlying writer and can be indexed
//! or served independently alongside the initialization range.

mod budget;

use crate::{
    mp4box::{
        mfhd::MfhdBox, mvex::MvexBox, tfdt::TfdtBox, tfhd::TfhdBox, traf::TrafBox, trex::TrexBox,
        trun::TrunBox,
    },
    track::{CompositionRange, Mp4TrackWriter},
    *,
};
use std::io::{Cursor, IoSlice, Seek, SeekFrom, Write};

const SYNC_SAMPLE_FLAGS: u32 = 0x0200_0000;
const NON_SYNC_SAMPLE_FLAGS: u32 = 0x0101_0000;
const INITIALIZATION_METADATA_CAPACITY: u64 = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// A contiguous byte range in the generated MP4 file.
pub struct Mp4ByteRange {
    /// Absolute byte offset from the beginning of the writer.
    pub offset: u64,
    /// Number of bytes in the range.
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Metadata for one completed `moof`/`mdat` fragment.
pub struct Mp4FragmentInfo {
    /// Monotonically increasing `mfhd` sequence number.
    pub sequence_number: u32,
    /// Exact byte range containing the complete fragment.
    pub range: Mp4ByteRange,
    /// Exact file location of the first video sync sample, when the fragment contains video.
    pub video_keyframe: Option<Mp4SampleLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentedTrackConfig {
    pub track_type: TrackType,
    pub timescale: u32,
    pub language: String,
    pub sample_descriptions: Vec<MediaConfig>,
}

#[derive(Debug)]
struct FragmentTrack {
    track_id: u32,
    track_type: TrackType,
    timescale: u32,
    language: String,
    sample_descriptions: Vec<MediaConfig>,
    sample_description_count: u32,
    pending_sample_description_index: Option<u32>,
    composition_range: CompositionRange,
    pending_payload: u64,
    has_composition_offsets: bool,
    samples: Vec<Mp4Sample>,
    source_timing: source_rtp::SourceTiming,
    committed_epoch: Option<SourceRtpTime>,
    pending_epoch: Option<SourceRtpTime>,
}

#[derive(Debug)]
/// Writes an initialization segment followed by explicitly flushed MP4 fragments.
///
/// Video fragments must begin with a sync sample. The track set cannot change after
/// [`Self::write_start`], but a track may register a new sample description between fragments.
pub struct FragmentedMp4Writer<W> {
    writer: W,
    tracks: Vec<FragmentTrack>,
    initialization: Mp4ByteRange,
    movie_timescale: u32,
    moov_offset: u64,
    written_offset: u64,
    sequence_number: u32,
    poisoned: bool,
    committed_metadata_bytes: u64,
    committed_box_count: u64,
    scratch_moof: MoofBox,
    scratch_spare_trafs: Vec<TrafBox>,
    scratch_header: Vec<u8>,
    scratch_emsg: Vec<u8>,
    scratch_coalesce: Vec<u8>,
    scratch_slices: Vec<FragmentSlice>,
}

#[derive(Debug, Clone, Copy)]
enum FragmentSlice {
    Header,
    Coalesced { start: usize, len: usize },
    Sample { track: usize, sample: usize },
}

/// Upper bound on recovery work for the committed file and the current open fragment.
#[derive(Clone, Copy, Debug, Default)]
pub struct FragmentedMetadataUsage {
    pub bytes: u64,
    pub boxes: u64,
    pub fragments: u32,
    pub pending_moof_bytes: u64,
}

impl FragmentedMetadataUsage {
    // The moof header (8) and full mfhd (16) total 24 bytes. Reserve 32.
    const MOOF_HEADER_BYTES_MAX: u64 = 32;
    // Excluding per-sample entries, the writer emits traf (8), tfhd (at most 32
    // with a description index and all three defaults), version-1 tfdt (20)
    // and trun (20, including data_offset). Reserve twice those 80 bytes.
    const TRACK_TABLE_HEADER_BYTES_MAX: u64 = 160;
    /// Duration, size, flags and composition offset can each consume one u32.
    pub const SAMPLE_TABLE_ENTRY_BYTES_MAX: u64 = 4 * std::mem::size_of::<u32>() as u64;

    /// Conservative usage after one access unit, including a possible new fragment and event.
    pub const fn with_next_sample(self) -> Self {
        let moof_bytes = Self::MOOF_HEADER_BYTES_MAX
            + Self::TRACK_TABLE_HEADER_BYTES_MAX
            + Self::SAMPLE_TABLE_ENTRY_BYTES_MAX;
        Self {
            bytes: self.bytes + moof_bytes + HEADER_SIZE + source_rtp::NEXT_SAMPLE_BYTES_MAX,
            boxes: self.boxes + 3, // moof, mdat and emsg
            fragments: self.fragments.saturating_add(1),
            pending_moof_bytes: self.pending_moof_bytes + moof_bytes,
        }
    }
}

impl<W> FragmentedMp4Writer<W> {
    /// Returns the flushed `ftyp`/`moov` initialization range.
    pub const fn initialization(&self) -> Mp4ByteRange {
        self.initialization
    }

    /// Conservative recording inspection cost, including the current unpublished fragment.
    /// Includes the mdat header and excludes its encoded sample payload.
    pub fn metadata_usage(&self) -> FragmentedMetadataUsage {
        let mut usage = FragmentedMetadataUsage {
            bytes: self.committed_metadata_bytes,
            boxes: self.committed_box_count,
            fragments: self.sequence_number - 1,
            pending_moof_bytes: 0,
        };
        if self.has_pending_samples() {
            usage.pending_moof_bytes = FragmentedMetadataUsage::MOOF_HEADER_BYTES_MAX;
            usage.bytes += HEADER_SIZE; // mdat
            usage.boxes += 2;
            usage.fragments += 1;
        }
        for track in &self.tracks {
            let count = track.samples.len() as u64;
            if count == 0 {
                continue;
            }
            // tfhd/tfdt/trun plus all four optional u32 table entries per sample.
            usage.pending_moof_bytes += FragmentedMetadataUsage::TRACK_TABLE_HEADER_BYTES_MAX
                + FragmentedMetadataUsage::SAMPLE_TABLE_ENTRY_BYTES_MAX * count;
            let (event_bytes, event_count) = track.source_timing.event_budget();
            usage.bytes += event_bytes;
            usage.boxes += event_count;
        }
        usage.bytes += usage.pending_moof_bytes;
        usage
    }

    /// Consumes the fragmented writer and returns its underlying writer.
    pub fn into_writer(self) -> W {
        self.writer
    }

    /// Returns whether at least one track has a sample waiting for the next fragment flush.
    pub fn has_pending_samples(&self) -> bool {
        self.tracks.iter().any(|track| !track.samples.is_empty())
    }

    /// Drops uncommitted media without changing fragments already written.
    pub fn discard_pending_samples(&mut self) {
        for track in &mut self.tracks {
            track.pending_epoch = track.committed_epoch;
            track.composition_range = CompositionRange::default();
            track.pending_payload = 0;
            track.has_composition_offsets = false;
            track.samples.clear();
            track.source_timing = source_rtp::SourceTiming::default();
            track.pending_sample_description_index = None;
        }
    }
}

impl<W: Write + Seek> FragmentedMp4Writer<W> {
    /// Writes and flushes the initialization range for a fixed set of tracks.
    pub fn write_start(
        writer: W,
        config: &Mp4Config,
        track_configs: &[TrackConfig],
    ) -> Result<Self> {
        let track_configs = track_configs
            .iter()
            .map(|track| FragmentedTrackConfig {
                track_type: track.track_type,
                timescale: track.timescale,
                language: track.language.clone(),
                sample_descriptions: vec![track.media_conf.clone()],
            })
            .collect::<Vec<_>>();
        Self::write_start_with_sample_descriptions(writer, config, &track_configs)
    }

    pub fn write_start_with_sample_descriptions(
        mut writer: W,
        config: &Mp4Config,
        track_configs: &[FragmentedTrackConfig],
    ) -> Result<Self> {
        if track_configs.is_empty() {
            return Err(Error::InvalidData(
                "fragmented MP4 requires at least one track",
            ));
        }
        if config.timescale == 0 || track_configs.iter().any(|track| track.timescale == 0) {
            return Err(Error::InvalidData("MP4 timescales must be non-zero"));
        }
        if track_configs
            .iter()
            .any(|track| track.sample_descriptions.is_empty())
        {
            return Err(Error::InvalidData(
                "fragmented MP4 tracks require a sample description",
            ));
        }

        let init_start = writer.stream_position()?;
        let mut scratch_header = Vec::with_capacity(INITIALIZATION_METADATA_CAPACITY as usize + 64);
        FtypBox {
            major_brand: config.major_brand,
            minor_version: config.minor_version,
            compatible_brands: config.compatible_brands.clone(),
        }
        .write_box(&mut scratch_header)?;
        let moov_offset = init_start + scratch_header.len() as u64;

        let mut tracks = Vec::with_capacity(track_configs.len());
        for (index, track_config) in track_configs.iter().enumerate() {
            let track_id = u32::try_from(index + 1)
                .map_err(|_| Error::InvalidData("too many fragmented MP4 tracks"))?;
            let sample_description_count = track_config
                .sample_descriptions
                .len()
                .try_into()
                .map_err(|_| Error::InvalidData("too many sample descriptions"))?;
            tracks.push(FragmentTrack {
                track_id,
                track_type: track_config.track_type,
                timescale: track_config.timescale,
                language: track_config.language.clone(),
                sample_descriptions: track_config.sample_descriptions.clone(),
                sample_description_count,
                pending_sample_description_index: None,
                composition_range: CompositionRange::default(),
                pending_payload: 0,
                has_composition_offsets: false,
                samples: Vec::with_capacity(64),
                committed_epoch: None,
                pending_epoch: None,
                source_timing: source_rtp::SourceTiming::default(),
            });
        }
        append_initialization_metadata(&mut scratch_header, config.timescale, &tracks)?;
        writer.write_all(&scratch_header)?;
        writer.flush()?;
        scratch_header.clear();
        let init_end = moov_offset + INITIALIZATION_METADATA_CAPACITY;
        let track_capacity = tracks.len();
        Ok(Self {
            writer,
            tracks,
            initialization: Mp4ByteRange {
                offset: init_start,
                size: init_end - init_start,
            },
            movie_timescale: config.timescale,
            moov_offset,
            written_offset: init_end,
            sequence_number: 1,
            poisoned: false,
            committed_metadata_bytes: init_end - init_start,
            committed_box_count: 3,
            scratch_moof: MoofBox {
                mfhd: MfhdBox::default(),
                trafs: SharedSlice::with_capacity(track_capacity),
            },
            scratch_spare_trafs: Vec::with_capacity(track_capacity),
            scratch_header,
            scratch_emsg: Vec::new(),
            scratch_coalesce: Vec::new(),
            scratch_slices: Vec::new(),
        })
    }

    pub fn add_sample_description(
        &mut self,
        track_id: u32,
        description: MediaConfig,
    ) -> Result<u32> {
        self.ensure_not_poisoned()?;
        let track_index = track_id.saturating_sub(1) as usize;
        let track = self
            .tracks
            .get(track_index)
            .filter(|track| track.track_id == track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        if media_config_track_type(&description) != track.track_type {
            return Err(Error::InvalidData(
                "sample description does not match the track type",
            ));
        }
        if let Some(index) = track
            .sample_descriptions
            .iter()
            .position(|existing| existing == &description)
        {
            return u32::try_from(index + 1)
                .map_err(|_| Error::InvalidData("too many sample descriptions"));
        }
        if self.has_pending_samples() {
            return Err(Error::InvalidData(
                "sample descriptions can change only at a fragment boundary",
            ));
        }
        let track = &mut self.tracks[track_index];
        track.sample_descriptions.push(description);
        track.sample_description_count = track
            .sample_descriptions
            .len()
            .try_into()
            .map_err(|_| Error::InvalidData("too many sample descriptions"))?;
        let metadata = match initialization_metadata(self.movie_timescale, &self.tracks) {
            Ok(metadata) => metadata,
            Err(error) => {
                let track = &mut self.tracks[track_index];
                track.sample_descriptions.pop();
                track.sample_description_count -= 1;
                return Err(error);
            }
        };
        let media_end = self.written_offset;
        if let Err(error) =
            write_initialization_metadata_bytes(&mut self.writer, self.moov_offset, &metadata)
        {
            let track = &mut self.tracks[track_index];
            track.sample_descriptions.pop();
            track.sample_description_count -= 1;
            self.poisoned = true;
            return Err(error);
        }
        if let Err(error) = self.writer.seek(SeekFrom::Start(media_end)) {
            self.poisoned = true;
            return Err(error.into());
        }
        Ok(self.tracks[track_index].sample_description_count)
    }

    /// Adds a sample to the current fragment.
    ///
    /// Samples for each track must have increasing decode timestamps. The first video sample in
    /// every fragment must be a sync sample.
    pub fn write_sample(&mut self, track_id: u32, sample: Mp4Sample) -> Result<()> {
        self.write_sample_with_description(track_id, 1, sample)
    }

    pub fn write_sample_with_description(
        &mut self,
        track_id: u32,
        sample_description_index: u32,
        sample: Mp4Sample,
    ) -> Result<()> {
        self.write_sample_with_source_timing(track_id, sample_description_index, sample, None)
    }

    /// Attaches measured source packet timing to this stored access unit, when available.
    pub fn write_sample_with_source_timing(
        &mut self,
        track_id: u32,
        sample_description_index: u32,
        sample: Mp4Sample,
        source_rtp: Option<SourceRtpPacket>,
    ) -> Result<()> {
        self.ensure_not_poisoned()?;
        if sample.duration == 0 {
            return Err(Error::InvalidData("fragmented MP4 sample duration is zero"));
        }
        u32::try_from(sample.bytes.len())
            .map_err(|_| Error::InvalidData("fragmented MP4 sample exceeds 4 GiB"))?;

        let track = self
            .tracks
            .get_mut(track_id.saturating_sub(1) as usize)
            .filter(|track| track.track_id == track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        if sample_description_index == 0
            || sample_description_index > track.sample_description_count
        {
            return Err(Error::InvalidData(
                "sample description index is out of range",
            ));
        }
        if track
            .pending_sample_description_index
            .is_some_and(|pending| pending != sample_description_index)
        {
            return Err(Error::InvalidData(
                "sample description can change only at a fragment boundary",
            ));
        }
        if track.track_type == TrackType::Video && track.samples.is_empty() && !sample.is_sync {
            return Err(Error::InvalidData(
                "fragmented MP4 video fragment must start with a sync sample",
            ));
        }
        let measured = source_rtp
            .map(|packet| {
                let pts = i64::try_from(
                    i128::from(sample.start_time) + i128::from(sample.rendering_offset),
                )
                .map_err(|_| Error::InvalidData("source RTP presentation anchor exceeds i64"))?;
                Ok::<_, Error>(packet.recorded(track.pending_epoch, pts))
            })
            .transpose()?;
        if track.samples.len() == u32::MAX as usize {
            return Err(Error::InvalidData(
                "fragmented MP4 fragment has too many samples",
            ));
        }
        let composition_range = track.composition_range.including(sample.rendering_offset)?;
        let pending_payload = track
            .pending_payload
            .checked_add(sample.bytes.len() as u64)
            .ok_or(Error::InvalidData("fragmented MP4 payload size overflow"))?;
        if let Some(previous) = track.samples.last_mut() {
            let delta = sample
                .start_time
                .checked_sub(previous.start_time)
                .filter(|delta| *delta > 0)
                .ok_or(Error::InvalidData(
                    "fragmented MP4 sample decode times are not increasing",
                ))?;
            previous.duration = u32::try_from(delta)
                .map_err(|_| Error::InvalidData("fragmented MP4 sample duration exceeds u32"))?;
        }
        track.composition_range = composition_range;
        track.pending_sample_description_index = Some(sample_description_index);
        track.pending_epoch = measured;
        if let Some(value) = measured {
            track.source_timing.add(track.samples.len() as u32, value);
        }
        track.pending_payload = pending_payload;
        track.has_composition_offsets |= sample.rendering_offset != 0;
        track.samples.push(sample);
        Ok(())
    }

    /// Writes and flushes all pending samples as one `moof`/`mdat` fragment.
    ///
    /// Returns `None` when no samples are pending.
    pub fn flush_fragment(&mut self) -> Result<Option<Mp4FragmentInfo>> {
        self.ensure_not_poisoned()?;
        if !self.has_pending_samples() {
            return Ok(None);
        }

        let fragment_start = self.written_offset;
        self.scratch_moof.mfhd.sequence_number = self.sequence_number;
        self.scratch_moof
            .trafs
            .append(&mut self.scratch_spare_trafs);
        self.scratch_emsg.clear();
        let mut payload_len = 0u64;
        let mut active_traf_count = 0usize;
        let mut emsg_box_count = 0u64;

        for track in self.tracks.iter().filter(|track| !track.samples.is_empty()) {
            let sample_count = u32::try_from(track.samples.len())
                .map_err(|_| Error::InvalidData("fragmented MP4 fragment has too many samples"))?;
            payload_len = payload_len
                .checked_add(track.pending_payload)
                .ok_or(Error::InvalidData("fragmented MP4 payload size overflow"))?;
            let first_sample = &track.samples[0];
            let (_, boxes) = track.source_timing.write_events_into(
                track.track_id,
                self.sequence_number,
                track.timescale,
                first_sample.start_time,
                &mut self.scratch_emsg,
            )?;
            emsg_box_count += boxes;
            if active_traf_count == self.scratch_moof.trafs.len() {
                self.scratch_moof.trafs.push(TrafBox::default());
            }
            populate_reused_traf(
                &mut self.scratch_moof.trafs[active_traf_count],
                track,
                sample_count,
            );
            active_traf_count += 1;
        }
        if self.scratch_moof.trafs.len() > active_traf_count {
            self.scratch_spare_trafs
                .extend(self.scratch_moof.trafs.drain(active_traf_count..));
        }

        let mdat_size = HEADER_SIZE
            .checked_add(payload_len)
            .ok_or(Error::InvalidData("fragmented MP4 mdat size overflow"))?;
        if mdat_size > u64::from(u32::MAX) {
            return Err(Error::InvalidData(
                "fragmented MP4 mdat exceeds 32-bit box size",
            ));
        }
        let metadata_size = self
            .scratch_moof
            .box_size()
            .checked_add(self.scratch_emsg.len() as u64)
            .and_then(|size| size.checked_add(HEADER_SIZE))
            .ok_or(Error::InvalidData("fragmented MP4 data offset overflow"))?;
        let mut payload_offset = metadata_size;
        let mut video_keyframe = None;
        for (traf, track) in self
            .scratch_moof
            .trafs
            .iter_mut()
            .zip(self.tracks.iter().filter(|track| !track.samples.is_empty()))
        {
            traf.trun.as_mut().unwrap().data_offset = Some(
                i32::try_from(payload_offset)
                    .map_err(|_| Error::InvalidData("fragmented MP4 data offset exceeds i32"))?,
            );
            if video_keyframe.is_none() && track.track_type == TrackType::Video {
                let first_sample = &track.samples[0];
                if first_sample.is_sync {
                    video_keyframe = Some(Mp4SampleLocation {
                        offset: fragment_start
                            .checked_add(payload_offset)
                            .ok_or(Error::InvalidData("keyframe byte offset overflow"))?,
                        size: u32::try_from(first_sample.bytes.len()).map_err(|_| {
                            Error::InvalidData("fragmented MP4 sample exceeds 4 GiB")
                        })?,
                    });
                }
            }
            payload_offset = payload_offset
                .checked_add(track.pending_payload)
                .ok_or(Error::InvalidData("fragmented MP4 data offset overflow"))?;
        }

        self.scratch_header.clear();
        self.scratch_header.reserve(metadata_size as usize);
        self.scratch_moof.write_box(&mut self.scratch_header)?;
        if !self.scratch_emsg.is_empty() {
            self.scratch_header.extend_from_slice(&self.scratch_emsg);
        }
        BoxHeader::new(BoxType::MdatBox, mdat_size).write(&mut self.scratch_header)?;
        debug_assert_eq!(
            self.scratch_header.len() as u64,
            metadata_size,
            "fragment header bytes must match computed metadata_size"
        );
        if let Err(error) = write_fragment_vectored(
            &mut self.writer,
            &self.scratch_header,
            &self.tracks,
            &mut self.scratch_coalesce,
            &mut self.scratch_slices,
        )
        .and_then(|()| self.writer.flush().map_err(Into::into))
        {
            self.poisoned = true;
            return Err(error);
        }
        let fragment_size = metadata_size
            .checked_add(payload_len)
            .ok_or(Error::InvalidData("fragmented MP4 size overflow"))?;
        let fragment_end = fragment_start
            .checked_add(fragment_size)
            .ok_or(Error::InvalidData("fragmented MP4 offset overflow"))?;
        self.written_offset = fragment_end;
        self.committed_metadata_bytes += metadata_size;
        self.committed_box_count += 2 + emsg_box_count;
        for track in &mut self.tracks {
            track.committed_epoch = track.pending_epoch;
            track.composition_range = CompositionRange::default();
            track.pending_payload = 0;
            track.has_composition_offsets = false;
            track.samples.clear();
            track.source_timing = source_rtp::SourceTiming::default();
            track.pending_sample_description_index = None;
        }

        let info = Mp4FragmentInfo {
            sequence_number: self.sequence_number,
            range: Mp4ByteRange {
                offset: fragment_start,
                size: fragment_size,
            },
            video_keyframe,
        };
        self.sequence_number = self
            .sequence_number
            .checked_add(1)
            .ok_or(Error::InvalidData(
                "fragmented MP4 sequence number overflow",
            ))?;
        Ok(Some(info))
    }

    /// Finishes one track's trailing sample at the next sample's decode timestamp, then flushes.
    ///
    /// This is useful for keyframe boundaries where the next sync sample belongs to a new
    /// fragment but its timestamp determines the preceding fragment's final sample duration.
    pub fn flush_fragment_before_sample(
        &mut self,
        track_id: u32,
        next_start_time: u64,
    ) -> Result<Option<Mp4FragmentInfo>> {
        self.ensure_not_poisoned()?;
        let track = self
            .tracks
            .get_mut(track_id.saturating_sub(1) as usize)
            .filter(|track| track.track_id == track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        if let Some(last) = track.samples.last_mut() {
            let duration = next_start_time
                .checked_sub(last.start_time)
                .filter(|duration| *duration > 0)
                .ok_or(Error::InvalidData(
                    "fragment boundary does not follow the trailing sample",
                ))?;
            last.duration = u32::try_from(duration)
                .map_err(|_| Error::InvalidData("fragmented MP4 sample duration exceeds u32"))?;
        }
        self.flush_fragment()
    }

    /// Flushes the final pending fragment without rewriting the initialization metadata.
    pub fn write_end(&mut self) -> Result<Option<Mp4FragmentInfo>> {
        self.flush_fragment()
    }

    const fn ensure_not_poisoned(&self) -> Result<()> {
        if self.poisoned {
            Err(Error::InvalidData("fragmented MP4 writer is poisoned"))
        } else {
            Ok(())
        }
    }
}

fn populate_reused_traf(traf: &mut TrafBox, track: &FragmentTrack, sample_count: u32) {
    let first_sample = &track.samples[0];
    let has_composition_offsets = track.has_composition_offsets;
    let has_multiple_descriptions = track.sample_description_count > 1;
    traf.source_timing = Default::default();
    traf.tfhd = TfhdBox {
        flags: budget::tfhd_flags(has_multiple_descriptions),
        track_id: track.track_id,
        base_data_offset: None,
        sample_description_index: has_multiple_descriptions.then(|| {
            track
                .pending_sample_description_index
                .expect("multiple sample descriptions require an active description index")
        }),
        default_sample_duration: Some(first_sample.duration),
        default_sample_size: Some(
            u32::try_from(first_sample.bytes.len())
                .expect("fragmented first sample length must fit u32"),
        ),
        default_sample_flags: Some(default_sample_flags(track.track_type)),
        ..TfhdBox::default()
    };
    traf.tfdt = Some(TfdtBox {
        version: 1,
        base_media_decode_time: first_sample.start_time,
        ..TfdtBox::default()
    });
    let trun = traf.trun.get_or_insert_with(TrunBox::default);
    trun.version = track.composition_range.version();
    trun.flags = budget::trun_flags(has_composition_offsets);
    trun.sample_count = sample_count;
    trun.data_offset = Some(0);
    trun.first_sample_flags = None;
    trun.sample_durations.clear();
    trun.sample_durations
        .extend(track.samples.iter().map(|sample| sample.duration));
    trun.sample_sizes.clear();
    trun.sample_sizes.extend(track.samples.iter().map(|sample| {
        u32::try_from(sample.bytes.len()).expect("fragmented sample length must fit u32")
    }));
    trun.sample_flags.clear();
    trun.sample_flags.extend(
        track
            .samples
            .iter()
            .map(|sample| sample_flags(track.track_type, sample.is_sync)),
    );
    trun.sample_cts.clear();
    if has_composition_offsets {
        trun.sample_cts.extend(
            track
                .samples
                .iter()
                .map(|sample| sample.rendering_offset as u32),
        );
    }
}

/// Normalizes every `tfhd` sample description index in `fragment` to `1` in place.
///
/// Returns `true` when at least one `tfhd` entry was updated. Does not allocate or copy `mdat`.
pub fn normalize_fragment_sample_description_indices_in_place(fragment: &mut [u8]) -> Result<bool> {
    let (moof_header_len, moof_end) = parse_slice_box_header(fragment, 0, fragment.len())
        .and_then(|(box_type, hdr_len, box_end)| {
            if box_type != BoxType::MoofBox {
                return Err(Error::InvalidData(
                    "fragment must begin with one complete moof box",
                ));
            }
            Ok((hdr_len, box_end))
        })?;

    let mut pos = moof_header_len;
    let mut saw_mfhd = false;
    let mut modified = false;
    while pos < moof_end {
        let (child_type, child_hdr_len, child_end) =
            parse_slice_box_header(fragment, pos, moof_end)?;
        match child_type {
            BoxType::MfhdBox => saw_mfhd = true,
            BoxType::TrafBox => {
                modified |= normalize_traf_in_place(fragment, pos + child_hdr_len, child_end)?;
            }
            _ => {}
        }
        pos = child_end;
    }
    if !saw_mfhd {
        return Err(Error::BoxNotFound(BoxType::MfhdBox));
    }
    Ok(modified)
}

pub fn normalize_fragment_sample_description_indices(fragment: &[u8]) -> Result<Vec<u8>> {
    let mut normalized = fragment.to_vec();
    normalize_fragment_sample_description_indices_in_place(&mut normalized)?;
    Ok(normalized)
}

fn parse_slice_box_header(
    buf: &[u8],
    start: usize,
    limit: usize,
) -> Result<(BoxType, usize, usize)> {
    let remaining = limit
        .checked_sub(start)
        .ok_or(Error::InvalidData("box offset exceeds slice limit"))?;
    if remaining < HEADER_SIZE as usize {
        return Err(Error::InvalidData("box is truncated"));
    }
    let size32 = u32::from_be_bytes([buf[start], buf[start + 1], buf[start + 2], buf[start + 3]]);
    let box_type = BoxType::from(u32::from_be_bytes([
        buf[start + 4],
        buf[start + 5],
        buf[start + 6],
        buf[start + 7],
    ]));
    let (hdr_len, total_size) = if size32 == 1 {
        if remaining < 16 {
            return Err(Error::InvalidData("box is truncated"));
        }
        let largesize = u64::from_be_bytes(buf[start + 8..start + 16].try_into().unwrap());
        if largesize < 16 {
            return Err(Error::InvalidData("64-bit box size too small"));
        }
        (
            16usize,
            usize::try_from(largesize).map_err(|_| Error::InvalidData("box size overflow"))?,
        )
    } else if size32 < HEADER_SIZE as u32 {
        return Err(Error::InvalidData("box size is smaller than its header"));
    } else {
        (8usize, size32 as usize)
    };
    let end = start
        .checked_add(total_size)
        .filter(|&end| end <= limit)
        .ok_or(Error::InvalidData("box exceeds parent boundary"))?;
    Ok((box_type, hdr_len, end))
}

fn normalize_traf_in_place(fragment: &mut [u8], mut pos: usize, traf_end: usize) -> Result<bool> {
    let mut saw_tfhd = false;
    let mut modified = false;
    while pos < traf_end {
        let (child_type, child_hdr_len, child_end) =
            parse_slice_box_header(fragment, pos, traf_end)?;
        if child_type == BoxType::TfhdBox {
            saw_tfhd = true;
            let body_start = pos + child_hdr_len;
            if child_end.saturating_sub(body_start) < 8 {
                return Err(Error::InvalidData("tfhd box is too small"));
            }
            let flags = u32::from_be_bytes([
                0,
                fragment[body_start + 1],
                fragment[body_start + 2],
                fragment[body_start + 3],
            ]);
            if flags & TfhdBox::FLAG_SAMPLE_DESCRIPTION_INDEX != 0 {
                let mut field_offset = body_start + 8;
                if flags & TfhdBox::FLAG_BASE_DATA_OFFSET != 0 {
                    field_offset += 8;
                }
                if field_offset + 4 > child_end {
                    return Err(Error::InvalidData(
                        "tfhd sample description index truncated",
                    ));
                }
                let current = u32::from_be_bytes(
                    fragment[field_offset..field_offset + 4].try_into().unwrap(),
                );
                if current != 1 {
                    fragment[field_offset..field_offset + 4].copy_from_slice(&1u32.to_be_bytes());
                    modified = true;
                }
            }
        }
        pos = child_end;
    }
    if !saw_tfhd {
        return Err(Error::BoxNotFound(BoxType::TfhdBox));
    }
    Ok(modified)
}

const SMALL_SAMPLE_COALESCE_MAX: usize = 8 * 1024;
const MAX_COALESCE_BYTES: usize = 256 * 1024;

fn collect_fragment_slices(
    header: &[u8],
    tracks: &[FragmentTrack],
    coalesce: &mut Vec<u8>,
    slices: &mut Vec<FragmentSlice>,
) {
    coalesce.clear();
    slices.clear();
    if !header.is_empty() {
        slices.push(FragmentSlice::Header);
    }
    for (track_idx, track) in tracks.iter().enumerate() {
        for (sample_idx, sample) in track.samples.iter().enumerate() {
            let len = sample.bytes.len();
            if len == 0 {
                continue;
            }
            if len <= SMALL_SAMPLE_COALESCE_MAX && coalesce.len() + len <= MAX_COALESCE_BYTES {
                let start = coalesce.len();
                coalesce.extend_from_slice(&sample.bytes);
                if let Some(FragmentSlice::Coalesced { len: run_len, .. }) = slices.last_mut() {
                    *run_len += len;
                } else {
                    slices.push(FragmentSlice::Coalesced { start, len });
                }
            } else {
                slices.push(FragmentSlice::Sample {
                    track: track_idx,
                    sample: sample_idx,
                });
            }
        }
    }
}

fn write_fragment_vectored<W: Write>(
    writer: &mut W,
    header: &[u8],
    tracks: &[FragmentTrack],
    coalesce: &mut Vec<u8>,
    slices: &mut Vec<FragmentSlice>,
) -> Result<()> {
    const MAX_IOV: usize = 128;
    collect_fragment_slices(header, tracks, coalesce, slices);
    let mut iov = [IoSlice::new(&[]); MAX_IOV];
    for chunk in slices.chunks(MAX_IOV) {
        for (slot, &slice) in iov.iter_mut().zip(chunk) {
            *slot = match slice {
                FragmentSlice::Header => IoSlice::new(header),
                FragmentSlice::Coalesced { start, len } => {
                    IoSlice::new(&coalesce[start..start + len])
                }
                FragmentSlice::Sample { track, sample } => {
                    IoSlice::new(&tracks[track].samples[sample].bytes)
                }
            };
        }
        write_all_vectored(writer, &mut iov[..chunk.len()])?;
    }
    Ok(())
}

fn write_all_vectored<W: Write>(
    writer: &mut W,
    mut bufs: &mut [IoSlice<'_>],
) -> std::io::Result<()> {
    while !bufs.is_empty() {
        let written = match writer.write_vectored(bufs) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write vectored MP4 fragment",
                ));
            }
            Ok(written) => written,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        IoSlice::advance_slices(&mut bufs, written);
    }
    Ok(())
}

fn initialization_metadata(movie_timescale: u32, tracks: &[FragmentTrack]) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(INITIALIZATION_METADATA_CAPACITY as usize);
    append_initialization_metadata(&mut output, movie_timescale, tracks)?;
    Ok(output)
}

fn append_initialization_metadata(
    output: &mut Vec<u8>,
    movie_timescale: u32,
    tracks: &[FragmentTrack],
) -> Result<()> {
    let mut moov = MoovBox::default();
    moov.mvhd.timescale = movie_timescale;
    moov.mvhd.next_track_id = u32::try_from(tracks.len())
        .ok()
        .and_then(|count| count.checked_add(1))
        .ok_or(Error::InvalidData("too many fragmented MP4 tracks"))?;
    let mut trexs = Vec::with_capacity(tracks.len());
    for track in tracks {
        let mut track_writer = Mp4TrackWriter::new_with_sample_descriptions(
            track.track_id,
            track.track_type,
            track.timescale,
            &track.language,
            &track.sample_descriptions,
        )?;
        let mut scratch = Cursor::new(Vec::new());
        moov.traks.push(track_writer.write_end(&mut scratch)?);
        trexs.push(TrexBox {
            track_id: track.track_id,
            default_sample_description_index: 1,
            ..TrexBox::default()
        });
    }
    moov.mvex = Some(MvexBox { mehd: None, trexs });
    let start_len = output.len();
    output.reserve(INITIALIZATION_METADATA_CAPACITY as usize);
    moov.write_box(output)?;
    let moov_len = (output.len() - start_len) as u64;
    let free_size = INITIALIZATION_METADATA_CAPACITY
        .checked_sub(moov_len)
        .filter(|size| *size >= HEADER_SIZE)
        .ok_or(Error::InvalidData(
            "fragmented MP4 initialization metadata capacity exceeded",
        ))?;
    BoxHeader::new(BoxType::FreeBox, free_size).write(output)?;
    output.resize(start_len + INITIALIZATION_METADATA_CAPACITY as usize, 0);
    Ok(())
}

fn write_initialization_metadata_bytes<W: Write + Seek>(
    writer: &mut W,
    moov_offset: u64,
    metadata: &[u8],
) -> Result<()> {
    writer.seek(SeekFrom::Start(moov_offset))?;
    writer.write_all(metadata)?;
    writer.flush()?;
    Ok(())
}

const fn media_config_track_type(config: &MediaConfig) -> TrackType {
    match config {
        MediaConfig::AvcConfig(_) | MediaConfig::HevcConfig(_) | MediaConfig::Vp9Config(_) => {
            TrackType::Video
        }
        MediaConfig::AacConfig(_) => TrackType::Audio,
        MediaConfig::TtxtConfig(_) => TrackType::Subtitle,
    }
}

fn sample_flags(track_type: TrackType, is_sync: bool) -> u32 {
    if track_type == TrackType::Video && !is_sync {
        NON_SYNC_SAMPLE_FLAGS
    } else {
        SYNC_SAMPLE_FLAGS
    }
}

fn default_sample_flags(track_type: TrackType) -> u32 {
    if track_type == TrackType::Video {
        NON_SYNC_SAMPLE_FLAGS
    } else {
        SYNC_SAMPLE_FLAGS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    struct FaultInjectingWriter {
        inner: Cursor<Vec<u8>>,
        bytes_until_failure: Option<usize>,
    }

    impl FaultInjectingWriter {
        fn new() -> Self {
            Self {
                inner: Cursor::new(Vec::new()),
                bytes_until_failure: None,
            }
        }

        fn fail_once_after(&mut self, bytes: usize) {
            self.bytes_until_failure = Some(bytes);
        }
    }

    impl Write for FaultInjectingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            let Some(remaining) = self.bytes_until_failure else {
                return self.inner.write(buffer);
            };
            if remaining == 0 {
                self.bytes_until_failure = None;
                return Err(io::Error::other("injected initialization rewrite failure"));
            }
            let written = self.inner.write(&buffer[..buffer.len().min(remaining)])?;
            self.bytes_until_failure = Some(remaining - written);
            Ok(written)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    impl Seek for FaultInjectingWriter {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.inner.seek(position)
        }
    }

    fn mp4_config() -> Mp4Config {
        Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
            timescale: 1_000,
        }
    }

    fn video_track() -> TrackConfig {
        TrackConfig {
            track_type: TrackType::Video,
            timescale: 1_000,
            language: "und".to_owned(),
            media_conf: MediaConfig::AvcConfig(AvcConfig {
                width: 320,
                height: 240,
                seq_param_set: Vec::new(),
                pic_param_set: Vec::new(),
            }),
        }
    }

    fn audio_track() -> TrackConfig {
        TrackConfig {
            track_type: TrackType::Audio,
            timescale: 48_000,
            language: "und".to_owned(),
            media_conf: MediaConfig::AacConfig(AacConfig {
                bitrate: 64_000,
                profile: AudioObjectType::AacLowComplexity,
                freq_index: SampleFreqIndex::Freq48000,
                chan_conf: ChannelConfig::Stereo,
            }),
        }
    }

    #[test]
    fn h265_initialization_exposes_decoder_configuration() {
        let track = TrackConfig {
            track_type: TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            media_conf: MediaConfig::HevcConfig(HevcConfig {
                width: 640,
                height: 360,
                vps: vec![0x40, 0x01, 0x0c],
                sps: vec![0x42, 0x01, 0x01],
                pps: vec![0x44, 0x01, 0xc0],
                decoder_config: Vec::new(),
            }),
        };
        let writer =
            FragmentedMp4Writer::write_start(Cursor::new(Vec::new()), &mp4_config(), &[track])
                .unwrap();
        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let reader = Mp4Reader::read_header(buffer, size).unwrap();
        let decoder = reader.tracks()[&1].video_decoder_config().unwrap().unwrap();
        assert_eq!(decoder.codec, "hev1.0.0.L0.00");
        assert_eq!((decoder.width, decoder.height), (640, 360));
        assert_eq!(decoder.nal_length_size, 4);
        assert!(!decoder.description.is_empty());
    }

    fn sample(start_time: u64, is_sync: bool, bytes: &'static [u8]) -> Mp4Sample {
        Mp4Sample {
            start_time,
            duration: 1_000,
            rendering_offset: 0,
            is_sync,
            bytes: Bytes::from_static(bytes),
        }
    }

    #[test]
    fn flat_writer_preserves_versioned_offsets_and_rejects_incompatible_samples_atomically() {
        for (offsets, version) in [
            ([0, 0, 0], None),
            ([0, 15, i64::from(u32::MAX)], Some(0)),
            ([0, 15, -20], Some(1)),
        ] {
            let mut buffer = Cursor::new(Vec::new());
            let mut writer = Mp4Writer::write_start(&mut buffer, &mp4_config()).unwrap();
            writer.add_track(&video_track()).unwrap();
            for (index, offset) in offsets.iter().enumerate() {
                let mut entry = sample(index as u64 * 1000, true, b"picture");
                entry.rendering_offset = *offset;
                writer.write_sample(1, &entry).unwrap();
            }
            let mut invalid = sample(3000, true, b"rejected");
            invalid.rendering_offset = match version {
                Some(0) => -1,
                Some(1) => i64::from(u32::MAX),
                _ => i64::MAX,
            };
            assert!(writer.write_sample(1, &invalid).is_err());
            writer.write_end().unwrap();
            drop(writer);
            let size = buffer.position();
            buffer.set_position(0);
            let mut reader = Mp4Reader::read_header(buffer, size).unwrap();
            let track = &reader.tracks()[&1];
            assert_eq!(track.sample_count(), 3);
            assert_eq!(
                track.trak.mdia.minf.stbl.ctts.as_ref().map(|b| b.version),
                version
            );
            for (index, offset) in offsets.into_iter().enumerate() {
                let ordinal = u32::try_from(index + 1).unwrap();
                let decode_time = index as u64 * 1000;
                let timing = reader.tracks()[&1].sample_timing(ordinal).unwrap().unwrap();
                assert_eq!(
                    (
                        timing.decode_time,
                        timing.duration,
                        timing.presentation_time
                    ),
                    (
                        decode_time,
                        1000,
                        i128::from(decode_time) + i128::from(offset)
                    )
                );
                let sample = reader.read_sample(1, ordinal).unwrap().unwrap();
                assert_eq!(
                    (sample.rendering_offset, sample.bytes.as_ref()),
                    (offset, b"picture".as_slice())
                );
            }
        }
    }

    #[test]
    fn fragmented_offset_version_resets_at_each_fragment() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        for (index, offset) in [i64::from(u32::MAX), -1].into_iter().enumerate() {
            let mut entry = sample(index as u64 * 1000, true, b"picture");
            entry.rendering_offset = offset;
            writer.write_sample(1, entry).unwrap();
            let mut incompatible = sample(index as u64 * 1000 + 10, false, b"rejected");
            incompatible.rendering_offset = if offset < 0 { i64::from(u32::MAX) } else { -1 };
            assert!(writer.write_sample(1, incompatible).is_err());
            writer.flush_fragment().unwrap();
        }
        let mut buffer = writer.into_writer();
        let size = buffer.position();
        buffer.set_position(0);
        let mut reader = Mp4Reader::read_header(buffer, size).unwrap();
        for (ordinal, offset) in [(1, i64::from(u32::MAX)), (2, -1)] {
            let entry = reader.read_sample(1, ordinal).unwrap().unwrap();
            assert_eq!(
                (entry.rendering_offset, entry.duration, entry.bytes.as_ref()),
                (offset, 1000, b"picture".as_slice())
            );
        }
    }

    #[test]
    fn empty_track_fragments_leave_timing_and_payload_indices_aligned() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        let mut starts = Vec::new();
        for start in [0, 1000] {
            writer
                .write_sample(1, sample(start, true, b"picture"))
                .unwrap();
            starts.push(writer.flush_fragment().unwrap().unwrap().range.offset as usize);
        }
        let mut bytes = writer.into_writer().into_inner();
        let reader = Mp4Reader::read_header(Cursor::new(&bytes), bytes.len() as u64).unwrap();
        let mut empty = reader.moofs[0].clone();
        empty.trafs[0].trun = None;
        empty.trafs[0].tfhd.flags |= 0x010000; // duration-is-empty
        let mut encoded = Vec::new();
        empty.write_box(&mut encoded).unwrap();
        for start in starts.into_iter().rev() {
            bytes.splice(start..start, encoded.iter().copied());
        }
        let mut reader = Mp4Reader::read_header(Cursor::new(&bytes), bytes.len() as u64).unwrap();
        assert_eq!(reader.sample_count(1).unwrap(), 2);
        for (ordinal, decode_time) in [(1, 0), (2, 1000)] {
            let timing = reader.tracks()[&1].sample_timing(ordinal).unwrap().unwrap();
            assert_eq!(timing.decode_time, decode_time);
            assert_eq!(
                reader
                    .read_sample(1, ordinal)
                    .unwrap()
                    .unwrap()
                    .bytes
                    .as_ref(),
                b"picture"
            );
        }
    }

    #[test]
    fn historical_sample_table_with_a_fragment_has_no_qualified_source_clock() {
        let mut flat =
            crate::Mp4Writer::write_start(Cursor::new(Vec::new()), &mp4_config()).unwrap();
        flat.add_track(&video_track()).unwrap();
        flat.write_sample(1, &sample(0, true, b"old sample"))
            .unwrap();
        flat.write_end().unwrap();
        let mut bytes = flat.into_writer().into_inner();

        let mut tail = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        tail.write_sample(1, sample(1_000, true, b"fragment"))
            .unwrap();
        let fragment = tail.write_end().unwrap().unwrap();
        let offset = usize::try_from(fragment.range.offset).unwrap();
        bytes.extend_from_slice(&tail.into_writer().into_inner()[offset..]);
        let size = bytes.len() as u64;
        let reader = Mp4Reader::read_header(Cursor::new(bytes), size).unwrap();
        assert_eq!(reader.tracks()[&1].trak.mdia.minf.stbl.stsz.sample_count, 1);
        assert_eq!(reader.tracks()[&1].trafs().len(), 1);
        assert_eq!(reader.source_rtp_time(1, 1).unwrap(), None);
        assert_eq!(reader.source_rtp_time(1, 2).unwrap(), None);
    }

    #[test]
    fn original_rtp_is_indexed_by_stored_track_ordinal_across_fragments() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track(), audio_track()],
        )
        .unwrap();
        let base = SourceRtpPacket {
            epoch_id: [3; 16],
            session_id: [7; 16],
            clock_rate: 90_000.try_into().unwrap(),
            timestamp: i64::from(u32::MAX) - 2,
        };
        let wrapped = SourceRtpPacket {
            timestamp: base.timestamp + 9,

            ..base
        };
        let earlier = SourceRtpPacket {
            timestamp: base.timestamp - 5,

            ..base
        };
        let reconnect = SourceRtpPacket {
            session_id: [8; 16],
            timestamp: -11,
            ..base
        };
        let audio = SourceRtpPacket {
            clock_rate: 48_000.try_into().unwrap(),
            timestamp: 345,
            ..base
        };
        for (i, timing) in [
            Some(base),
            Some(wrapped),
            Some(earlier),
            None,
            Some(reconnect),
        ]
        .into_iter()
        .enumerate()
        {
            let mut unit = sample(i as u64 * 1_000, i == 0, b"video");
            unit.rendering_offset = [-8, 1000, 0, -2000, 0][i];
            writer
                .write_sample_with_source_timing(1, 1, unit, timing)
                .unwrap();
        }
        writer
            .write_sample_with_source_timing(2, 1, sample(0, true, b"audio"), Some(audio))
            .unwrap();
        let first = writer.flush_fragment().unwrap().unwrap();
        writer
            .write_sample_with_source_timing(1, 1, sample(5_000, true, b"discard"), Some(base))
            .unwrap();
        writer.discard_pending_samples();
        let tail = SourceRtpPacket {
            timestamp: reconnect.timestamp + 3,

            ..reconnect
        };
        writer
            .write_sample_with_source_timing(1, 1, sample(5_000, true, b"continued"), Some(tail))
            .unwrap();
        writer
            .write_sample(1, sample(6_000, false, b"legacy"))
            .unwrap();
        writer.flush_fragment().unwrap().unwrap();
        let bytes = writer.into_writer().into_inner();
        let fragment =
            &bytes[first.range.offset as usize..(first.range.offset + first.range.size) as usize];
        // The old normalizer reserializes the standard moof and copies its entire tail unchanged.
        assert_eq!(
            normalize_fragment_sample_description_indices(fragment).unwrap(),
            fragment
        );
        let mut future = bytes.clone();
        for i in 0..future.len().saturating_sub(24) {
            if &future[i..i + 4] == b"uuid" && future[i + 4..i + 20] == source_rtp::USER_TYPE {
                future[i + 23] = 2;
            }
        }
        let mut old = Mp4Reader::read_header(Cursor::new(&future), future.len() as u64).unwrap();
        assert_eq!(old.source_rtp_time(1, 1).unwrap(), None);
        assert_eq!(
            old.read_sample(1, 1).unwrap().unwrap().bytes.as_ref(),
            b"video"
        );
        assert_eq!(
            normalize_fragment_sample_description_indices(
                &future
                    [first.range.offset as usize..(first.range.offset + first.range.size) as usize]
            )
            .unwrap(),
            &future[first.range.offset as usize..(first.range.offset + first.range.size) as usize]
        );
        let key = first.video_keyframe.unwrap();
        assert_eq!(
            &bytes[key.offset as usize..key.offset as usize + 5],
            b"video"
        );
        let mut reader = Mp4Reader::read_header(Cursor::new(&bytes), bytes.len() as u64).unwrap();
        // Two decode ordinals may have the same stored PTS and distinct source RTP timestamps.
        for (ordinal, pts) in [(1, -8), (2, 2000), (3, 2000), (4, 1000), (5, 4000)] {
            let timing = reader.tracks()[&1].sample_timing(ordinal).unwrap().unwrap();
            assert_eq!(timing.decode_time, u64::from(ordinal - 1) * 1000);
            assert_eq!(timing.presentation_time, pts);
        }
        let first_time = base.recorded(None, -8);
        assert_eq!(first_time.anchor.presentation_time, -8);
        let reconnect_time = reconnect.recorded(None, 4000);
        for (i, expected) in [
            None,
            Some(first_time),
            Some(wrapped.recorded(Some(first_time), 1000)),
            Some(earlier.recorded(Some(first_time), 2000)),
            None,
            Some(reconnect_time),
            Some(tail.recorded(Some(reconnect_time), 5000)),
            None,
            None,
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(reader.source_rtp_time(1, i as u32).unwrap(), expected);
        }
        assert_eq!(
            reader.source_rtp_time(2, 1).unwrap(),
            Some(audio.recorded(None, 0))
        );
        assert!(reader.source_rtp_time(99, 1).is_err());
        assert_eq!(
            reader.read_sample(1, 7).unwrap().unwrap().bytes.as_ref(),
            b"legacy"
        );
        let partial = first.range.offset + first.range.size;
        let recovered =
            Mp4Reader::read_header(Cursor::new(&bytes[..partial as usize]), partial).unwrap();
        assert_eq!(
            recovered.source_rtp_time(1, 5).unwrap(),
            Some(reconnect_time)
        );
        assert_eq!(recovered.source_rtp_time(1, 6).unwrap(), None);
    }

    #[test]
    fn source_clock_changes_survive_dropped_and_unpublished_access_units() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        let packet = SourceRtpPacket {
            session_id: [1; 16],
            epoch_id: [2; 16],
            clock_rate: 90_000.try_into().unwrap(),
            timestamp: 10,
        };
        writer
            .write_sample_with_source_timing(1, 1, sample(0, true, b"one"), Some(packet))
            .unwrap();
        let first = writer.flush_fragment().unwrap().unwrap();
        let new_track = SourceRtpPacket {
            epoch_id: [3; 16],
            timestamp: 100,
            ..packet
        };
        writer
            .write_sample_with_source_timing(1, 1, sample(1, true, b"unpublished"), Some(new_track))
            .unwrap();
        writer.discard_pending_samples();
        let retained = SourceRtpPacket {
            timestamp: 110,
            ..new_track
        };
        writer
            .write_sample_with_source_timing(1, 1, sample(2, true, b"two"), Some(retained))
            .unwrap();
        writer.flush_fragment().unwrap();
        let bytes = writer.into_writer().into_inner();
        let reader = Mp4Reader::read_header(Cursor::new(&bytes), bytes.len() as u64).unwrap();
        let second = reader.source_rtp_time(1, 2).unwrap().unwrap();
        assert!(second.discontinuity);
        assert_eq!(second.epoch_id, [3; 16]);
        assert_eq!(
            second.anchor,
            SourceRtpAnchor {
                timestamp: 110,
                presentation_time: 2
            }
        );
        // An empty track fragment still occupies the same index in all per-track caches.
        let mut empty = reader.moofs[0].clone();
        let traf = &mut empty.trafs[0];
        traf.trun = None;
        traf.source_timing = Default::default();
        let mut prefixed = bytes[..first.range.offset as usize].to_vec();
        empty.write_box(&mut prefixed).unwrap();
        BoxHeader::new(BoxType::MdatBox, HEADER_SIZE)
            .write(&mut prefixed)
            .unwrap();
        prefixed.extend_from_slice(&bytes[first.range.offset as usize..]);
        let indexed =
            Mp4Reader::read_header(Cursor::new(&prefixed), prefixed.len() as u64).unwrap();
        assert_eq!(
            indexed.source_rtp_time(1, 1).unwrap().unwrap().timestamp,
            10
        );
        assert_eq!(indexed.source_rtp_time(1, 2).unwrap().unwrap(), second);
    }

    #[test]
    fn fragment_sample_timing_and_bytes_match_across_index_boundaries() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        let mut time = 0;
        let mut expected = Vec::new();
        for ordinal in 1_u32..=260 {
            let duration = 23 + ordinal % 19;
            let bytes = ordinal.to_le_bytes().repeat(1 + (ordinal % 5) as usize);
            expected.push((time, duration, bytes.clone()));
            writer
                .write_sample(
                    1,
                    Mp4Sample {
                        start_time: time,
                        duration,
                        rendering_offset: 0,
                        is_sync: ordinal % 130 == 1,
                        bytes: bytes.into(),
                    },
                )
                .unwrap();
            time += u64::from(duration);
            if ordinal.is_multiple_of(130) {
                writer.flush_fragment().unwrap();
            }
        }
        let input = writer.into_writer().into_inner();
        let mut reader = Mp4Reader::read_header(Cursor::new(&input), input.len() as u64).unwrap();
        for (index, (time, duration, bytes)) in expected.iter().enumerate().rev() {
            let ordinal = 1 + index as u32;
            let timing = reader.tracks()[&1].sample_timing(ordinal).unwrap().unwrap();
            assert_eq!(
                (
                    timing.decode_time,
                    timing.presentation_time,
                    timing.duration
                ),
                (*time, i128::from(*time), *duration)
            );
            let sample = reader.read_sample(1, ordinal).unwrap().unwrap();
            assert_eq!(sample.bytes.as_ref(), bytes.as_slice());
        }
    }

    #[test]
    fn fragment_track_defaults_preserve_timing_and_byte_offsets_without_sample_entries() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        for index in 0_u32..130 {
            writer
                .write_sample(
                    1,
                    Mp4Sample {
                        start_time: u64::from(index) * 40,
                        duration: 40,
                        rendering_offset: 0,
                        is_sync: true,
                        bytes: Vec::from(index.to_le_bytes()).into(),
                    },
                )
                .unwrap();
        }
        writer.flush_fragment().unwrap();
        let input = writer.into_writer().into_inner();
        let reader = Mp4Reader::read_header(Cursor::new(&input), input.len() as u64).unwrap();
        for inherit in [false, true] {
            let mut moov = reader.moov.clone();
            let mut moof = reader.moofs[0].clone();
            let traf = &mut moof.trafs[0];
            let run = traf.trun.as_mut().unwrap();
            run.flags &= !(TrunBox::FLAG_SAMPLE_DURATION | TrunBox::FLAG_SAMPLE_SIZE);
            run.sample_durations.clear();
            run.sample_sizes.clear();
            if inherit {
                let trex = &mut moov.mvex.as_mut().unwrap().trexs[0];
                trex.default_sample_duration = 40;
                trex.default_sample_size = 4;
                traf.tfhd.flags &=
                    !(TfhdBox::FLAG_DEFAULT_SAMPLE_DURATION | TfhdBox::FLAG_DEFAULT_SAMPLE_SIZE);
                traf.tfhd.default_sample_duration = None;
                traf.tfhd.default_sample_size = None;
            }
            let payload_offset = i32::try_from(moof.get_size() + HEADER_SIZE).unwrap();
            moof.trafs[0].trun.as_mut().unwrap().data_offset = Some(payload_offset);
            let mut bytes = Vec::new();
            reader.ftyp.write_box(&mut bytes).unwrap();
            moov.write_box(&mut bytes).unwrap();
            moof.write_box(&mut bytes).unwrap();
            bytes.extend_from_slice(&(130_u32 * 4 + 8).to_be_bytes());
            bytes.extend_from_slice(b"mdat");
            for i in 0..130_u32 {
                bytes.extend_from_slice(&i.to_le_bytes());
            }
            let mut input =
                Mp4Reader::read_header(Cursor::new(&bytes), bytes.len() as u64).unwrap();
            for index in 0_u32..130 {
                let timing = input.tracks()[&1]
                    .sample_timing(index + 1)
                    .unwrap()
                    .unwrap();
                assert_eq!(timing.decode_time, u64::from(index) * 40);
                assert_eq!(timing.presentation_time, i128::from(index) * 40);
                assert_eq!(timing.duration, 40);
                assert_eq!(
                    input
                        .read_sample(1, index + 1)
                        .unwrap()
                        .unwrap()
                        .bytes
                        .as_ref(),
                    index.to_le_bytes()
                );
            }
        }
    }

    #[test]
    fn fragmented_writer_round_trips_samples_and_ranges() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        let initialization = writer.initialization();
        assert_eq!(initialization.offset, 0);
        assert!(initialization.size > 0);

        writer
            .write_sample(1, sample(0, true, b"keyframe-1"))
            .unwrap();
        writer
            .write_sample(1, sample(1_000, false, b"interframe"))
            .unwrap();
        let first = writer.flush_fragment().unwrap().unwrap();
        writer
            .write_sample(1, sample(2_000, true, b"keyframe-2"))
            .unwrap();
        let second = writer.write_end().unwrap().unwrap();
        assert_eq!(first.sequence_number, 1);
        assert_eq!(first.range.offset, initialization.size);
        assert_eq!(second.sequence_number, 2);
        assert_eq!(second.range.offset, first.range.offset + first.range.size);

        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        assert_eq!(second.range.offset + second.range.size, size);
        buffer.set_position(0);
        let mut reader = Mp4Reader::read_header(buffer, size).unwrap();
        assert!(reader.is_fragmented());
        assert_eq!(reader.moofs.len(), 2);
        assert_eq!(reader.sample_count(1).unwrap(), 3);

        let first_sample = reader.read_sample(1, 1).unwrap().unwrap();
        assert_eq!(first_sample.start_time, 0);
        assert_eq!(first_sample.bytes, Bytes::from_static(b"keyframe-1"));
        assert!(first_sample.is_sync);
        let second_sample = reader.read_sample(1, 2).unwrap().unwrap();
        assert_eq!(second_sample.start_time, 1_000);
        assert_eq!(second_sample.bytes, Bytes::from_static(b"interframe"));
        assert!(!second_sample.is_sync);
        let third_sample = reader.read_sample(1, 3).unwrap().unwrap();
        assert_eq!(third_sample.start_time, 2_000);
        assert_eq!(third_sample.bytes, Bytes::from_static(b"keyframe-2"));
        assert!(third_sample.is_sync);
    }

    #[test]
    fn video_fragment_rejects_non_sync_first_sample() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();

        let error = writer
            .write_sample(1, sample(0, false, b"interframe"))
            .unwrap_err();
        assert!(error.to_string().contains("must start with a sync sample"));
    }

    #[test]
    fn video_and_audio_tracks_have_independent_payload_offsets() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track(), audio_track()],
        )
        .unwrap();
        writer
            .write_sample(1, sample(0, true, b"video-payload"))
            .unwrap();
        writer
            .write_sample(
                2,
                Mp4Sample {
                    start_time: 0,
                    duration: 1_024,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: Bytes::from_static(b"audio-one"),
                },
            )
            .unwrap();
        writer
            .write_sample(
                2,
                Mp4Sample {
                    start_time: 1_024,
                    duration: 1_024,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: Bytes::from_static(b"audio-two"),
                },
            )
            .unwrap();
        writer.write_end().unwrap();

        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let mut reader = Mp4Reader::read_header(buffer, size).unwrap();
        assert_eq!(reader.tracks().len(), 2);
        let video_header = &reader.moofs[0].trafs[0].tfhd;
        assert_eq!(video_header.default_sample_duration, Some(1_000));
        assert_eq!(video_header.default_sample_size, Some(13));
        assert_eq!(
            video_header.default_sample_flags,
            Some(NON_SYNC_SAMPLE_FLAGS)
        );
        let audio_header = &reader.moofs[0].trafs[1].tfhd;
        assert_eq!(audio_header.default_sample_duration, Some(1_024));
        assert_eq!(audio_header.default_sample_size, Some(9));
        assert_eq!(audio_header.default_sample_flags, Some(SYNC_SAMPLE_FLAGS));
        assert_eq!(reader.sample_count(1).unwrap(), 1);
        assert_eq!(reader.sample_count(2).unwrap(), 2);
        assert_eq!(
            reader.read_sample(1, 1).unwrap().unwrap().bytes,
            Bytes::from_static(b"video-payload")
        );
        assert_eq!(
            reader.read_sample(2, 1).unwrap().unwrap().bytes,
            Bytes::from_static(b"audio-one")
        );
        assert_eq!(
            reader.read_sample(2, 2).unwrap().unwrap().bytes,
            Bytes::from_static(b"audio-two")
        );
    }

    #[test]
    fn boundary_timestamp_sets_trailing_sample_duration() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        writer
            .write_sample(1, sample(0, true, b"keyframe"))
            .unwrap();
        writer
            .write_sample(1, sample(1_000, false, b"interframe"))
            .unwrap();
        writer.flush_fragment_before_sample(1, 2_500).unwrap();

        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let mut reader = Mp4Reader::read_header(buffer, size).unwrap();
        assert_eq!(reader.read_sample(1, 1).unwrap().unwrap().duration, 1_000);
        assert_eq!(reader.read_sample(1, 2).unwrap().unwrap().duration, 1_500);
    }

    #[test]
    fn metadata_budget_bounds_serialized_track_tables_and_clock_events() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track(), audio_track()],
        )
        .unwrap();
        let mut other_video = video_track().media_conf;
        let MediaConfig::AvcConfig(avc) = &mut other_video else {
            unreachable!()
        };
        avc.width = 640;
        assert_eq!(writer.add_sample_description(1, other_video).unwrap(), 2);
        let mut serialized_metadata = writer.initialization().size;
        let mut serialized_boxes = 3;
        for description in 1..=2 {
            // At 513 samples each track needs two measured events. Signed composition offsets
            // and the second video description exercise the largest trun and tfhd variants.
            for ordinal in 0..513 {
                for track in 1..=2 {
                    let mut unit = sample(ordinal * 1_000, ordinal == 0, b"unit");
                    unit.rendering_offset = -1;
                    let packet = SourceRtpPacket {
                        session_id: [1; 16],
                        epoch_id: [track as u8; 16],
                        clock_rate: 90_000.try_into().unwrap(),
                        timestamp: ordinal as i64 * 1_000,
                    };
                    writer
                        .write_sample_with_source_timing(
                            track,
                            if track == 1 { description } else { 1 },
                            unit,
                            Some(packet),
                        )
                        .unwrap();
                }
            }
            let projected = writer.projected_end_before_payload(2, 0).unwrap();
            let last_payload = b"unmeasured";
            writer
                .write_sample(2, sample(513_000, false, last_payload))
                .unwrap();
            let estimate = writer.metadata_usage();
            let fragment = writer.flush_fragment().unwrap().unwrap();
            assert_eq!(
                fragment.range.offset + fragment.range.size,
                projected + last_payload.len() as u64
            );
            let start = fragment.range.offset as usize;
            let end = start + fragment.range.size as usize;
            let bytes = &writer.writer.get_ref()[start..end];
            let (metadata, boxes) = measured_fragment_boxes(bytes, estimate.pending_moof_bytes);
            serialized_metadata += metadata;
            serialized_boxes += boxes;
            assert_eq!(estimate.fragments, description);
            assert_eq!(estimate.boxes, serialized_boxes);
            assert!(estimate.bytes >= serialized_metadata);
            assert_eq!(writer.metadata_usage().bytes, serialized_metadata);
        }
    }

    fn measured_fragment_boxes(bytes: &[u8], moof_bound: u64) -> (u64, u64) {
        let mut metadata = 0;
        let mut boxes = 0;
        let mut at = 0;
        let mut events = 0;
        while at < bytes.len() {
            let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            assert!(size >= HEADER_SIZE as usize && size <= bytes.len() - at);
            match &bytes[at + 4..at + 8] {
                b"moof" => {
                    assert!(size as u64 <= moof_bound);
                    metadata += size as u64;
                }
                b"emsg" => {
                    events += 1;
                    metadata += size as u64;
                }
                b"mdat" => {
                    let sample_payload = 2 * 513 * 4 + b"unmeasured".len();
                    assert_eq!(size, HEADER_SIZE as usize + sample_payload);
                    metadata += (size - sample_payload) as u64;
                }
                other => panic!("unexpected fragment box {other:?}"),
            }
            at += size;
            boxes += 1;
        }
        assert_eq!(events, 4);
        (metadata, boxes)
    }

    #[test]
    fn fragmented_track_switches_descriptions_only_at_fragment_boundaries() {
        let low = MediaConfig::AvcConfig(AvcConfig {
            width: 640,
            height: 360,
            seq_param_set: vec![0x67, 0x42, 0xc0, 0x1f],
            pic_param_set: vec![0x68, 0xce, 0x3c, 0x80],
        });
        let high = MediaConfig::HevcConfig(HevcConfig {
            width: 3840,
            height: 2160,
            vps: vec![0x40, 0x01, 0x0c],
            sps: vec![0x42, 0x01, 0x01],
            pps: vec![0x44, 0x01, 0xc0],
            decoder_config: Vec::new(),
        });
        let track = FragmentedTrackConfig {
            track_type: TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            sample_descriptions: vec![low, high],
        };
        let mut writer = FragmentedMp4Writer::write_start_with_sample_descriptions(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[track],
        )
        .unwrap();

        writer
            .write_sample_with_description(1, 1, sample(0, true, b"sub-keyframe"))
            .unwrap();
        writer
            .write_sample_with_description(1, 1, sample(3_003, false, b"sub-delta"))
            .unwrap();
        writer.flush_fragment_before_sample(1, 7_507).unwrap();

        writer
            .write_sample_with_description(1, 2, sample(7_507, true, b"main-keyframe"))
            .unwrap();
        let error = writer
            .write_sample_with_description(1, 1, sample(11_107, true, b"invalid-switch"))
            .unwrap_err();
        assert!(error.to_string().contains("fragment boundary"));
        writer.flush_fragment_before_sample(1, 11_107).unwrap();

        writer
            .write_sample_with_description(1, 1, sample(11_107, true, b"sub-keyframe-2"))
            .unwrap();
        writer.write_end().unwrap();

        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let mut reader = Mp4Reader::read_header(buffer, size).unwrap();
        let track = &reader.tracks()[&1];
        assert_eq!(track.sample_description_count(), 2);
        assert_eq!(
            track
                .video_decoder_config_for_description(1)
                .unwrap()
                .unwrap()
                .width,
            640
        );
        assert_eq!(
            track
                .video_decoder_config_for_description(2)
                .unwrap()
                .unwrap()
                .width,
            3840
        );
        assert_eq!(track.sample_description_index(1).unwrap(), 1);
        assert_eq!(track.sample_description_index(2).unwrap(), 1);
        assert_eq!(track.sample_description_index(3).unwrap(), 2);
        assert_eq!(track.sample_description_index(4).unwrap(), 1);
        assert_eq!(
            reader
                .fragment_first_sample_locations(1)
                .unwrap()
                .iter()
                .map(|fragment| fragment.sample_description_index)
                .collect::<Vec<_>>(),
            vec![1, 2, 1]
        );
        assert_eq!(reader.read_sample(1, 1).unwrap().unwrap().duration, 3_003);
        assert_eq!(reader.read_sample(1, 2).unwrap().unwrap().duration, 4_504);
        assert_eq!(reader.read_sample(1, 3).unwrap().unwrap().duration, 3_600);
    }

    #[test]
    fn fragmented_reader_uses_trex_description_when_tfhd_omits_it() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        writer
            .write_sample(1, sample(0, true, b"keyframe"))
            .unwrap();
        writer.write_end().unwrap();

        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let reader = Mp4Reader::read_header(buffer, size).unwrap();
        assert_eq!(reader.tracks()[&1].sample_description_index(1).unwrap(), 1);
    }

    #[test]
    fn fragmented_writer_registers_a_new_codec_after_media_was_flushed() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        let initialization = writer.initialization();
        writer
            .write_sample(1, sample(0, true, b"h264-keyframe"))
            .unwrap();
        let first_fragment = writer.flush_fragment().unwrap().unwrap();
        assert_eq!(first_fragment.range.offset, initialization.size);

        let high = MediaConfig::HevcConfig(HevcConfig {
            width: 3840,
            height: 2160,
            vps: vec![0x40, 0x01, 0x0c],
            sps: vec![0x42, 0x01, 0x01],
            pps: vec![0x44, 0x01, 0xc0],
            decoder_config: Vec::new(),
        });
        let description_index = writer.add_sample_description(1, high.clone()).unwrap();
        assert_eq!(description_index, 2);
        assert_eq!(writer.add_sample_description(1, high).unwrap(), 2);
        assert_eq!(writer.initialization(), initialization);

        writer
            .write_sample_with_description(1, 2, sample(4_500, true, b"h265-keyframe"))
            .unwrap();
        let second_fragment = writer.write_end().unwrap().unwrap();
        assert_eq!(
            second_fragment.range.offset,
            first_fragment.range.offset + first_fragment.range.size
        );

        let mut buffer = writer.into_writer();
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let reader = Mp4Reader::read_header(buffer, size).unwrap();
        let track = &reader.tracks()[&1];
        assert_eq!(track.sample_description_count(), 2);
        assert_eq!(track.sample_description_index(1).unwrap(), 1);
        assert_eq!(track.sample_description_index(2).unwrap(), 2);
        assert_eq!(
            track.media_type_for_description(1).unwrap(),
            MediaType::H264
        );
        assert_eq!(
            track.media_type_for_description(2).unwrap(),
            MediaType::H265
        );
        assert_eq!(track.dimensions_for_description(1).unwrap(), (320, 240));
        assert_eq!(track.dimensions_for_description(2).unwrap(), (3840, 2160));
    }

    #[test]
    fn initialization_capacity_failure_leaves_the_writer_usable() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        let mut successful_descriptions = 1usize;
        let capacity_error = (1u8..=u8::MAX).find_map(|value| {
            let mut sequence_parameter_set = vec![0x67, 0x42, value, 0x1f];
            sequence_parameter_set.resize(512, value);
            let description = MediaConfig::AvcConfig(AvcConfig {
                width: 320 + u16::from(value),
                height: 240,
                seq_param_set: sequence_parameter_set,
                pic_param_set: vec![0x68, value, 0x3c, 0x80],
            });
            match writer.add_sample_description(1, description) {
                Ok(_) => {
                    successful_descriptions += 1;
                    None
                }
                Err(error) => Some(error),
            }
        });
        assert!(matches!(
            capacity_error,
            Some(Error::InvalidData(
                "fragmented MP4 initialization metadata capacity exceeded"
            ))
        ));

        writer
            .write_sample(1, sample(0, true, b"keyframe-after-capacity-error"))
            .unwrap();
        writer.write_end().unwrap();
        let initialization = writer.initialization();
        let mut buffer = writer.into_writer();
        let initialization_bytes = &buffer.get_ref()[initialization.offset as usize
            ..(initialization.offset + initialization.size) as usize];
        let free_type = initialization_bytes
            .windows(4)
            .rposition(|window| window == b"free")
            .unwrap();
        let free_start = free_type - 4;
        let free_size = u32::from_be_bytes(
            initialization_bytes[free_start..free_start + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        assert!(
            initialization_bytes[free_start + HEADER_SIZE as usize..free_start + free_size]
                .iter()
                .all(|byte| *byte == 0)
        );
        let size = buffer.get_ref().len() as u64;
        buffer.set_position(0);
        let reader = Mp4Reader::read_header(buffer, size).unwrap();
        assert_eq!(
            reader.tracks()[&1].sample_description_count(),
            successful_descriptions
        );
        assert_eq!(reader.sample_count(1).unwrap(), 1);
    }

    #[test]
    fn rewrite_io_failure_poisons_the_writer() {
        let mut writer = FragmentedMp4Writer::write_start(
            FaultInjectingWriter::new(),
            &mp4_config(),
            &[video_track()],
        )
        .unwrap();
        writer
            .write_sample(1, sample(0, true, b"first-keyframe"))
            .unwrap();
        writer.flush_fragment().unwrap();
        writer.writer.fail_once_after(128);

        let error = writer
            .add_sample_description(
                1,
                MediaConfig::HevcConfig(HevcConfig {
                    width: 1920,
                    height: 1080,
                    vps: vec![0x40, 0x01, 0x0c],
                    sps: vec![0x42, 0x01, 0x01],
                    pps: vec![0x44, 0x01, 0xc0],
                    decoder_config: Vec::new(),
                }),
            )
            .unwrap_err();
        assert!(matches!(error, Error::IoError(_)));
        assert!(matches!(
            writer.write_sample(1, sample(1_000, true, b"must-not-write")),
            Err(Error::InvalidData("fragmented MP4 writer is poisoned"))
        ));
        assert!(matches!(
            writer.write_end(),
            Err(Error::InvalidData("fragmented MP4 writer is poisoned"))
        ));
    }

    #[test]
    fn reader_rejects_out_of_range_fragment_description_index() {
        let track = FragmentedTrackConfig {
            track_type: TrackType::Video,
            timescale: 1_000,
            language: "und".to_owned(),
            sample_descriptions: vec![
                video_track().media_conf,
                MediaConfig::AvcConfig(AvcConfig {
                    width: 640,
                    height: 360,
                    seq_param_set: vec![0x67, 0x42, 0, 0x1f],
                    pic_param_set: vec![0x68, 0xce, 0x3c, 0x80],
                }),
            ],
        };
        let mut writer = FragmentedMp4Writer::write_start_with_sample_descriptions(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[track],
        )
        .unwrap();
        writer
            .write_sample_with_description(1, 2, sample(0, true, b"keyframe"))
            .unwrap();
        writer.write_end().unwrap();
        let valid = writer.into_writer().into_inner();
        let tfhd_type = valid
            .windows(4)
            .position(|window| window == b"tfhd")
            .unwrap();
        for invalid_index in [0u32, 99] {
            let mut bytes = valid.clone();
            bytes[tfhd_type + 12..tfhd_type + 16].copy_from_slice(&invalid_index.to_be_bytes());
            let reader =
                Mp4Reader::read_header(Cursor::new(bytes.clone()), bytes.len() as u64).unwrap();
            assert!(matches!(
                reader.tracks()[&1].sample_description_index(1),
                Err(Error::InvalidData(
                    "sample description index is out of range"
                ))
            ));
        }
    }

    #[test]
    fn normalizes_fragment_description_indices_without_moving_payload() {
        let track = FragmentedTrackConfig {
            track_type: TrackType::Video,
            timescale: 1_000,
            language: "und".to_owned(),
            sample_descriptions: vec![
                video_track().media_conf,
                MediaConfig::AvcConfig(AvcConfig {
                    width: 640,
                    height: 360,
                    seq_param_set: vec![0x67, 0x42, 0, 0x1f],
                    pic_param_set: vec![0x68, 0xce, 0x3c, 0x80],
                }),
            ],
        };
        let mut writer = FragmentedMp4Writer::write_start_with_sample_descriptions(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[track],
        )
        .unwrap();
        writer
            .write_sample_with_description(1, 2, sample(0, true, b"period-keyframe"))
            .unwrap();
        let fragment = writer.write_end().unwrap().unwrap();
        let bytes = writer.into_writer().into_inner();
        let original = &bytes[fragment.range.offset as usize
            ..(fragment.range.offset + fragment.range.size) as usize];
        let normalized = normalize_fragment_sample_description_indices(original).unwrap();
        assert_eq!(normalized.len(), original.len());

        let mut in_place = original.to_vec();
        assert!(normalize_fragment_sample_description_indices_in_place(&mut in_place).unwrap());
        assert_eq!(in_place, normalized);
        assert!(!normalize_fragment_sample_description_indices_in_place(&mut in_place).unwrap());

        let mut reader = Cursor::new(normalized.as_slice());
        let header = BoxHeader::read(&mut reader).unwrap();
        let moof = MoofBox::read_box(&mut reader, header.size).unwrap();
        assert_eq!(moof.trafs[0].tfhd.sample_description_index, Some(1));
        assert_eq!(
            &normalized[header.size as usize..],
            &original[header.size as usize..]
        );
    }

    #[test]
    fn reused_scratch_trafs_support_alternating_track_counts() {
        let mut writer = FragmentedMp4Writer::write_start(
            Cursor::new(Vec::new()),
            &mp4_config(),
            &[video_track(), audio_track()],
        )
        .unwrap();
        // Fragment 1: video + audio.
        writer.write_sample(1, sample(0, true, b"v-key-1")).unwrap();
        writer.write_sample(2, sample(0, true, b"a-1")).unwrap();
        assert!(writer.flush_fragment().unwrap().is_some());
        // Fragment 2: video only (one spare traf stashed).
        writer
            .write_sample(1, sample(1_000, true, b"v-key-2"))
            .unwrap();
        assert!(writer.flush_fragment().unwrap().is_some());
        // Fragment 3: video + audio (spare traf reclaimed).
        writer
            .write_sample(1, sample(2_000, true, b"v-key-3"))
            .unwrap();
        writer.write_sample(2, sample(2_000, true, b"a-3")).unwrap();
        assert!(writer.flush_fragment().unwrap().is_some());

        let bytes = writer.into_writer().into_inner();
        let reader =
            Mp4Reader::read_header(Cursor::new(bytes.clone()), bytes.len() as u64).unwrap();
        assert_eq!(reader.tracks()[&1].sample_count(), 3);
        assert_eq!(reader.tracks()[&2].sample_count(), 2);
    }
}
