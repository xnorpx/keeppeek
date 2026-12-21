use crate::{
    meta::MetaBox,
    mp4box::{moof::MoofSlab, tfhd::TfhdBox},
    *,
};
use bytes::BytesMut;
use std::{
    collections::HashMap,
    io::{BufRead, Read, Seek, SeekFrom},
    sync::Arc,
    time::Duration,
};

/// Minimum allocation for a sample arena block. Payload views share one block.
const SAMPLE_ARENA_BLOCK_BYTES: usize = 1024 * 1024;
/// Forward skips up to this size consume via `read` so `BufReader` stays valid across small boxes.
const SMALL_SKIP_READ_BYTES: u64 = 8 * 1024;
const SKIP_SCRATCH_BYTES: usize = 4 * 1024;
/// Stack buffer for parsing typical top-level metadata boxes without heap allocation.
const STACK_BOX_BUFFER_BYTES: usize = 4 * 1024;
/// Upper bound for buffering one top-level metadata box before streaming directly.
const MAX_BUFFERED_BOX_BYTES: u64 = 256 * 1024;

/// Tracks stream position in memory so box parsers avoid `lseek` and `BufReader` invalidation.
struct PositionReader<R> {
    inner: R,
    pos: u64,
}

impl<R> PositionReader<R> {
    const fn new(inner: R, pos: u64) -> Self {
        Self { inner, pos }
    }

    fn into_inner(self) -> (R, u64) {
        (self.inner, self.pos)
    }
}

impl<R: Read> Read for PositionReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> PositionReader<R> {
    fn seek_direct(&mut self, target: u64) -> std::io::Result<u64> {
        if target == self.pos {
            return Ok(self.pos);
        }
        let next = if let Ok(delta) = i64::try_from(i128::from(target) - i128::from(self.pos)) {
            self.inner.seek(SeekFrom::Current(delta))?
        } else {
            self.inner.seek(SeekFrom::Start(target))?
        };
        self.pos = next;
        Ok(next)
    }
}

/// Discards up to `remaining` bytes via `read`, falling back to `seek` at EOF
/// so header-only slices preserve `Seek` semantics past an omitted payload.
fn discard_or_seek_forward<R: Read + Seek>(
    reader: &mut R,
    pos: &mut u64,
    mut remaining: usize,
) -> std::io::Result<u64> {
    let target = (*pos)
        .checked_add(remaining as u64)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek overflow"))?;
    let mut scratch = [0u8; SKIP_SCRATCH_BYTES];
    while remaining > 0 {
        let take = remaining.min(scratch.len());
        match reader.read(&mut scratch[..take]) {
            Ok(0) => {
                let next = reader.seek(SeekFrom::Start(target))?;
                *pos = next;
                return Ok(next);
            }
            Ok(n) => {
                *pos += n as u64;
                remaining -= n;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(target)
}

impl<R: Read + Seek> Seek for PositionReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match pos {
            SeekFrom::Current(0) => Ok(self.pos),
            SeekFrom::Start(target) if target == self.pos => Ok(self.pos),
            SeekFrom::Current(delta) if delta > 0 && (delta as u64) <= SMALL_SKIP_READ_BYTES => {
                discard_or_seek_forward(&mut self.inner, &mut self.pos, delta as usize)
            }
            SeekFrom::Start(target)
                if target > self.pos && target - self.pos <= SMALL_SKIP_READ_BYTES =>
            {
                let delta = (target - self.pos) as usize;
                discard_or_seek_forward(&mut self.inner, &mut self.pos, delta)
            }
            SeekFrom::Start(target) => self.seek_direct(target),
            other => {
                let next = self.inner.seek(other)?;
                self.pos = next;
                Ok(next)
            }
        }
    }
}

/// In-memory cursor over one box payload positioned right after its 8-byte header.
struct SliceBoxReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceBoxReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
}

impl Read for SliceBoxReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let available = &self.data[self.pos..];
        let count = buf.len().min(available.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.pos += count;
        Ok(count)
    }
}

impl Seek for SliceBoxReader<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let current = HEADER_SIZE + self.pos as u64;
        let end = HEADER_SIZE + self.data.len() as u64;
        let next = match pos {
            SeekFrom::Start(target) => i128::from(target),
            SeekFrom::Current(delta) => i128::from(current) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(end) + i128::from(delta),
        };
        if next < i128::from(HEADER_SIZE) || next > i128::from(end) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "box slice seek out of range",
            ));
        }
        let next = next as u64;
        self.pos = (next - HEADER_SIZE) as usize;
        Ok(next)
    }
}

