//! All ISO-MP4 boxes (atoms) and operations.
//!
//! * [ISO/IEC 14496-12](https://en.wikipedia.org/wiki/MPEG-4_Part_14) - ISO Base Media File Format (QuickTime, MPEG-4, etc)
//! * [ISO/IEC 14496-14](https://en.wikipedia.org/wiki/MPEG-4_Part_14) - MP4 file format
//! * ISO/IEC 14496-17 - Streaming text format
//! * [ISO 23009-1](https://www.iso.org/standard/79329.html) -Dynamic adaptive streaming over HTTP (DASH)
//!
//! <http://developer.apple.com/documentation/QuickTime/QTFF/index.html>
//! <http://www.adobe.com/devnet/video/articles/mp4_movie_atom.html>
//! <http://mp4ra.org/#/atoms>
//!
//! Supported Atoms:
//! ftyp
//! moov
//!     mvhd
//!     udta
//!         meta
//!             ilst
//!                 data
//!     trak
//!         tkhd
//!         mdia
//!             mdhd
//!             hdlr
//!             minf
//!                 stbl
//!                     stsd
//!                         avc1
//!                         hev1
//!                         hvc1
//!                         mp4a
//!                         tx3g
//!                     stts
//!                     stsc
//!                     stsz
//!                     stss
//!                     stco
//!                     co64
//!                     ctts
//!                 dinf
//!                     dref
//!                 smhd
//!                 vmhd
//!         edts
//!             elst
//!     mvex
//!         mehd
//!         trex
//! emsg
//! moof
//!     mfhd
//!     traf
//!         tfhd
//!         tfdt
//!         trun
//! mdat
//! free
//!

use crate::*;
use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use std::io::{Read, Seek, SeekFrom, Write};

pub mod avc1;
pub mod co64;
pub mod ctts;
pub mod data;
pub mod dinf;
pub mod edts;
pub mod elst;
pub mod emsg;
pub mod ftyp;
pub mod hdlr;
pub mod hev1;
pub mod ilst;
pub mod mdhd;
pub mod mdia;
pub mod mehd;
pub mod meta;
pub mod mfhd;
pub mod minf;
pub mod moof;
pub mod moov;
pub mod mp4a;
pub mod mvex;
pub mod mvhd;
mod slab;
pub mod smhd;
pub mod source_rtp;
pub mod stbl;
pub mod stco;
pub mod stsc;
pub mod stsd;
pub mod stss;
pub mod stsz;
pub mod stts;
pub mod tfdt;
pub mod tfhd;
pub mod tkhd;
pub mod traf;
pub mod trak;
pub mod trex;
pub mod trun;
pub mod tx3g;
pub mod udta;
pub mod vmhd;
pub mod vp09;
pub mod vpcc;

#[doc(inline)]
pub use emsg::EmsgBox;
#[doc(inline)]
pub use ftyp::FtypBox;
#[doc(inline)]
pub use moof::MoofBox;
#[doc(inline)]
pub use moov::MoovBox;
#[doc(inline)]
pub use slab::SharedSlice;

pub const HEADER_SIZE: u64 = 8;
// const HEADER_LARGE_SIZE: u64 = 16;
pub const HEADER_EXT_SIZE: u64 = 4;

macro_rules! boxtype {
    ($( $name:ident => $value:expr ),*) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum BoxType {
            $( $name, )*
            UnknownBox(u32),
        }

        impl From<u32> for BoxType {
            fn from(t: u32) -> BoxType {
                match t {
                    $( $value => BoxType::$name, )*
                    _ => BoxType::UnknownBox(t),
                }
            }
        }

        impl From<BoxType> for u32 {
            fn from(b: BoxType) -> u32 {
                match b {
                    $( BoxType::$name => $value, )*
                    BoxType::UnknownBox(t) => t,
                }
            }
        }
    }
}

