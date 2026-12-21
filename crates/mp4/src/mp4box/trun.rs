use crate::mp4box::*;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct TrunBox {
    pub version: u8,
    pub flags: u32,
    pub sample_count: u32,
    pub data_offset: Option<i32>,
    pub first_sample_flags: Option<u32>,

    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub sample_durations: SharedSlice<u32>,
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub sample_sizes: SharedSlice<u32>,
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub sample_flags: SharedSlice<u32>,
    #[cfg_attr(feature = "serde", serde(skip_serializing))]
    pub sample_cts: SharedSlice<u32>,
}

/// Slab ranges recorded while parsing a `trun` box into a shared `u32` buffer.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TrunSlabRanges {
    durations: Option<(u32, u32)>,
    sizes: Option<(u32, u32)>,
    flags: Option<(u32, u32)>,
    cts: Option<(u32, u32)>,
}

impl TrunSlabRanges {
    const fn for_columns(base: u32, sample_count: u32, present: [bool; 4]) -> Self {
        let mut cursor = base;
        let durations = if present[0] {
            let start = cursor;
            cursor += sample_count;
            Some((start, sample_count))
        } else {
            None
        };
        let sizes = if present[1] {
            let start = cursor;
            cursor += sample_count;
            Some((start, sample_count))
        } else {
            None
        };
        let flags = if present[2] {
            let start = cursor;
            cursor += sample_count;
            Some((start, sample_count))
        } else {
            None
        };
        let cts = if present[3] {
            Some((cursor, sample_count))
        } else {
            None
        };
        Self {
            durations,
            sizes,
            flags,
            cts,
        }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.durations.is_none()
            && self.sizes.is_none()
            && self.flags.is_none()
            && self.cts.is_none()
    }

    pub(crate) fn apply(self, trun: &mut TrunBox, slab: &Arc<[u32]>) {
        if let Some((start, len)) = self.durations {
            trun.sample_durations = SharedSlice::from_shared(Arc::clone(slab), start, len);
        }
        if let Some((start, len)) = self.sizes {
            trun.sample_sizes = SharedSlice::from_shared(Arc::clone(slab), start, len);
        }
        if let Some((start, len)) = self.flags {
            trun.sample_flags = SharedSlice::from_shared(Arc::clone(slab), start, len);
        }
        if let Some((start, len)) = self.cts {
            trun.sample_cts = SharedSlice::from_shared(Arc::clone(slab), start, len);
        }
    }
}

impl TrunBox {
    pub const FLAG_DATA_OFFSET: u32 = 0x01;
    pub const FLAG_FIRST_SAMPLE_FLAGS: u32 = 0x04;
    pub const FLAG_SAMPLE_DURATION: u32 = 0x100;
    pub const FLAG_SAMPLE_SIZE: u32 = 0x200;
    pub const FLAG_SAMPLE_FLAGS: u32 = 0x400;
    pub const FLAG_SAMPLE_CTS: u32 = 0x800;

    pub const fn get_type(&self) -> BoxType {
        BoxType::TrunBox
    }

    pub const fn get_size(&self) -> u64 {
        let mut sum = HEADER_SIZE + HEADER_EXT_SIZE + 4;
        if Self::FLAG_DATA_OFFSET & self.flags > 0 {
            sum += 4;
        }
        if Self::FLAG_FIRST_SAMPLE_FLAGS & self.flags > 0 {
            sum += 4;
        }
        if Self::FLAG_SAMPLE_DURATION & self.flags > 0 {
            sum += 4 * self.sample_count as u64;
        }
        if Self::FLAG_SAMPLE_SIZE & self.flags > 0 {
            sum += 4 * self.sample_count as u64;
        }
        if Self::FLAG_SAMPLE_FLAGS & self.flags > 0 {
            sum += 4 * self.sample_count as u64;
        }
        if Self::FLAG_SAMPLE_CTS & self.flags > 0 {
            sum += 4 * self.sample_count as u64;
        }
        sum
    }
}

impl Mp4Box for TrunBox {
    fn box_type(&self) -> BoxType {
        self.get_type()
    }

    fn box_size(&self) -> u64 {
        self.get_size()
    }

    #[cfg(feature = "serde")]
    fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self).unwrap())
    }

    fn summary(&self) -> Result<String> {
        let s = format!("sample_size={}", self.sample_count);
        Ok(s)
    }
}