fn parse_top_level_box<R: Read + Seek, S, T>(
    reader: &mut PositionReader<R>,
    size: u64,
    heap_buf: &mut Vec<u8>,
    state: S,
    parse_slice: impl FnOnce(&mut SliceBoxReader<'_>, S) -> Result<T>,
    parse_stream: impl FnOnce(&mut PositionReader<R>, S) -> Result<T>,
) -> Result<T> {
    let payload_len = size
        .checked_sub(HEADER_SIZE)
        .ok_or(Error::InvalidData("box size is smaller than its header"))?;
    if payload_len > MAX_BUFFERED_BOX_BYTES {
        return parse_stream(reader, state);
    }
    let payload_len = payload_len as usize;
    if payload_len <= STACK_BOX_BUFFER_BYTES {
        let mut stack_buf = [0u8; STACK_BOX_BUFFER_BYTES];
        let slice = &mut stack_buf[..payload_len];
        reader.read_exact(slice)?;
        let mut cursor = SliceBoxReader::new(slice);
        return parse_slice(&mut cursor, state);
    }
    heap_buf.resize(payload_len, 0);
    reader.read_exact(heap_buf)?;
    let mut cursor = SliceBoxReader::new(heap_buf);
    parse_slice(&mut cursor, state)
}

fn read_top_level_box_header<R: Read + Seek>(reader: &mut R, end: u64) -> Result<BoxHeader> {
    let start = reader.stream_position()?;
    let remaining = end
        .checked_sub(start)
        .ok_or(Error::InvalidData("reader is past the logical file end"))?;
    BoxHeader::read_bounded(reader, remaining)
}

fn index_fragmented_tracks(
    moov: &MoovBox,
    moofs: &[MoofBox],
    moof_offsets: Vec<u64>,
    tracks: &mut HashMap<u32, Mp4Track>,
) -> Result<()> {
    // Pre-count exact traf occurrences per track so adversarial files with many
    // tracks and moofs cannot trigger O(tracks * moofs) over-reservation.
    let mut traf_counts: HashMap<u32, usize> = HashMap::with_capacity(tracks.len());
    for moof in moofs {
        for traf in moof.trafs.iter() {
            let track_id = traf.tfhd.track_id;
            if !tracks.contains_key(&track_id) {
                return Err(Error::TrakNotFound(track_id));
            }
            *traf_counts.entry(track_id).or_default() += 1;
        }
    }
    for (track_id, count) in traf_counts {
        tracks
            .get_mut(&track_id)
            .expect("validated track id")
            .reserve_fragments(count);
    }

    for (moof_index, (moof, moof_offset)) in moofs.iter().zip(moof_offsets).enumerate() {
        for (traf_index, traf) in moof.trafs.iter().enumerate() {
            let track_id = traf.tfhd.track_id;
            let track = tracks.get_mut(&track_id).expect("validated track id");
            let sample_count = traf.trun.as_ref().map_or(0, |t| t.sample_count);
            let previous = track.traf_sample_counts.last().copied().unwrap_or(0);
            let cumulative = previous
                .checked_add(sample_count)
                .ok_or(Error::InvalidData("cumulative trun sample_count overflow"))?;
            track.traf_sample_counts.push(cumulative);
            let base_offset = traf.tfhd.base_data_offset.unwrap_or({
                if traf.tfhd.flags & TfhdBox::FLAG_DEFAULT_BASE_IS_MOOF != 0 {
                    moof_offset
                } else {
                    0
                }
            });
            track.traf_base_offsets.push(base_offset);
            track.push_traf(moof_index, traf_index)?;
        }
    }

    if let Some(mvex) = &moov.mvex {
        for track in tracks.values_mut() {
            if let Some(trex) = mvex.trexs.iter().find(|t| t.track_id == track.track_id()) {
                track.default_sample_duration = trex.default_sample_duration;
                track.default_sample_size = trex.default_sample_size;
                track.default_sample_flags = trex.default_sample_flags;
                track.default_sample_description_index = trex.default_sample_description_index;
            }
        }
    }

    for track in tracks.values_mut() {
        track.precompute_fragmented_caches()?;
    }
    Ok(())
}

/// Copies exactly `len` bytes from `reader` into `arena` without zero-filling spare capacity.
fn read_exact_into_arena<R: BufRead>(
    reader: &mut R,
    arena: &mut BytesMut,
    len: usize,
) -> std::io::Result<Bytes> {
    arena.clear();
    if arena.capacity() < len {
        arena.reserve(len.max(SAMPLE_ARENA_BLOCK_BYTES));
    }
    let mut remaining = len;
    while remaining > 0 {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                arena.clear();
                return Err(error);
            }
        };
        if chunk.is_empty() {
            arena.clear();
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "failed to fill whole buffer",
            ));
        }
        let take = chunk.len().min(remaining);
        arena.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        remaining -= take;
    }
    assert_eq!(
        arena.len(),
        len,
        "arena sample length mismatch: got {}, expected {len}",
        arena.len()
    );
    Ok(arena.split().freeze())
}