boxtype! {
    FtypBox => 0x66747970,
    MvhdBox => 0x6d766864,
    UuidBox => 0x75756964,
    MfhdBox => 0x6d666864,
    FreeBox => 0x66726565,
    MdatBox => 0x6d646174,
    MoovBox => 0x6d6f6f76,
    MvexBox => 0x6d766578,
    MehdBox => 0x6d656864,
    TrexBox => 0x74726578,
    EmsgBox => 0x656d7367,
    MoofBox => 0x6d6f6f66,
    TkhdBox => 0x746b6864,
    TfhdBox => 0x74666864,
    TfdtBox => 0x74666474,
    EdtsBox => 0x65647473,
    MdiaBox => 0x6d646961,
    ElstBox => 0x656c7374,
    MdhdBox => 0x6d646864,
    HdlrBox => 0x68646c72,
    MinfBox => 0x6d696e66,
    VmhdBox => 0x766d6864,
    StblBox => 0x7374626c,
    StsdBox => 0x73747364,
    SttsBox => 0x73747473,
    CttsBox => 0x63747473,
    StssBox => 0x73747373,
    StscBox => 0x73747363,
    StszBox => 0x7374737A,
    StcoBox => 0x7374636F,
    Co64Box => 0x636F3634,
    TrakBox => 0x7472616b,
    TrafBox => 0x74726166,
    TrunBox => 0x7472756E,
    UdtaBox => 0x75647461,
    MetaBox => 0x6d657461,
    DinfBox => 0x64696e66,
    DrefBox => 0x64726566,
    UrlBox  => 0x75726C20,
    SmhdBox => 0x736d6864,
    Avc1Box => 0x61766331,
    AvcCBox => 0x61766343,
    Hev1Box => 0x68657631,
    Hvc1Box => 0x68766331,
    HvcCBox => 0x68766343,
    Mp4aBox => 0x6d703461,
    EsdsBox => 0x65736473,
    Tx3gBox => 0x74783367,
    VpccBox => 0x76706343,
    Vp09Box => 0x76703039,
    DataBox => 0x64617461,
    IlstBox => 0x696c7374,
    NameBox => 0xa96e616d,
    DayBox => 0xa9646179,
    CovrBox => 0x636f7672,
    DescBox => 0x64657363,
    WideBox => 0x77696465,
    WaveBox => 0x77617665
}

pub trait Mp4Box: Sized {
    fn box_type(&self) -> BoxType;
    fn box_size(&self) -> u64;
    #[cfg(feature = "serde")]
    fn to_json(&self) -> Result<String>;
    fn summary(&self) -> Result<String>;
}

pub trait ReadBox<T>: Sized {
    fn read_box(_: T, size: u64) -> Result<Self>;
}

pub trait WriteBox<T>: Sized {
    fn write_box(&self, _: T) -> Result<u64>;
}

#[derive(Debug, Clone, Copy)]
pub struct BoxHeader {
    pub name: BoxType,
    pub size: u64,
}

impl BoxHeader {
    pub const fn new(name: BoxType, size: u64) -> Self {
        Self { name, size }
    }

    pub(crate) fn read_bounded<R: Read>(reader: &mut R, remaining: u64) -> Result<Self> {
        if remaining < HEADER_SIZE {
            return Err(Error::InvalidData("box is truncated"));
        }
        let mut buf = [0u8; 8];
        reader.read_exact(&mut buf)?;

        let size = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let typ = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);

        if size == 1 {
            if remaining < HEADER_SIZE + 8 {
                return Err(Error::InvalidData("box is truncated"));
            }
            reader.read_exact(&mut buf)?;
            let largesize = u64::from_be_bytes(buf);
            Ok(Self {
                name: BoxType::from(typ),
                size: match largesize {
                    0 => 0,
                    1..=15 => return Err(Error::InvalidData("64-bit box size too small")),
                    16..=u64::MAX => largesize - 8,
                },
            })
        } else {
            if size != 0 && u64::from(size) < HEADER_SIZE {
                return Err(Error::InvalidData("box size is smaller than its header"));
            }
            Ok(Self {
                name: BoxType::from(typ),
                size: u64::from(size),
            })
        }
    }

    // TODO: if size is 0, then this box is the last one in the file
    pub fn read<R: Read>(reader: &mut R) -> Result<Self> {
        Self::read_bounded(reader, u64::MAX)
    }

    pub fn write<W: Write>(&self, writer: &mut W) -> Result<u64> {
        if self.size != 0 && self.size < HEADER_SIZE {
            return Err(Error::InvalidData("box size is smaller than its header"));
        }
        let typ: u32 = self.name.into();
        if self.size > u32::MAX as u64 {
            let largesize = self
                .size
                .checked_add(8)
                .ok_or(Error::InvalidData("64-bit box size overflow"))?;
            let mut buf = [0u8; 16];
            buf[0..4].copy_from_slice(&1u32.to_be_bytes());
            buf[4..8].copy_from_slice(&typ.to_be_bytes());
            buf[8..16].copy_from_slice(&largesize.to_be_bytes());
            writer.write_all(&buf)?;
            Ok(16)
        } else {
            let mut buf = [0u8; 8];
            buf[0..4].copy_from_slice(&(self.size as u32).to_be_bytes());
            buf[4..8].copy_from_slice(&typ.to_be_bytes());
            writer.write_all(&buf)?;
            Ok(8)
        }
    }
}

