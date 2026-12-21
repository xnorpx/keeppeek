use crate::mp4box::{
    tfdt::TfdtBox,
    tfhd::TfhdBox,
    trun::{TrunBox, TrunSlabRanges},
    *,
};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct TrafBox {
    pub tfhd: TfhdBox,
    pub tfdt: Option<TfdtBox>,
    pub trun: Option<TrunBox>,
    pub(crate) source_timing: source_rtp::SourceTiming,
}

impl TrafBox {
    pub const fn get_type(&self) -> BoxType {
        BoxType::TrafBox
    }

    pub fn get_size(&self) -> u64 {
        let mut size = HEADER_SIZE;
        size += self.tfhd.box_size();
        if let Some(ref tfdt) = self.tfdt {
            size += tfdt.box_size();
        }
        if let Some(ref trun) = self.trun {
            size += trun.box_size();
        }
        size
    }
}

impl Mp4Box for TrafBox {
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
        let s = String::new();
        Ok(s)
    }
}

impl TrafBox {
    /// Parses one `traf` box, writing its `trun` columns into `trun_slab`.
    pub(crate) fn read_box_into_slab<R: Read + Seek>(
        reader: &mut R,
        size: u64,
        trun_slab: &mut Vec<u32>,
    ) -> Result<(Self, TrunSlabRanges)> {
        let end = checked_box_end(reader, size)?;

        let mut tfhd = None;
        let mut tfdt = None;
        let mut trun = None;
        let mut trun_ranges = TrunSlabRanges::default();

        let mut current = reader.stream_position()?;
        while current < end {
            let header = read_box_header(reader, end)?;
            let BoxHeader { name, size: s } = header;
            if checked_box_end(reader, s)? > end {
                return Err(Error::InvalidData(
                    "traf box contains a box with a larger size than it",
                ));
            }

            match name {
                BoxType::TfhdBox => {
                    tfhd = Some(TfhdBox::read_box(reader, s)?);
                }
                BoxType::TfdtBox => {
                    tfdt = Some(TfdtBox::read_box(reader, s)?);
                }
                BoxType::TrunBox => {
                    if trun.is_some() {
                        return Err(Error::InvalidData(
                            "multiple track runs in one traf are unsupported",
                        ));
                    }
                    let (parsed, ranges) = TrunBox::read_box_into_slab(reader, s, trun_slab)?;
                    trun = Some(parsed);
                    trun_ranges = ranges;
                }
                _ => {
                    skip_box(reader, s)?;
                }
            }

            current = reader.stream_position()?;
        }

        let tfhd = tfhd.ok_or(Error::BoxNotFound(BoxType::TfhdBox))?;
        skip_bytes_to(reader, end)?;

        Ok((
            Self {
                source_timing: Default::default(),
                tfhd,
                tfdt,
                trun,
            },
            trun_ranges,
        ))
    }
}

impl<R: Read + Seek> ReadBox<&mut R> for TrafBox {
    fn read_box(reader: &mut R, size: u64) -> Result<Self> {
        let mut trun_slab = Vec::new();
        let (mut traf, ranges) = Self::read_box_into_slab(reader, size, &mut trun_slab)?;
        if !ranges.is_empty()
            && let Some(trun) = traf.trun.as_mut()
        {
            let shared: Arc<[u32]> = Arc::from(trun_slab);
            ranges.apply(trun, &shared);
        }
        Ok(traf)
    }
}

impl<W: Write> WriteBox<&mut W> for TrafBox {
    fn write_box(&self, writer: &mut W) -> Result<u64> {
        let size = self.box_size();
        BoxHeader::new(self.box_type(), size).write(writer)?;

        self.tfhd.write_box(writer)?;
        if let Some(tfdt) = &self.tfdt {
            tfdt.write_box(writer)?;
        }
        if let Some(trun) = &self.trun {
            trun.write_box(writer)?;
        }

        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn multiple_runs_are_reported_before_a_partial_track_can_be_indexed() {
        let run = TrunBox {
            flags: TrunBox::FLAG_SAMPLE_SIZE,
            sample_count: 1,
            sample_sizes: vec![12].into(),
            ..Default::default()
        };
        let traf = TrafBox {
            tfhd: TfhdBox {
                track_id: 1,
                ..Default::default()
            },
            trun: Some(run.clone()),
            ..Default::default()
        };
        let mut bytes = Vec::new();
        traf.write_box(&mut bytes).unwrap();
        run.write_box(&mut bytes).unwrap();
        let size = u32::try_from(bytes.len()).unwrap();
        bytes[..4].copy_from_slice(&size.to_be_bytes());
        let mut reader = Cursor::new(bytes);
        let header = BoxHeader::read(&mut reader).unwrap();
        assert!(matches!(
            TrafBox::read_box(&mut reader, header.size),
            Err(Error::InvalidData(
                "multiple track runs in one traf are unsupported"
            ))
        ));
    }

    #[test]
    fn traf_round_trip_includes_decode_time_and_sample_run() {
        let src_box = TrafBox {
            source_timing: Default::default(),
            tfhd: TfhdBox {
                flags: TfhdBox::FLAG_BASE_DATA_OFFSET,
                track_id: 1,
                base_data_offset: Some(4_096),
                ..TfhdBox::default()
            },
            tfdt: Some(TfdtBox {
                version: 1,
                base_media_decode_time: 90_000,
                ..TfdtBox::default()
            }),
            trun: Some(TrunBox {
                flags: TrunBox::FLAG_DATA_OFFSET
                    | TrunBox::FLAG_SAMPLE_DURATION
                    | TrunBox::FLAG_SAMPLE_SIZE
                    | TrunBox::FLAG_SAMPLE_FLAGS,
                sample_count: 2,
                data_offset: Some(128),
                sample_durations: vec![3_000, 3_000].into(),
                sample_sizes: vec![1_024, 512].into(),
                sample_flags: vec![0, 0x0001_0000].into(),
                ..TrunBox::default()
            }),
        };

        let mut buf = Vec::new();
        src_box.write_box(&mut buf).unwrap();
        assert_eq!(buf.len(), src_box.box_size() as usize);

        let mut reader = Cursor::new(&buf);
        let header = BoxHeader::read(&mut reader).unwrap();
        assert_eq!(header.name, BoxType::TrafBox);
        let dst_box = TrafBox::read_box(&mut reader, header.size).unwrap();
        assert_eq!(dst_box, src_box);
    }
}