#[derive(Debug)]
pub struct Mp4Reader<R> {
    reader: R,
    pub ftyp: FtypBox,
    pub moov: MoovBox,
    pub moofs: Arc<[MoofBox]>,
    pub emsgs: Vec<EmsgBox>,

    tracks: HashMap<u32, Mp4Track>,
    size: u64,
    stream_end: u64,
    reader_pos: Option<u64>,
}

struct TopLevelBoxes {
    ftyp: Option<FtypBox>,
    moov: Option<MoovBox>,
    moof_slab: MoofSlab,
    emsgs: Vec<EmsgBox>,
    end_pos: u64,
}

fn parse_standard_top_level_box<R: Read + Seek, T>(
    reader: &mut PositionReader<R>,
    size: u64,
    heap_buf: &mut Vec<u8>,
) -> Result<T>
where
    T: for<'a, 'b> ReadBox<&'a mut SliceBoxReader<'b>> + for<'a> ReadBox<&'a mut PositionReader<R>>,
{
    parse_top_level_box(
        reader,
        size,
        heap_buf,
        (),
        |buf, ()| T::read_box(buf, size),
        |stream, ()| T::read_box(stream, size),
    )
}

fn scan_top_level_boxes<R: Read + Seek>(
    reader: &mut PositionReader<R>,
    start: u64,
    size: u64,
) -> Result<TopLevelBoxes> {
    let mut parsed = TopLevelBoxes {
        ftyp: None,
        moov: None,
        moof_slab: MoofSlab::default(),
        emsgs: Vec::new(),
        end_pos: start,
    };
    let mut have_open_fragment = false;
    let mut box_scratch = Vec::new();
    while parsed.end_pos < size {
        let BoxHeader { name, size: s } = read_top_level_box_header(reader, size)?;
        if s == 0 {
            break;
        }
        let box_end = box_start(reader)?
            .checked_add(s)
            .ok_or(Error::InvalidData("top-level box size overflow"))?;
        if box_end > size {
            return Err(Error::InvalidData(
                "file contains a box with a larger size than it",
            ));
        }
        match name {
            BoxType::FtypBox => {
                parsed.ftyp = Some(parse_standard_top_level_box(reader, s, &mut box_scratch)?);
            }
            BoxType::FreeBox => skip_box(reader, s)?,
            BoxType::MdatBox => {
                have_open_fragment = false;
                // Seek directly so bounded metadata readers never charge mdat bytes against their budget.
                reader.seek_direct(box_end)?;
            }
            BoxType::MoovBox => {
                parsed.moov = Some(parse_standard_top_level_box(reader, s, &mut box_scratch)?);
            }
            BoxType::MoofBox => {
                let offset = parsed.end_pos;
                parse_top_level_box(
                    reader,
                    s,
                    &mut box_scratch,
                    &mut parsed.moof_slab,
                    |buf, slab| MoofBox::read_box_into_slab(buf, s, offset, slab),
                    |stream, slab| MoofBox::read_box_into_slab(stream, s, offset, slab),
                )?;
                have_open_fragment = true;
            }
            BoxType::EmsgBox => {
                let emsg = parse_standard_top_level_box(reader, s, &mut box_scratch)?;
                attach_or_push_emsg(&mut parsed, have_open_fragment, emsg)?;
            }
            _ => skip_box(reader, s)?,
        }
        parsed.end_pos = reader.pos;
    }
    Ok(parsed)
}

fn attach_or_push_emsg(
    parsed: &mut TopLevelBoxes,
    have_open_fragment: bool,
    emsg: EmsgBox,
) -> Result<()> {
    if emsg.scheme_id_uri != source_rtp::SCHEME {
        parsed.emsgs.push(emsg);
        return Ok(());
    }
    if !have_open_fragment {
        return Err(Error::InvalidData("source RTP event is outside a fragment"));
    }
    let (seq, trafs) = parsed
        .moof_slab
        .last_moof_mut()
        .expect("open fragment requires a preceding moof");
    source_rtp::SourceTiming::attach_to_trafs(seq, trafs, &emsg)
}