impl TrunBox {
    /// Parses one `trun` box, appending its sample columns into `slab` instead of separate `Vec`s.
    pub(crate) fn read_box_into_slab<R: Read + Seek>(
        reader: &mut R,
        size: u64,
        slab: &mut Vec<u32>,
    ) -> Result<(Self, TrunSlabRanges)> {
        let end = checked_box_end_with_min(reader, size, HEADER_SIZE + HEADER_EXT_SIZE)?;
        let (version, flags) = read_box_header_ext(reader)?;

        let header_size = HEADER_SIZE + HEADER_EXT_SIZE;
        let has_data_offset = Self::FLAG_DATA_OFFSET & flags != 0;
        let has_first_flags = Self::FLAG_FIRST_SAMPLE_FLAGS & flags != 0;
        let other_size = size_of::<u32>()
            + if has_data_offset { size_of::<i32>() } else { 0 }
            + if has_first_flags { size_of::<u32>() } else { 0 };
        let has_duration = Self::FLAG_SAMPLE_DURATION & flags != 0;
        let has_size = Self::FLAG_SAMPLE_SIZE & flags != 0;
        let has_flags = Self::FLAG_SAMPLE_FLAGS & flags != 0;
        let has_cts = Self::FLAG_SAMPLE_CTS & flags != 0;
        let column_count = usize::from(has_duration)
            + usize::from(has_size)
            + usize::from(has_flags)
            + usize::from(has_cts);
        let sample_size = column_count * size_of::<u32>();

        ensure_box_size(size, header_size + other_size as u64)?;

        let sample_count = reader.read_u32::<BigEndian>()?;
        let data_offset = has_data_offset
            .then(|| reader.read_i32::<BigEndian>())
            .transpose()?;
        let first_sample_flags = has_first_flags
            .then(|| reader.read_u32::<BigEndian>())
            .transpose()?;

        let available = size
            .saturating_sub(header_size)
            .saturating_sub(other_size as u64);
        if u64::from(sample_count) * sample_size as u64 > available {
            return Err(Error::InvalidData(
                "trun sample_count indicates more values than could fit in the box",
            ));
        }

        let ranges = read_trun_columns_into_slab(
            reader,
            sample_count,
            [has_duration, has_size, has_flags, has_cts],
            sample_size,
            slab,
        )?;
        skip_bytes_to(reader, end)?;

        Ok((
            Self {
                version,
                flags,
                sample_count,
                data_offset,
                first_sample_flags,
                sample_durations: SharedSlice::new(),
                sample_sizes: SharedSlice::new(),
                sample_flags: SharedSlice::new(),
                sample_cts: SharedSlice::new(),
            },
            ranges,
        ))
    }
}

fn read_trun_columns_into_slab<R: Read>(
    reader: &mut R,
    sample_count: u32,
    present: [bool; 4],
    sample_size: usize,
    slab: &mut Vec<u32>,
) -> Result<TrunSlabRanges> {
    let column_count = present.iter().filter(|&&flag| flag).count();
    if sample_count == 0 || column_count == 0 {
        return Ok(TrunSlabRanges::default());
    }
    let count = sample_count as usize;
    let total = count
        .checked_mul(column_count)
        .ok_or(Error::InvalidData("trun sample table overflow"))?;
    let base = slab.len();
    let end = base
        .checked_add(total)
        .ok_or(Error::InvalidData("trun slab offset overflow"))?;
    if u32::try_from(end).is_err() {
        return Err(Error::InvalidData("trun slab exceeds u32 capacity"));
    }

    const MAX_DIRECT_SLAB_U32S: usize = 256 * 1024;
    let ranges = TrunSlabRanges::for_columns(base as u32, sample_count, present);
    if total > MAX_DIRECT_SLAB_U32S {
        // Bound initial allocation on large/unbuffered trun boxes so truncated streams fail fast.
        let init_cap = count.min(MAX_DIRECT_SLAB_U32S / column_count);
        let mut durations = Vec::with_capacity(if present[0] { init_cap } else { 0 });
        let mut sizes = Vec::with_capacity(if present[1] { init_cap } else { 0 });
        let mut sample_flags = Vec::with_capacity(if present[2] { init_cap } else { 0 });
        let mut cts = Vec::with_capacity(if present[3] { init_cap } else { 0 });
        let mut idx = 0usize;
        read_table_records(reader, sample_count, sample_size, |record| {
            let mut field = 0;
            if present[0] {
                durations.push(record_u32(record, field));
                field += 1;
            }
            if present[1] {
                sizes.push(record_u32(record, field));
                field += 1;
            }
            if present[2] {
                sample_flags.push(record_u32(record, field));
                field += 1;
            }
            if present[3] {
                cts.push(record_u32(record, field));
            }
            idx += 1;
            Ok(())
        })?;
        assert_eq!(
            idx, count,
            "trun decoded sample count mismatch: got {idx}, expected {count}"
        );
        slab.reserve(total);
        slab.extend_from_slice(&durations);
        slab.extend_from_slice(&sizes);
        slab.extend_from_slice(&sample_flags);
        slab.extend_from_slice(&cts);
        return Ok(ranges);
    }

    slab.resize(end, 0);
    let rest = &mut slab[base..end];
    let (durations, rest) = rest.split_at_mut(if present[0] { count } else { 0 });
    let (sizes, rest) = rest.split_at_mut(if present[1] { count } else { 0 });
    let (sample_flags, cts) = rest.split_at_mut(if present[2] { count } else { 0 });
    let mut idx = 0usize;
    let result = read_table_records(reader, sample_count, sample_size, |record| {
        let mut field = 0;
        if present[0] {
            durations[idx] = record_u32(record, field);
            field += 1;
        }
        if present[1] {
            sizes[idx] = record_u32(record, field);
            field += 1;
        }
        if present[2] {
            sample_flags[idx] = record_u32(record, field);
            field += 1;
        }
        if present[3] {
            cts[idx] = record_u32(record, field);
        }
        idx += 1;
        Ok(())
    });
    if let Err(error) = result {
        slab.truncate(base);
        return Err(error);
    }
    assert_eq!(
        idx, count,
        "trun decoded sample count mismatch: got {idx}, expected {count}"
    );
    Ok(ranges)
}