pub fn read_box_header_ext<R: Read>(reader: &mut R) -> Result<(u8, u32)> {
    let version = reader.read_u8()?;
    let flags = reader.read_u24::<BigEndian>()?;
    Ok((version, flags))
}

pub fn write_box_header_ext<W: Write>(w: &mut W, v: u8, f: u32) -> Result<u64> {
    let bytes = [
        v,
        ((f >> 16) & 0xff) as u8,
        ((f >> 8) & 0xff) as u8,
        (f & 0xff) as u8,
    ];
    w.write_all(&bytes)?;
    Ok(4)
}

pub fn box_start<R: Seek>(seeker: &mut R) -> Result<u64> {
    seeker
        .stream_position()?
        .checked_sub(HEADER_SIZE)
        .ok_or(Error::InvalidData(
            "reader is positioned before the box header",
        ))
}

fn checked_box_end<S: Seek>(seeker: &mut S, size: u64) -> Result<u64> {
    if size < HEADER_SIZE {
        return Err(Error::InvalidData("box size is smaller than its header"));
    }
    box_start(seeker)?
        .checked_add(size)
        .ok_or(Error::InvalidData("box size overflow"))
}

fn checked_box_end_with_min<S: Seek>(seeker: &mut S, size: u64, minimum_size: u64) -> Result<u64> {
    ensure_box_size(size, minimum_size)?;
    checked_box_end(seeker, size)
}

const fn ensure_box_size(size: u64, minimum_size: u64) -> Result<()> {
    if size < minimum_size {
        return Err(Error::InvalidData(
            "box is too small for its required fields",
        ));
    }
    Ok(())
}

fn ensure_box_bytes_remaining<S: Seek>(seeker: &mut S, end: u64, needed: u64) -> Result<()> {
    let remaining = end
        .checked_sub(seeker.stream_position()?)
        .ok_or(Error::InvalidData("box contents exceed its declared size"))?;
    if remaining < needed {
        return Err(Error::InvalidData("box is truncated"));
    }
    Ok(())
}

fn read_box_header<R: Read + Seek>(reader: &mut R, end: u64) -> Result<BoxHeader> {
    let remaining = end
        .checked_sub(reader.stream_position()?)
        .ok_or(Error::InvalidData("box contents exceed its declared size"))?;
    BoxHeader::read_bounded(reader, remaining)
}

pub fn skip_bytes<S: Seek>(seeker: &mut S, size: u64) -> Result<()> {
    if size == 0 {
        return Ok(());
    }
    let distance =
        i64::try_from(size).map_err(|_| Error::InvalidData("box skip distance exceeds i64"))?;
    seeker.seek(SeekFrom::Current(distance))?;
    Ok(())
}

pub fn skip_bytes_to<S: Seek>(seeker: &mut S, pos: u64) -> Result<()> {
    let current = seeker.stream_position()?;
    if current == pos {
        return Ok(());
    }
    if let Ok(delta) = i64::try_from(i128::from(pos) - i128::from(current)) {
        seeker.seek(SeekFrom::Current(delta))?;
    } else {
        seeker.seek(SeekFrom::Start(pos))?;
    }
    Ok(())
}

pub fn skip_box<S: Seek>(seeker: &mut S, size: u64) -> Result<()> {
    let end = checked_box_end(seeker, size)?;
    skip_bytes_to(seeker, end)?;
    Ok(())
}

/// Chunk size for table reads. It is a multiple of every table record size (4, 8, 12 and 16).
const TABLE_CHUNK_BYTES: usize = 3 * 1024;

/// Reads `count` fixed-size table records in bounded chunks and gives each record to `visit`.
///
/// One `read_exact` per chunk replaces one read call per field. The caller must first check
/// that `count` records fit in the box.
fn read_table_records<R: Read>(
    reader: &mut R,
    count: u32,
    record_len: usize,
    mut visit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    assert!(
        record_len > 0 && TABLE_CHUNK_BYTES.is_multiple_of(record_len),
        "table record length {record_len} must divide the chunk size"
    );
    let records_per_chunk = TABLE_CHUNK_BYTES / record_len;
    let mut chunk = [0u8; TABLE_CHUNK_BYTES];
    let mut remaining = count as usize;
    while remaining > 0 {
        let records = remaining.min(records_per_chunk);
        let bytes = &mut chunk[..records * record_len];
        reader.read_exact(bytes)?;
        for record in bytes.chunks_exact(record_len) {
            visit(record)?;
        }
        remaining -= records;
    }
    Ok(())
}

/// Decodes the big-endian `u32` field at `index` in one table record.
fn record_u32(record: &[u8], index: usize) -> u32 {
    let start = index * 4;
    u32::from_be_bytes(
        record[start..start + 4]
            .try_into()
            .expect("record field is four bytes"),
    )
}