impl<R: Read + Seek> Mp4Reader<R> {
    pub fn read_header(mut reader: R, size: u64) -> Result<Self> {
        let start = reader.stream_position()?;
        let mut reader = PositionReader::new(reader, start);
        let parsed = scan_top_level_boxes(&mut reader, start, size)?;

        let ftyp = parsed.ftyp.ok_or(Error::BoxNotFound(BoxType::FtypBox))?;
        let moov = parsed.moov.ok_or(Error::BoxNotFound(BoxType::MoovBox))?;
        if moov.traks.iter().any(|trak| trak.tkhd.track_id == 0) {
            return Err(Error::InvalidData("illegal track id 0"));
        }

        let (reader, reader_pos) = reader.into_inner();
        let stream_end = size.max(reader_pos);
        let size = parsed.end_pos - start;
        let (moofs, moof_offsets) = parsed.moof_slab.into_moofs_and_offsets();
        let mut tracks: HashMap<u32, Mp4Track> = moov
            .traks
            .iter()
            .map(|trak| (trak.tkhd.track_id, Mp4Track::new(trak, Arc::clone(&moofs))))
            .collect();

        if !moofs.is_empty() {
            index_fragmented_tracks(&moov, &moofs, moof_offsets, &mut tracks)?;
        }

        Ok(Self {
            reader,
            ftyp,
            moov,
            moofs,
            emsgs: parsed.emsgs,
            size,
            stream_end,
            reader_pos: Some(reader_pos),
            tracks,
        })
    }

    pub const fn size(&self) -> u64 {
        self.size
    }

    pub const fn major_brand(&self) -> &FourCC {
        &self.ftyp.major_brand
    }

    pub const fn minor_version(&self) -> u32 {
        self.ftyp.minor_version
    }

    pub fn compatible_brands(&self) -> &[FourCC] {
        &self.ftyp.compatible_brands
    }

    pub fn duration(&self) -> Duration {
        let timescale = u64::from(self.moov.mvhd.timescale);
        if self.moov.mvhd.duration > 0 && timescale > 0 {
            let seconds = self.moov.mvhd.duration / timescale;
            let remainder = self.moov.mvhd.duration % timescale;
            let milliseconds = remainder * 1_000 / timescale;
            return Duration::from_secs(seconds) + Duration::from_millis(milliseconds);
        }
        self.tracks
            .values()
            .map(Mp4Track::duration)
            .max()
            .unwrap_or(Duration::ZERO)
    }

    pub const fn timescale(&self) -> u32 {
        self.moov.mvhd.timescale
    }

    pub fn is_fragmented(&self) -> bool {
        !self.moofs.is_empty()
    }

    pub const fn tracks(&self) -> &HashMap<u32, Mp4Track> {
        &self.tracks
    }

    pub fn sample_count(&self, track_id: u32) -> Result<u32> {
        self.tracks
            .get(&track_id)
            .map_or(Err(Error::TrakNotFound(track_id)), |track| {
                Ok(track.sample_count())
            })
    }

    pub fn sample_location(
        &self,
        track_id: u32,
        sample_id: u32,
    ) -> Result<Option<Mp4SampleLocation>> {
        self.tracks
            .get(&track_id)
            .map_or(Err(Error::TrakNotFound(track_id)), |track| {
                track.sample_location(sample_id)
            })
    }