impl<R: Read + Seek> ReadBox<&mut R> for TrunBox {
    fn read_box(reader: &mut R, size: u64) -> Result<Self> {
        let mut slab = Vec::new();
        let (mut trun, ranges) = Self::read_box_into_slab(reader, size, &mut slab)?;
        if !ranges.is_empty() {
            let shared: Arc<[u32]> = Arc::from(slab);
            ranges.apply(&mut trun, &shared);
        }
        Ok(trun)
    }
}

impl<W: Write> WriteBox<&mut W> for TrunBox {
    fn write_box(&self, writer: &mut W) -> Result<u64> {
        for (flag, entries) in [
            (Self::FLAG_SAMPLE_DURATION, &self.sample_durations),
            (Self::FLAG_SAMPLE_SIZE, &self.sample_sizes),
            (Self::FLAG_SAMPLE_FLAGS, &self.sample_flags),
            (Self::FLAG_SAMPLE_CTS, &self.sample_cts),
        ] {
            if self.flags & flag != 0 && entries.len() != self.sample_count as usize {
                return Err(Error::InvalidData("sample count out of sync"));
            }
        }
        let size = self.box_size();
        BoxHeader::new(self.box_type(), size).write(writer)?;

        write_box_header_ext(writer, self.version, self.flags)?;

        writer.write_u32::<BigEndian>(self.sample_count)?;
        if let Some(v) = self.data_offset {
            writer.write_i32::<BigEndian>(v)?;
        }
        if let Some(v) = self.first_sample_flags {
            writer.write_u32::<BigEndian>(v)?;
        }
        for i in 0..self.sample_count as usize {
            if Self::FLAG_SAMPLE_DURATION & self.flags > 0 {
                writer.write_u32::<BigEndian>(self.sample_durations[i])?;
            }
            if Self::FLAG_SAMPLE_SIZE & self.flags > 0 {
                writer.write_u32::<BigEndian>(self.sample_sizes[i])?;
            }
            if Self::FLAG_SAMPLE_FLAGS & self.flags > 0 {
                writer.write_u32::<BigEndian>(self.sample_flags[i])?;
            }
            if Self::FLAG_SAMPLE_CTS & self.flags > 0 {
                writer.write_u32::<BigEndian>(self.sample_cts[i])?;
            }
        }

        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_trun_same_size() {
        let src_box = TrunBox {
            version: 0,
            flags: 0,
            data_offset: None,
            sample_count: 0,
            sample_sizes: SharedSlice::new(),
            sample_flags: SharedSlice::new(),
            first_sample_flags: None,
            sample_durations: SharedSlice::new(),
            sample_cts: SharedSlice::new(),
        };
        let mut buf = Vec::new();
        src_box.write_box(&mut buf).unwrap();
        assert_eq!(buf.len(), src_box.box_size() as usize);

        let mut reader = Cursor::new(&buf);
        let header = BoxHeader::read(&mut reader).unwrap();
        assert_eq!(header.name, BoxType::TrunBox);
        assert_eq!(src_box.box_size(), header.size);

        let dst_box = TrunBox::read_box(&mut reader, header.size).unwrap();
        assert_eq!(src_box, dst_box);
    }

    #[test]
    fn test_trun_many_sizes() {
        let src_box = TrunBox {
            version: 0,
            flags: TrunBox::FLAG_SAMPLE_DURATION
                | TrunBox::FLAG_SAMPLE_SIZE
                | TrunBox::FLAG_SAMPLE_FLAGS
                | TrunBox::FLAG_SAMPLE_CTS,
            data_offset: None,
            sample_count: 9,
            sample_sizes: vec![1165, 11, 11, 8545, 10126, 10866, 9643, 9351, 7730].into(),
            sample_flags: vec![1165, 11, 11, 8545, 10126, 10866, 9643, 9351, 7730].into(),
            first_sample_flags: None,
            sample_durations: vec![1165, 11, 11, 8545, 10126, 10866, 9643, 9351, 7730].into(),
            sample_cts: vec![1165, 11, 11, 8545, 10126, 10866, 9643, 9351, 7730].into(),
        };
        let mut buf = Vec::new();
        src_box.write_box(&mut buf).unwrap();
        assert_eq!(buf.len(), src_box.box_size() as usize);

        let mut reader = Cursor::new(&buf);
        let header = BoxHeader::read(&mut reader).unwrap();
        assert_eq!(header.name, BoxType::TrunBox);
        assert_eq!(src_box.box_size(), header.size);

        let dst_box = TrunBox::read_box(&mut reader, header.size).unwrap();
        assert_eq!(src_box, dst_box);
    }
}