pub fn write_zeros<W: Write>(writer: &mut W, size: u64) -> Result<()> {
    for _ in 0..size {
        writer.write_u8(0)?;
    }
    Ok(())
}

#[cfg(feature = "serde")]
mod value_u32 {
    use crate::types::FixedPointU16;
    use serde::Serializer;

    pub fn serialize<S>(fixed: &FixedPointU16, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u16(fixed.value())
    }
}

#[cfg(feature = "serde")]
mod value_i16 {
    use crate::types::FixedPointI8;
    use serde::Serializer;

    pub fn serialize<S>(fixed: &FixedPointI8, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i8(fixed.value())
    }
}

#[cfg(feature = "serde")]
mod value_u8 {
    use crate::types::FixedPointU8;
    use serde::Serializer;

    pub fn serialize<S>(fixed: &FixedPointU8, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_u8(fixed.value())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_fourcc() {
        let ftyp_fcc = 0x66747970;
        let ftyp_value = FourCC::from(ftyp_fcc);
        assert_eq!(&ftyp_value.value[..], b"ftyp");
        let ftyp_fcc2: u32 = ftyp_value.into();
        assert_eq!(ftyp_fcc, ftyp_fcc2);
    }

    #[test]
    fn test_box_size_smaller_than_header() {
        let error = BoxHeader::read(&mut &[0, 0, 0, 7, b'f', b'r', b'e', b'e'][..]);
        assert!(matches!(error, Err(Error::InvalidData(_))));
    }

    #[test]
    fn test_box_write_rejects_size_smaller_than_header() {
        let mut bytes = Vec::new();

        let result = BoxHeader::new(BoxType::FreeBox, HEADER_SIZE - 1).write(&mut bytes);

        assert!(matches!(result, Err(Error::InvalidData(_))));
        assert!(bytes.is_empty());
    }

    #[test]
    fn test_nested_zero_size_is_rejected() {
        let mut reader = Cursor::new([0, 0, 0, 0, b'f', b'r', b'e', b'e']);
        let header = BoxHeader::read(&mut reader).unwrap();
        let error = checked_box_end(&mut reader, header.size);

        assert!(matches!(error, Err(Error::InvalidData(_))));
    }

    #[test]
    fn test_largesize_too_small() {
        let error = BoxHeader::read(&mut &[0, 0, 0, 1, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 7][..]);
        assert!(matches!(error, Err(Error::InvalidData(_))));
    }

    #[test]
    fn test_zero_largesize() {
        let error = BoxHeader::read(&mut &[0, 0, 0, 1, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 8][..]);
        assert!(matches!(error, Err(Error::InvalidData(_))));
    }

    #[test]
    fn test_nonzero_largesize_too_small() {
        let error = BoxHeader::read(&mut &[0, 0, 0, 1, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 15][..]);
        assert!(matches!(error, Err(Error::InvalidData(_))));
    }

    #[test]
    fn test_valid_largesize() {
        let header = BoxHeader::read(&mut &[0, 0, 0, 1, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 16][..]);
        assert!(matches!(header, Ok(BoxHeader { size: 8, .. })));
    }

    #[test]
    fn test_largesize_write_round_trip() {
        let expected = BoxHeader::new(BoxType::FreeBox, u64::from(u32::MAX) + 1);
        let mut bytes = Vec::new();

        assert_eq!(expected.write(&mut bytes).unwrap(), 16);
        let actual = BoxHeader::read(&mut bytes.as_slice()).unwrap();

        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.size, expected.size);
    }

    #[test]
    fn test_skip_bytes_rejects_unrepresentable_distance() {
        let mut reader = std::io::Cursor::new(Vec::<u8>::new());

        let result = skip_bytes(&mut reader, u64::MAX);

        assert!(matches!(result, Err(Error::InvalidData(_))));
        assert_eq!(reader.position(), 0);
    }

    #[test]
    fn test_skip_box_rejects_overflowing_end() {
        let mut reader = std::io::Cursor::new(vec![0; 16]);
        reader.set_position(16);

        let result = skip_box(&mut reader, u64::MAX);

        assert!(matches!(result, Err(Error::InvalidData(_))));
        assert_eq!(reader.position(), 16);
    }

    #[test]
    fn test_box_start_before_header_is_rejected() {
        let mut reader = std::io::Cursor::new(Vec::<u8>::new());

        let result = box_start(&mut reader);

        assert!(matches!(result, Err(Error::InvalidData(_))));
        assert_eq!(reader.position(), 0);
    }
}