    /// Returns the first sample location for each fragment containing the selected track.
    pub fn fragment_first_sample_locations(
        &self,
        track_id: u32,
    ) -> Result<Vec<Mp4FragmentSampleLocation>> {
        let track = self
            .tracks
            .get(&track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        let mut sample_id = 1u32;
        let mut locations = Vec::new();
        for moof in self.moofs.iter() {
            let Some(traf) = moof
                .trafs
                .iter()
                .find(|traf| traf.tfhd.track_id == track_id)
            else {
                continue;
            };
            let sample_count = traf.trun.as_ref().map_or(0, |trun| trun.sample_count);
            if sample_count == 0 {
                continue;
            }
            let location = track
                .sample_location(sample_id)?
                .ok_or(Error::EntryInTrunNotFound(
                    track_id,
                    BoxType::TrunBox,
                    sample_id,
                ))?;
            locations.push(Mp4FragmentSampleLocation {
                sequence_number: moof.mfhd.sequence_number,
                sample_id,
                sample_description_index: track.sample_description_index(sample_id)?,
                location,
                is_sync: track.is_sync_sample(sample_id),
            });
            sample_id = sample_id
                .checked_add(sample_count)
                .ok_or(Error::InvalidData("fragment sample ID overflow"))?;
        }
        Ok(locations)
    }

    /// Looks up measured source packet timing for a one-based sample ordinal.
    /// Historical recordings, unsupported timing versions, and unmeasured samples return None.
    pub fn source_rtp_time(&self, track_id: u32, sample_id: u32) -> Result<Option<SourceRtpTime>> {
        let track = self
            .tracks
            .get(&track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        if track.is_fragmented() && track.trak.mdia.minf.stbl.stsz.sample_count != 0 {
            // This optional lookup cannot assign one global ordinal to a mixed layout.
            return Ok(None);
        }
        Ok(track.source_rtp_time(sample_id))
    }

    pub fn sample_offset(&self, track_id: u32, sample_id: u32) -> Result<u64> {
        self.tracks
            .get(&track_id)
            .map_or(Err(Error::TrakNotFound(track_id)), |track| {
                track.sample_offset(sample_id)
            })
    }

    pub fn read_sample(&mut self, track_id: u32, sample_id: u32) -> Result<Option<Mp4Sample>> {
        self.read_sample_with(track_id, sample_id, |reader, len| {
            let mut buffer = vec![0u8; len];
            reader.read_exact(&mut buffer)?;
            Ok(Bytes::from(buffer))
        })
    }

    fn read_sample_with(
        &mut self,
        track_id: u32,
        sample_id: u32,
        read_payload: impl FnOnce(&mut R, usize) -> std::io::Result<Bytes>,
    ) -> Result<Option<Mp4Sample>> {
        let track = self
            .tracks
            .get(&track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        track.read_sample_at(
            &mut self.reader,
            self.stream_end,
            &mut self.reader_pos,
            sample_id,
            read_payload,
        )
    }
}

impl<R: BufRead + Seek> Mp4Reader<R> {
    /// Reads one sample payload into `arena` and returns a frozen view of it.
    ///
    /// Discards bytes already in `arena`. Reuse one arena for many samples so payloads share
    /// 1 MiB blocks without per-sample allocations or zero-filling spare capacity. A block is
    /// reused in place after the caller drops every sample pointing into it.
    pub fn read_sample_into(
        &mut self,
        track_id: u32,
        sample_id: u32,
        arena: &mut BytesMut,
    ) -> Result<Option<Mp4Sample>> {
        let track = self
            .tracks
            .get(&track_id)
            .ok_or(Error::TrakNotFound(track_id))?;
        track.read_sample_at_buffered(
            &mut self.reader,
            self.stream_end,
            &mut self.reader_pos,
            sample_id,
            |reader, len| read_exact_into_arena(reader, arena, len),
        )
    }
}

impl<R> Mp4Reader<R> {
    pub fn metadata(&self) -> impl Metadata<'_> {
        self.moov.udta.as_ref().and_then(|udta| {
            udta.meta.as_ref().and_then(|meta| match meta {
                MetaBox::Mdir { ilst } => ilst.as_ref(),
                _ => None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4box::mvhd::MvhdBox;
    use std::io::Cursor;

    fn reader_with_movie_duration(duration: u64, timescale: u32) -> Mp4Reader<Cursor<Vec<u8>>> {
        let mut bytes = Vec::new();
        FtypBox::default().write_box(&mut bytes).unwrap();
        MoovBox {
            mvhd: MvhdBox {
                version: u8::from(duration > u64::from(u32::MAX)),
                duration,
                timescale,
                ..MvhdBox::default()
            },
            ..MoovBox::default()
        }
        .write_box(&mut bytes)
        .unwrap();
        let size = bytes.len() as u64;
        Mp4Reader::read_header(Cursor::new(bytes), size).unwrap()
    }

    #[test]
    fn rejects_box_that_extends_past_file_end() {
        let mut bytes = Vec::new();
        FtypBox::default().write_box(&mut bytes).unwrap();
        MoovBox::default().write_box(&mut bytes).unwrap();
        let file_size = bytes.len() as u64 + HEADER_SIZE;
        BoxHeader::new(BoxType::FreeBox, file_size)
            .write(&mut bytes)
            .unwrap();

        let result = Mp4Reader::read_header(Cursor::new(bytes), file_size);

        assert!(matches!(result, Err(Error::InvalidData(_))));
    }

    #[test]
    fn rejects_partial_top_level_header_at_logical_end() {
        let mut bytes = Vec::new();
        FtypBox::default().write_box(&mut bytes).unwrap();
        MoovBox::default().write_box(&mut bytes).unwrap();
        let logical_size = bytes.len() as u64 + 1;
        bytes.extend_from_slice(&[0; 8]);

        let result = Mp4Reader::read_header(Cursor::new(bytes), logical_size);

        assert!(matches!(result, Err(Error::InvalidData(_))));
    }

    #[test]
    fn zero_movie_timescale_returns_zero_duration() {
        let reader = reader_with_movie_duration(1, 0);

        assert_eq!(reader.duration(), Duration::ZERO);
    }

    #[test]
    fn maximal_movie_duration_does_not_overflow() {
        let reader = reader_with_movie_duration(u64::MAX, 1);

        assert_eq!(reader.duration(), Duration::from_secs(u64::MAX));
    }

    #[test]
    fn read_sample_into_matches_read_sample_across_small_and_large_samples() {
        let config = Mp4Config {
            major_brand: FourCC::from(*b"iso6"),
            minor_version: 1,
            compatible_brands: vec![FourCC::from(*b"iso6")],
            timescale: 1_000,
        };
        let tracks = [
            TrackConfig {
                track_type: TrackType::Video,
                timescale: 90_000,
                language: "und".to_owned(),
                media_conf: MediaConfig::AvcConfig(AvcConfig {
                    width: 640,
                    height: 360,
                    seq_param_set: vec![0x67, 0x64, 0x00, 0x1e],
                    pic_param_set: vec![0x68, 0xee],
                }),
            },
            TrackConfig {
                track_type: TrackType::Audio,
                timescale: 48_000,
                language: "und".to_owned(),
                media_conf: MediaConfig::AacConfig(AacConfig::default()),
            },
        ];
        let mut writer =
            FragmentedMp4Writer::write_start(Cursor::new(Vec::new()), &config, &tracks).unwrap();
        let payloads = [
            (1u32, 0u64, true, vec![0x11u8; 16 * 1024]),
            (1u32, 3_000, false, vec![0x22u8; 512]),
            (1u32, 6_000, false, vec![0x33u8; 12 * 1024]),
            (2u32, 0, true, vec![0x44u8; 160]),
            (2u32, 1_024, true, vec![0x55u8; 160]),
            (2u32, 2_048, true, vec![0x66u8; 160]),
        ];
        for (track_id, start_time, is_sync, bytes) in &payloads {
            writer
                .write_sample(
                    *track_id,
                    Mp4Sample {
                        start_time: *start_time,
                        duration: 1_000,
                        rendering_offset: 0,
                        is_sync: *is_sync,
                        bytes: Bytes::from(bytes.clone()),
                    },
                )
                .unwrap();
        }
        writer.write_end().unwrap();
        let data = writer.into_writer().into_inner();
        let size = data.len() as u64;

        let mut baseline = Mp4Reader::read_header(Cursor::new(&data), size).unwrap();
        let mut arena_reader = Mp4Reader::read_header(Cursor::new(&data), size).unwrap();
        let mut arena = BytesMut::from(&b"stale-prefix"[..]);
        let mut held = Vec::new();
        for track_id in [1u32, 2] {
            for sample_id in 1..=baseline.sample_count(track_id).unwrap() {
                let expected = baseline.read_sample(track_id, sample_id).unwrap().unwrap();
                let actual = arena_reader
                    .read_sample_into(track_id, sample_id, &mut arena)
                    .unwrap()
                    .unwrap();
                assert_eq!(actual, expected);
                held.push((actual, expected));
            }
        }
        // Retained views must remain unchanged after reading later samples.
        for (actual, expected) in held {
            assert_eq!(actual, expected);
        }
    }

    fn build_two_track_fixture(
        fragments: usize,
        video_bytes: usize,
        audio_bytes: usize,
    ) -> Vec<u8> {
        let config = Mp4Config {
            major_brand: FourCC::from(*b"iso6"),
            minor_version: 1,
            compatible_brands: vec![FourCC::from(*b"iso6")],
            timescale: 1_000,
        };
        let tracks = [
            TrackConfig {
                track_type: TrackType::Video,
                timescale: 90_000,
                language: "und".to_owned(),
                media_conf: MediaConfig::AvcConfig(AvcConfig {
                    width: 640,
                    height: 360,
                    seq_param_set: vec![0x67, 0x64, 0x00, 0x1e],
                    pic_param_set: vec![0x68, 0xee],
                }),
            },
            TrackConfig {
                track_type: TrackType::Audio,
                timescale: 48_000,
                language: "und".to_owned(),
                media_conf: MediaConfig::AacConfig(AacConfig::default()),
            },
        ];
        let mut writer =
            FragmentedMp4Writer::write_start(Cursor::new(Vec::new()), &config, &tracks).unwrap();
        let mut video_pts = 0u64;
        let mut audio_pts = 0u64;
        for frag in 0..fragments {
            if frag > 0 {
                writer.flush_fragment().unwrap();
            }
            for frame in 0..3u8 {
                let fill = ((frag * 7 + usize::from(frame) + 1) & 0xff) as u8;
                writer
                    .write_sample(
                        1,
                        Mp4Sample {
                            start_time: video_pts,
                            duration: 3_000,
                            rendering_offset: 0,
                            is_sync: frame == 0,
                            bytes: Bytes::from(vec![fill; video_bytes]),
                        },
                    )
                    .unwrap();
                video_pts += 3_000;
            }
            for frame in 0..2u8 {
                let fill = ((frag * 13 + usize::from(frame) + 0x80) & 0xff) as u8;
                writer
                    .write_sample(
                        2,
                        Mp4Sample {
                            start_time: audio_pts,
                            duration: 1_024,
                            rendering_offset: 0,
                            is_sync: true,
                            bytes: Bytes::from(vec![fill; audio_bytes]),
                        },
                    )
                    .unwrap();
                audio_pts += 1_024;
            }
        }
        writer.write_end().unwrap();
        writer.into_writer().into_inner()
    }

    struct ChunkedBufReader<'a> {
        data: &'a [u8],
        pos: usize,
        max_chunk: usize,
        interrupt_every: usize,
        fills: usize,
        fail_at: Option<(usize, std::io::ErrorKind)>,
    }

    impl<'a> ChunkedBufReader<'a> {
        fn new(data: &'a [u8], max_chunk: usize) -> Self {
            Self {
                data,
                pos: 0,
                max_chunk,
                interrupt_every: 0,
                fills: 0,
                fail_at: None,
            }
        }
    }

    impl Read for ChunkedBufReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let chunk = self.fill_buf()?;
            let count = buf.len().min(chunk.len());
            buf[..count].copy_from_slice(&chunk[..count]);
            self.consume(count);
            Ok(count)
        }
    }

    impl BufRead for ChunkedBufReader<'_> {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            self.fills += 1;
            if let Some((limit, kind)) = self.fail_at
                && self.pos >= limit
            {
                return if kind == std::io::ErrorKind::UnexpectedEof {
                    Ok(&[])
                } else {
                    Err(std::io::Error::new(kind, "injected read failure"))
                };
            }
            if self.interrupt_every > 0 && self.fills.is_multiple_of(self.interrupt_every) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "transient interrupt",
                ));
            }
            let remaining = &self.data[self.pos..];
            let count = remaining.len().min(self.max_chunk);
            Ok(&remaining[..count])
        }

