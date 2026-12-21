use crate::mp4box::{mfhd::MfhdBox, traf::TrafBox, trun::TrunSlabRanges, *};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct MoofBox {
    pub mfhd: MfhdBox,

    #[cfg_attr(feature = "serde", serde(rename = "traf"))]
    pub trafs: SharedSlice<TrafBox>,
}

/// Shared backing slab for all `moof`, `traf`, and `trun` tables parsed in one pass.
#[derive(Default)]
pub(crate) struct MoofSlab {
    moofs: Vec<(MfhdBox, u32, u32, u64)>,
    trafs: Vec<TrafBox>,
    trun_values: Vec<u32>,
    trun_ranges: Vec<(usize, TrunSlabRanges)>,
}

impl MoofSlab {
    pub(crate) fn last_moof_mut(&mut self) -> Option<(u32, &mut [TrafBox])> {
        let &(ref mfhd, start, len, _) = self.moofs.last()?;
        let start = start as usize;
        Some((
            mfhd.sequence_number,
            &mut self.trafs[start..start + len as usize],
        ))
    }

    pub(crate) fn into_moofs_and_offsets(mut self) -> (Arc<[MoofBox]>, Vec<u64>) {
        if self.moofs.is_empty() {
            return (Arc::from([]), Vec::new());
        }
        if !self.trun_ranges.is_empty() {
            let trun_arc: Arc<[u32]> = Arc::from(self.trun_values);
            for (traf_idx, ranges) in self.trun_ranges {
                if let Some(trun) = self.trafs[traf_idx].trun.as_mut() {
                    ranges.apply(trun, &trun_arc);
                }
            }
        }
        let traf_arc: Arc<[TrafBox]> = Arc::from(self.trafs);
        let mut offsets = Vec::with_capacity(self.moofs.len());
        let moofs: Arc<[MoofBox]> = self
            .moofs
            .into_iter()
            .map(|(mfhd, start, len, offset)| {
                offsets.push(offset);
                MoofBox {
                    mfhd,
                    trafs: SharedSlice::from_shared(Arc::clone(&traf_arc), start, len),
                }
            })
            .collect();
        (moofs, offsets)
    }
}

impl MoofBox {
    pub const fn get_type(&self) -> BoxType {
        BoxType::MoofBox
    }

    pub fn get_size(&self) -> u64 {
        let mut size = HEADER_SIZE + self.mfhd.box_size();
        for traf in self.trafs.iter() {
            size += traf.box_size();
        }
        size
    }
}

impl Mp4Box for MoofBox {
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
        let s = format!("trafs={}", self.trafs.len());
        Ok(s)
    }
}

impl MoofBox {
    /// Parses one `moof` box into `slab`, avoiding per-fragment heap allocations.
    pub(crate) fn read_box_into_slab<R: Read + Seek>(
        reader: &mut R,
        size: u64,
        moof_offset: u64,
        slab: &mut MoofSlab,
    ) -> Result<()> {
        let end = checked_box_end(reader, size)?;
        let traf_start = u32::try_from(slab.trafs.len())
            .map_err(|_| Error::InvalidData("too many fragment tracks"))?;
        let trun_values_start = slab.trun_values.len();
        let trun_ranges_start = slab.trun_ranges.len();

        let parsed = (|| -> Result<MfhdBox> {
            let mut mfhd = None;
            let mut current = reader.stream_position()?;
            while current < end {
                let header = read_box_header(reader, end)?;
                let BoxHeader { name, size: s } = header;
                if checked_box_end(reader, s)? > end {
                    return Err(Error::InvalidData(
                        "moof box contains a box with a larger size than it",
                    ));
                }
                match name {
                    BoxType::MfhdBox => {
                        mfhd = Some(MfhdBox::read_box(reader, s)?);
                    }
                    BoxType::TrafBox => {
                        let traf_idx = slab.trafs.len();
                        let (traf, ranges) =
                            TrafBox::read_box_into_slab(reader, s, &mut slab.trun_values)?;
                        slab.trafs.push(traf);
                        if !ranges.is_empty() {
                            slab.trun_ranges.push((traf_idx, ranges));
                        }
                    }
                    _ => {
                        skip_box(reader, s)?;
                    }
                }
                current = reader.stream_position()?;
            }
            let mfhd = mfhd.ok_or(Error::BoxNotFound(BoxType::MfhdBox))?;
            skip_bytes_to(reader, end)?;
            Ok(mfhd)
        })();

        match parsed {
            Ok(mfhd) => {
                let traf_len = u32::try_from(slab.trafs.len() - traf_start as usize)
                    .map_err(|_| Error::InvalidData("too many tracks in one moof"))?;
                slab.moofs.push((mfhd, traf_start, traf_len, moof_offset));
                Ok(())
            }
            Err(error) => {
                slab.trafs.truncate(traf_start as usize);
                slab.trun_values.truncate(trun_values_start);
                slab.trun_ranges.truncate(trun_ranges_start);
                Err(error)
            }
        }
    }
}

impl<R: Read + Seek> ReadBox<&mut R> for MoofBox {
    fn read_box(reader: &mut R, size: u64) -> Result<Self> {
        let mut slab = MoofSlab::default();
        Self::read_box_into_slab(reader, size, 0, &mut slab)?;
        let (moofs, _) = slab.into_moofs_and_offsets();
        Ok(moofs[0].clone())
    }
}

impl<W: Write> WriteBox<&mut W> for MoofBox {
    fn write_box(&self, writer: &mut W) -> Result<u64> {
        let size = self.box_size();
        BoxHeader::new(self.box_type(), size).write(writer)?;

        self.mfhd.write_box(writer)?;
        for traf in self.trafs.iter() {
            traf.write_box(writer)?;
        }
        Ok(0)
    }
}