        fn consume(&mut self, amt: usize) {
            self.pos += amt;
        }
    }

    impl Seek for ChunkedBufReader<'_> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            let next = match pos {
                SeekFrom::Start(offset) => i128::from(offset),
                SeekFrom::Current(delta) => i128::from(self.pos as u64) + i128::from(delta),
                SeekFrom::End(delta) => i128::from(self.data.len() as u64) + i128::from(delta),
            };
            if next < 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "negative seek",
                ));
            }
            self.pos = (next as usize).min(self.data.len());
            Ok(self.pos as u64)
        }
    }

    #[test]
    fn read_sample_into_handles_small_bufread_chunks_and_interrupted_errors() {
        let data = build_two_track_fixture(2, 128, 37);
        let size = data.len() as u64;
        let mut expected_reader = Mp4Reader::read_header(Cursor::new(&data), size).unwrap();
        let mut chunked = ChunkedBufReader::new(&data, 7);
        chunked.interrupt_every = 3;
        let mut reader = Mp4Reader::read_header(chunked, size).unwrap();
        let mut arena = BytesMut::new();

        for track_id in [1u32, 2] {
            for sample_id in 1..=expected_reader.sample_count(track_id).unwrap() {
                let expected = expected_reader
                    .read_sample(track_id, sample_id)
                    .unwrap()
                    .unwrap();
                let actual = reader
                    .read_sample_into(track_id, sample_id, &mut arena)
                    .unwrap()
                    .unwrap();
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn read_sample_into_clears_arena_on_eof_and_io_error_and_recovers() {
        let data = build_two_track_fixture(1, 96, 24);
        let size = data.len() as u64;
        let mut baseline = Mp4Reader::read_header(Cursor::new(&data), size).unwrap();
        let first_loc = baseline.sample_location(1, 1).unwrap().unwrap();
        let expected_second = baseline.read_sample(1, 2).unwrap().unwrap();

        for kind in [
            std::io::ErrorKind::UnexpectedEof,
            std::io::ErrorKind::BrokenPipe,
        ] {
            let mut reader =
                Mp4Reader::read_header(ChunkedBufReader::new(&data, 16), size).unwrap();
            reader.reader.fail_at = Some((first_loc.offset as usize + 20, kind));
            let mut arena = BytesMut::from(&b"stale-bytes"[..]);

            let err = reader.read_sample_into(1, 1, &mut arena).unwrap_err();
            assert!(matches!(err, Error::IoError(ref io) if io.kind() == kind));
            assert!(arena.is_empty());

            reader.reader.fail_at = None;
            let recovered = reader.read_sample_into(1, 2, &mut arena).unwrap().unwrap();
            assert_eq!(recovered, expected_second);
        }
    }

    #[test]
    fn read_sample_into_preserves_retained_bytes_across_multiple_arena_blocks() {
        let data = build_two_track_fixture(2, 400 * 1024, 128);
        let size = data.len() as u64;
        let mut baseline = Mp4Reader::read_header(Cursor::new(&data), size).unwrap();
        let mut reader = Mp4Reader::read_header(Cursor::new(&data), size).unwrap();
        let mut arena = BytesMut::new();

        let mut retained = Vec::new();
        for sample_id in 1..=baseline.sample_count(1).unwrap() {
            let expected = baseline.read_sample(1, sample_id).unwrap().unwrap();
            let actual = reader
                .read_sample_into(1, sample_id, &mut arena)
                .unwrap()
                .unwrap();
            assert_eq!(actual, expected);
            retained.push((actual, expected));
        }
        // Retained views span > 2 MiB (multiple 1 MiB blocks) and must remain intact.
        for (actual, expected) in retained {
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn read_header_and_samples_avoid_redundant_seeks_on_small_gaps() {
        use std::cell::Cell;

        struct CountingCursor<'a> {
            inner: Cursor<&'a [u8]>,
            reads: &'a Cell<usize>,
            seeks: &'a Cell<usize>,
            bytes_read: &'a Cell<usize>,
        }

        impl Read for CountingCursor<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.reads.set(self.reads.get() + 1);
                let n = self.inner.read(buf)?;
                self.bytes_read.set(self.bytes_read.get() + n);
                Ok(n)
            }
        }

        impl Seek for CountingCursor<'_> {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.seeks.set(self.seeks.get() + 1);
                self.inner.seek(pos)
            }
        }

        // 4 fragments: each fragment has ~18 KiB video + 320 B audio (audio + next moof < 16 KiB).
        let data = build_two_track_fixture(4, 6 * 1024, 160);
        let size = data.len() as u64;
        let reads = Cell::new(0);
        let seeks = Cell::new(0);
        let bytes_read = Cell::new(0);
        let buffered = std::io::BufReader::with_capacity(
            crate::READ_MP4_BUFFER_BYTES,
            CountingCursor {
                inner: Cursor::new(&data),
                reads: &reads,
                seeks: &seeks,
                bytes_read: &bytes_read,
            },
        );
        let mut reader = Mp4Reader::read_header(buffered, size).unwrap();
        // Header pass seeks once for stream_position plus once per mdat skip (no moov/free seeks).
        assert_eq!(seeks.get(), 1 + 4);

        let seeks_after_header = seeks.get();
        let mut arena = BytesMut::new();
        for sample_id in 1..=reader.sample_count(1).unwrap() {
            reader
                .read_sample_into(1, sample_id, &mut arena)
                .unwrap()
                .unwrap();
        }
        // Only one seek back from EOF to fragment 0's first video sample; all inter-fragment gaps consume.
        assert_eq!(seeks.get() - seeks_after_header, 1);

        // Clone-on-write on SharedSlice isolates mutations from the reader's shared slab.
        let mut cloned_moof = reader.moofs[0].clone();
        cloned_moof.trafs[0]
            .trun
            .as_mut()
            .unwrap()
            .sample_sizes
            .clear();
        assert_eq!(
            reader.moofs[0].trafs[0]
                .trun
                .as_ref()
                .unwrap()
                .sample_sizes
                .len(),
            3
        );
    }
}
