// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#[rustfmt::skip]
const SPECTRUM_CODEBOOK1_LENS: [u8; 81] = [
    11,  9, 11, 10,  7, 10, 11,  9, 11, 10,  7, 10,  7,  5,  7,  9,
     7, 10, 11,  9, 11,  9,  7,  9, 11,  9, 11,  9,  7,  9,  7,  5,
     7,  9,  7,  9,  7,  5,  7,  5,  1,  5,  7,  5,  7,  9,  7,  9,
     7,  5,  7,  9,  7,  9, 11,  9, 11,  9,  7,  9, 11,  9, 11, 10,
     7,  9,  7,  5,  7,  9,  7, 10, 11,  9, 11, 10,  7,  9, 11,  9,
    11
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK1_CODES: [u32; 81] = [
    0x7f8, 0x1f1, 0x7fd, 0x3f5, 0x068, 0x3f0, 0x7f7, 0x1ec,
    0x7f5, 0x3f1, 0x072, 0x3f4, 0x074, 0x011, 0x076, 0x1eb,
    0x06c, 0x3f6, 0x7fc, 0x1e1, 0x7f1, 0x1f0, 0x061, 0x1f6,
    0x7f2, 0x1ea, 0x7fb, 0x1f2, 0x069, 0x1ed, 0x077, 0x017,
    0x06f, 0x1e6, 0x064, 0x1e5, 0x067, 0x015, 0x062, 0x012,
    0x000, 0x014, 0x065, 0x016, 0x06d, 0x1e9, 0x063, 0x1e4,
    0x06b, 0x013, 0x071, 0x1e3, 0x070, 0x1f3, 0x7fe, 0x1e7,
    0x7f3, 0x1ef, 0x060, 0x1ee, 0x7f0, 0x1e2, 0x7fa, 0x3f3,
    0x06a, 0x1e8, 0x075, 0x010, 0x073, 0x1f4, 0x06e, 0x3f7,
    0x7f6, 0x1e0, 0x7f9, 0x3f2, 0x066, 0x1f5, 0x7ff, 0x1f7,
    0x7f4
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK2_LENS: [u8; 81] = [
    9, 7, 9, 8, 6, 8, 9, 8, 9, 8, 6, 7, 6, 5, 6, 7,
    6, 8, 9, 7, 8, 8, 6, 8, 9, 7, 9, 8, 6, 7, 6, 5,
    6, 7, 6, 8, 6, 5, 6, 5, 3, 5, 6, 5, 6, 8, 6, 7,
    6, 5, 6, 8, 6, 8, 9, 7, 9, 8, 6, 8, 8, 7, 9, 8,
    6, 7, 6, 4, 6, 8, 6, 7, 9, 7, 9, 7, 6, 8, 9, 7,
    9
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK2_CODES: [u32; 81] = [
    0x1f3, 0x06f, 0x1fd, 0x0eb, 0x023, 0x0ea, 0x1f7, 0x0e8,
    0x1fa, 0x0f2, 0x02d, 0x070, 0x020, 0x006, 0x02b, 0x06e,
    0x028, 0x0e9, 0x1f9, 0x066, 0x0f8, 0x0e7, 0x01b, 0x0f1,
    0x1f4, 0x06b, 0x1f5, 0x0ec, 0x02a, 0x06c, 0x02c, 0x00a,
    0x027, 0x067, 0x01a, 0x0f5, 0x024, 0x008, 0x01f, 0x009,
    0x000, 0x007, 0x01d, 0x00b, 0x030, 0x0ef, 0x01c, 0x064,
    0x01e, 0x00c, 0x029, 0x0f3, 0x02f, 0x0f0, 0x1fc, 0x071,
    0x1f2, 0x0f4, 0x021, 0x0e6, 0x0f7, 0x068, 0x1f8, 0x0ee,
    0x022, 0x065, 0x031, 0x002, 0x026, 0x0ed, 0x025, 0x06a,
    0x1fb, 0x072, 0x1fe, 0x069, 0x02e, 0x0f6, 0x1ff, 0x06d,
    0x1f6
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK3_LENS: [u8; 81] = [
     1,  4,  8,  4,  5,  8,  9,  9, 10,  4,  6,  9,  6,  6,  9,  9,
     9, 10,  9, 10, 13,  9,  9, 11, 11, 10, 12,  4,  6, 10,  6,  7,
    10, 10, 10, 12,  5,  7, 11,  6,  7, 10,  9,  9, 11,  9, 10, 13,
     8,  9, 12, 10, 11, 12,  8, 10, 15,  9, 11, 15, 13, 14, 16,  8,
    10, 14,  9, 10, 14, 12, 12, 15, 11, 12, 16, 10, 11, 15, 12, 12,
    15
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK3_CODES: [u32; 81] = [
    0x0000, 0x0009, 0x00ef, 0x000b, 0x0019, 0x00f0, 0x01eb, 0x01e6,
    0x03f2, 0x000a, 0x0035, 0x01ef, 0x0034, 0x0037, 0x01e9, 0x01ed,
    0x01e7, 0x03f3, 0x01ee, 0x03ed, 0x1ffa, 0x01ec, 0x01f2, 0x07f9,
    0x07f8, 0x03f8, 0x0ff8, 0x0008, 0x0038, 0x03f6, 0x0036, 0x0075,
    0x03f1, 0x03eb, 0x03ec, 0x0ff4, 0x0018, 0x0076, 0x07f4, 0x0039,
    0x0074, 0x03ef, 0x01f3, 0x01f4, 0x07f6, 0x01e8, 0x03ea, 0x1ffc,
    0x00f2, 0x01f1, 0x0ffb, 0x03f5, 0x07f3, 0x0ffc, 0x00ee, 0x03f7,
    0x7ffe, 0x01f0, 0x07f5, 0x7ffd, 0x1ffb, 0x3ffa, 0xffff, 0x00f1,
    0x03f0, 0x3ffc, 0x01ea, 0x03ee, 0x3ffb, 0x0ff6, 0x0ffa, 0x7ffc,
    0x07f2, 0x0ff5, 0xfffe, 0x03f4, 0x07f7, 0x7ffb, 0x0ff7, 0x0ff9,
    0x7ffa
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK4_LENS: [u8; 81] = [
     4,  5,  8,  5,  4,  8,  9,  8, 11,  5,  5,  8,  5,  4,  8,  8,
     7, 10,  9,  8, 11,  8,  8, 10, 11, 10, 11,  4,  5,  8,  4,  4,
     8,  8,  8, 10,  4,  4,  8,  4,  4,  7,  8,  7,  9,  8,  8, 10,
     7,  7,  9, 10,  9, 10,  8,  8, 11,  8,  7, 10, 11, 10, 12,  8,
     7, 10,  7,  7,  9, 10,  9, 11, 11, 10, 12, 10,  9, 11, 11, 10,
    11
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK4_CODES: [u32; 81] = [
    0x007, 0x016, 0x0f6, 0x018, 0x008, 0x0ef, 0x1ef, 0x0f3,
    0x7f8, 0x019, 0x017, 0x0ed, 0x015, 0x001, 0x0e2, 0x0f0,
    0x070, 0x3f0, 0x1ee, 0x0f1, 0x7fa, 0x0ee, 0x0e4, 0x3f2,
    0x7f6, 0x3ef, 0x7fd, 0x005, 0x014, 0x0f2, 0x009, 0x004,
    0x0e5, 0x0f4, 0x0e8, 0x3f4, 0x006, 0x002, 0x0e7, 0x003,
    0x000, 0x06b, 0x0e3, 0x069, 0x1f3, 0x0eb, 0x0e6, 0x3f6,
    0x06e, 0x06a, 0x1f4, 0x3ec, 0x1f0, 0x3f9, 0x0f5, 0x0ec,
    0x7fb, 0x0ea, 0x06f, 0x3f7, 0x7f9, 0x3f3, 0xfff, 0x0e9,
    0x06d, 0x3f8, 0x06c, 0x068, 0x1f5, 0x3ee, 0x1f2, 0x7f4,
    0x7f7, 0x3f1, 0xffe, 0x3ed, 0x1f1, 0x7f5, 0x7fe, 0x3f5,
    0x7fc
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK5_LENS: [u8; 81] = [
    13, 12, 11, 11, 10, 11, 11, 12, 13, 12, 11, 10,  9,  8,  9, 10,
    11, 12, 12, 10,  9,  8,  7,  8,  9, 10, 11, 11,  9,  8,  5,  4,
     5,  8,  9, 11, 10,  8,  7,  4,  1,  4,  7,  8, 11, 11,  9,  8,
     5,  4,  5,  8,  9, 11, 11, 10,  9,  8,  7,  8,  9, 10, 11, 12,
    11, 10,  9,  8,  9, 10, 11, 12, 13, 12, 12, 11, 10, 10, 11, 12,
    13
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK5_CODES: [u32; 81] = [
    0x1fff, 0x0ff7, 0x07f4, 0x07e8, 0x03f1, 0x07ee, 0x07f9, 0x0ff8,
    0x1ffd, 0x0ffd, 0x07f1, 0x03e8, 0x01e8, 0x00f0, 0x01ec, 0x03ee,
    0x07f2, 0x0ffa, 0x0ff4, 0x03ef, 0x01f2, 0x00e8, 0x0070, 0x00ec,
    0x01f0, 0x03ea, 0x07f3, 0x07eb, 0x01eb, 0x00ea, 0x001a, 0x0008,
    0x0019, 0x00ee, 0x01ef, 0x07ed, 0x03f0, 0x00f2, 0x0073, 0x000b,
    0x0000, 0x000a, 0x0071, 0x00f3, 0x07e9, 0x07ef, 0x01ee, 0x00ef,
    0x0018, 0x0009, 0x001b, 0x00eb, 0x01e9, 0x07ec, 0x07f6, 0x03eb,
    0x01f3, 0x00ed, 0x0072, 0x00e9, 0x01f1, 0x03ed, 0x07f7, 0x0ff6,
    0x07f0, 0x03e9, 0x01ed, 0x00f1, 0x01ea, 0x03ec, 0x07f8, 0x0ff9,
    0x1ffc, 0x0ffc, 0x0ff5, 0x07ea, 0x03f3, 0x03f2, 0x07f5, 0x0ffb,
    0x1ffe
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK6_LENS: [u8; 81] = [
    11, 10,  9,  9,  9,  9,  9, 10, 11, 10,  9,  8,  7,  7,  7,  8,
     9, 10,  9,  8,  6,  6,  6,  6,  6,  8,  9,  9,  7,  6,  4,  4,
     4,  6,  7,  9,  9,  7,  6,  4,  4,  4,  6,  7,  9,  9,  7,  6,
     4,  4,  4,  6,  7,  9,  9,  8,  6,  6,  6,  6,  6,  8,  9, 10,
     9,  8,  7,  7,  7,  7,  8, 10, 11, 10,  9,  9,  9,  9,  9, 10,
    11
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK6_CODES: [u32; 81] = [
    0x7fe, 0x3fd, 0x1f1, 0x1eb, 0x1f4, 0x1ea, 0x1f0, 0x3fc,
    0x7fd, 0x3f6, 0x1e5, 0x0ea, 0x06c, 0x071, 0x068, 0x0f0,
    0x1e6, 0x3f7, 0x1f3, 0x0ef, 0x032, 0x027, 0x028, 0x026,
    0x031, 0x0eb, 0x1f7, 0x1e8, 0x06f, 0x02e, 0x008, 0x004,
    0x006, 0x029, 0x06b, 0x1ee, 0x1ef, 0x072, 0x02d, 0x002,
    0x000, 0x003, 0x02f, 0x073, 0x1fa, 0x1e7, 0x06e, 0x02b,
    0x007, 0x001, 0x005, 0x02c, 0x06d, 0x1ec, 0x1f9, 0x0ee,
    0x030, 0x024, 0x02a, 0x025, 0x033, 0x0ec, 0x1f2, 0x3f8,
    0x1e4, 0x0ed, 0x06a, 0x070, 0x069, 0x074, 0x0f1, 0x3fa,
    0x7ff, 0x3f9, 0x1f6, 0x1ed, 0x1f8, 0x1e9, 0x1f5, 0x3fb,
    0x7fc
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK7_LENS: [u8; 64] = [
     1,  3,  6,  7,  8,  9, 10, 11,  3,  4,  6,  7,  8,  8,  9,  9,
     6,  6,  7,  8,  8,  9,  9, 10,  7,  7,  8,  8,  9,  9, 10, 10,
     8,  8,  9,  9, 10, 10, 10, 11,  9,  8,  9,  9, 10, 10, 11, 11,
    10,  9,  9, 10, 10, 11, 12, 12, 11, 10, 10, 10, 11, 11, 12, 12
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK7_CODES: [u32; 64] = [
    0x000, 0x005, 0x037, 0x074, 0x0f2, 0x1eb, 0x3ed, 0x7f7,
    0x004, 0x00c, 0x035, 0x071, 0x0ec, 0x0ee, 0x1ee, 0x1f5,
    0x036, 0x034, 0x072, 0x0ea, 0x0f1, 0x1e9, 0x1f3, 0x3f5,
    0x073, 0x070, 0x0eb, 0x0f0, 0x1f1, 0x1f0, 0x3ec, 0x3fa,
    0x0f3, 0x0ed, 0x1e8, 0x1ef, 0x3ef, 0x3f1, 0x3f9, 0x7fb,
    0x1ed, 0x0ef, 0x1ea, 0x1f2, 0x3f3, 0x3f8, 0x7f9, 0x7fc,
    0x3ee, 0x1ec, 0x1f4, 0x3f4, 0x3f7, 0x7f8, 0xffd, 0xffe,
    0x7f6, 0x3f0, 0x3f2, 0x3f6, 0x7fa, 0x7fd, 0xffc, 0xfff
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK8_LENS: [u8; 64] = [
     5,  4,  5,  6,  7,  8,  9, 10,  4,  3,  4,  5,  6,  7,  7,  8,
     5,  4,  4,  5,  6,  7,  7,  8,  6,  5,  5,  6,  6,  7,  8,  8,
     7,  6,  6,  6,  7,  7,  8,  9,  8,  7,  6,  7,  7,  8,  8, 10,
     9,  7,  7,  8,  8,  8,  9,  9, 10,  8,  8,  8,  9,  9,  9, 10
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK8_CODES: [u32; 64] = [
    0x00e, 0x005, 0x010, 0x030, 0x06f, 0x0f1, 0x1fa, 0x3fe,
    0x003, 0x000, 0x004, 0x012, 0x02c, 0x06a, 0x075, 0x0f8,
    0x00f, 0x002, 0x006, 0x014, 0x02e, 0x069, 0x072, 0x0f5,
    0x02f, 0x011, 0x013, 0x02a, 0x032, 0x06c, 0x0ec, 0x0fa,
    0x071, 0x02b, 0x02d, 0x031, 0x06d, 0x070, 0x0f2, 0x1f9,
    0x0ef, 0x068, 0x033, 0x06b, 0x06e, 0x0ee, 0x0f9, 0x3fc,
    0x1f8, 0x074, 0x073, 0x0ed, 0x0f0, 0x0f6, 0x1f6, 0x1fd,
    0x3fd, 0x0f3, 0x0f4, 0x0f7, 0x1f7, 0x1fb, 0x1fc, 0x3ff
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK9_LENS: [u8; 169] = [
     1,  3,  6,  8,  9, 10, 10, 11, 11, 12, 12, 13, 13,  3,  4,  6,
     7,  8,  8,  9, 10, 10, 10, 11, 12, 12,  6,  6,  7,  8,  8,  9,
    10, 10, 10, 11, 12, 12, 12,  8,  7,  8,  9,  9, 10, 10, 11, 11,
    11, 12, 12, 13,  9,  8,  9,  9, 10, 10, 11, 11, 11, 12, 12, 12,
    13, 10,  9,  9, 10, 11, 11, 11, 12, 11, 12, 12, 13, 13, 11,  9,
    10, 11, 11, 11, 12, 12, 12, 12, 13, 13, 13, 11, 10, 10, 11, 11,
    12, 12, 13, 13, 13, 13, 13, 13, 11, 10, 10, 11, 11, 11, 12, 12,
    13, 13, 14, 13, 14, 11, 10, 11, 11, 12, 12, 12, 12, 13, 13, 14,
    14, 14, 12, 11, 11, 12, 12, 12, 13, 13, 13, 14, 14, 14, 15, 12,
    11, 12, 12, 12, 13, 13, 13, 13, 14, 14, 15, 15, 13, 12, 12, 12,
    13, 13, 13, 13, 14, 14, 14, 14, 15
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK9_CODES: [u32; 169] = [
    0x0000, 0x0005, 0x0037, 0x00e7, 0x01de, 0x03ce, 0x03d9, 0x07c8,
    0x07cd, 0x0fc8, 0x0fdd, 0x1fe4, 0x1fec, 0x0004, 0x000c, 0x0035,
    0x0072, 0x00ea, 0x00ed, 0x01e2, 0x03d1, 0x03d3, 0x03e0, 0x07d8,
    0x0fcf, 0x0fd5, 0x0036, 0x0034, 0x0071, 0x00e8, 0x00ec, 0x01e1,
    0x03cf, 0x03dd, 0x03db, 0x07d0, 0x0fc7, 0x0fd4, 0x0fe4, 0x00e6,
    0x0070, 0x00e9, 0x01dd, 0x01e3, 0x03d2, 0x03dc, 0x07cc, 0x07ca,
    0x07de, 0x0fd8, 0x0fea, 0x1fdb, 0x01df, 0x00eb, 0x01dc, 0x01e6,
    0x03d5, 0x03de, 0x07cb, 0x07dd, 0x07dc, 0x0fcd, 0x0fe2, 0x0fe7,
    0x1fe1, 0x03d0, 0x01e0, 0x01e4, 0x03d6, 0x07c5, 0x07d1, 0x07db,
    0x0fd2, 0x07e0, 0x0fd9, 0x0feb, 0x1fe3, 0x1fe9, 0x07c4, 0x01e5,
    0x03d7, 0x07c6, 0x07cf, 0x07da, 0x0fcb, 0x0fda, 0x0fe3, 0x0fe9,
    0x1fe6, 0x1ff3, 0x1ff7, 0x07d3, 0x03d8, 0x03e1, 0x07d4, 0x07d9,
    0x0fd3, 0x0fde, 0x1fdd, 0x1fd9, 0x1fe2, 0x1fea, 0x1ff1, 0x1ff6,
    0x07d2, 0x03d4, 0x03da, 0x07c7, 0x07d7, 0x07e2, 0x0fce, 0x0fdb,
    0x1fd8, 0x1fee, 0x3ff0, 0x1ff4, 0x3ff2, 0x07e1, 0x03df, 0x07c9,
    0x07d6, 0x0fca, 0x0fd0, 0x0fe5, 0x0fe6, 0x1feb, 0x1fef, 0x3ff3,
    0x3ff4, 0x3ff5, 0x0fe0, 0x07ce, 0x07d5, 0x0fc6, 0x0fd1, 0x0fe1,
    0x1fe0, 0x1fe8, 0x1ff0, 0x3ff1, 0x3ff8, 0x3ff6, 0x7ffc, 0x0fe8,
    0x07df, 0x0fc9, 0x0fd7, 0x0fdc, 0x1fdc, 0x1fdf, 0x1fed, 0x1ff5,
    0x3ff9, 0x3ffb, 0x7ffd, 0x7ffe, 0x1fe7, 0x0fcc, 0x0fd6, 0x0fdf,
    0x1fde, 0x1fda, 0x1fe5, 0x1ff2, 0x3ffa, 0x3ff7, 0x3ffc, 0x3ffd,
    0x7fff
];

#[rustfmt::skip]
const SPECTRUM_CODEBOOK10_LENS: [u8; 169] = [
     6,  5,  6,  6,  7,  8,  9, 10, 10, 10, 11, 11, 12,  5,  4,  4,
     5,  6,  7,  7,  8,  8,  9, 10, 10, 11,  6,  4,  5,  5,  6,  6,
     7,  8,  8,  9,  9, 10, 10,  6,  5,  5,  5,  6,  7,  7,  8,  8,
     9,  9, 10, 10,  7,  6,  6,  6,  6,  7,  7,  8,  8,  9,  9, 10,
    10,  8,  7,  6,  7,  7,  7,  8,  8,  8,  9, 10, 10, 11,  9,  7,
     7,  7,  7,  8,  8,  9,  9,  9, 10, 10, 11,  9,  8,  8,  8,  8,
     8,  9,  9,  9, 10, 10, 11, 11,  9,  8,  8,  8,  8,  8,  9,  9,
    10, 10, 10, 11, 11, 10,  9,  9,  9,  9,  9,  9, 10, 10, 10, 11,
    11, 12, 10,  9,  9,  9,  9, 10, 10, 10, 10, 11, 11, 11, 12, 11,
    10,  9, 10, 10, 10, 10, 10, 11, 11, 11, 11, 12, 11, 10, 10, 10,
    10, 10, 10, 11, 11, 12, 12, 12, 12
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK10_CODES: [u32; 169] = [
    0x022, 0x008, 0x01d, 0x026, 0x05f, 0x0d3, 0x1cf, 0x3d0,
    0x3d7, 0x3ed, 0x7f0, 0x7f6, 0xffd, 0x007, 0x000, 0x001,
    0x009, 0x020, 0x054, 0x060, 0x0d5, 0x0dc, 0x1d4, 0x3cd,
    0x3de, 0x7e7, 0x01c, 0x002, 0x006, 0x00c, 0x01e, 0x028,
    0x05b, 0x0cd, 0x0d9, 0x1ce, 0x1dc, 0x3d9, 0x3f1, 0x025,
    0x00b, 0x00a, 0x00d, 0x024, 0x057, 0x061, 0x0cc, 0x0dd,
    0x1cc, 0x1de, 0x3d3, 0x3e7, 0x05d, 0x021, 0x01f, 0x023,
    0x027, 0x059, 0x064, 0x0d8, 0x0df, 0x1d2, 0x1e2, 0x3dd,
    0x3ee, 0x0d1, 0x055, 0x029, 0x056, 0x058, 0x062, 0x0ce,
    0x0e0, 0x0e2, 0x1da, 0x3d4, 0x3e3, 0x7eb, 0x1c9, 0x05e,
    0x05a, 0x05c, 0x063, 0x0ca, 0x0da, 0x1c7, 0x1ca, 0x1e0,
    0x3db, 0x3e8, 0x7ec, 0x1e3, 0x0d2, 0x0cb, 0x0d0, 0x0d7,
    0x0db, 0x1c6, 0x1d5, 0x1d8, 0x3ca, 0x3da, 0x7ea, 0x7f1,
    0x1e1, 0x0d4, 0x0cf, 0x0d6, 0x0de, 0x0e1, 0x1d0, 0x1d6,
    0x3d1, 0x3d5, 0x3f2, 0x7ee, 0x7fb, 0x3e9, 0x1cd, 0x1c8,
    0x1cb, 0x1d1, 0x1d7, 0x1df, 0x3cf, 0x3e0, 0x3ef, 0x7e6,
    0x7f8, 0xffa, 0x3eb, 0x1dd, 0x1d3, 0x1d9, 0x1db, 0x3d2,
    0x3cc, 0x3dc, 0x3ea, 0x7ed, 0x7f3, 0x7f9, 0xff9, 0x7f2,
    0x3ce, 0x1e4, 0x3cb, 0x3d8, 0x3d6, 0x3e2, 0x3e5, 0x7e8,
    0x7f4, 0x7f5, 0x7f7, 0xffb, 0x7fa, 0x3ec, 0x3df, 0x3e1,
    0x3e4, 0x3e6, 0x3f0, 0x7e9, 0x7ef, 0xff8, 0xffe, 0xffc,
    0xfff
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK11_LENS: [u8; 289] = [
     4,  5,  6,  7,  8,  8,  9, 10, 10, 10, 11, 11, 12, 11, 12, 12,
    10,  5,  4,  5,  6,  7,  7,  8,  8,  9,  9,  9, 10, 10, 10, 10,
    11,  8,  6,  5,  5,  6,  7,  7,  8,  8,  8,  9,  9,  9, 10, 10,
    10, 10,  8,  7,  6,  6,  6,  7,  7,  8,  8,  8,  9,  9,  9, 10,
    10, 10, 10,  8,  8,  7,  7,  7,  7,  8,  8,  8,  8,  9,  9,  9,
    10, 10, 10, 10,  8,  8,  7,  7,  7,  7,  8,  8,  8,  9,  9,  9,
     9, 10, 10, 10, 10,  8,  9,  8,  8,  8,  8,  8,  8,  8,  9,  9,
     9, 10, 10, 10, 10, 10,  8,  9,  8,  8,  8,  8,  8,  8,  9,  9,
     9, 10, 10, 10, 10, 10, 10,  8, 10,  9,  8,  8,  9,  9,  9,  9,
     9, 10, 10, 10, 10, 10, 10, 11,  8, 10,  9,  9,  9,  9,  9,  9,
     9, 10, 10, 10, 10, 10, 10, 11, 11,  8, 11,  9,  9,  9,  9,  9,
     9, 10, 10, 10, 10, 10, 11, 10, 11, 11,  8, 11, 10,  9,  9, 10,
     9, 10, 10, 10, 10, 10, 11, 11, 11, 11, 11,  8, 11, 10, 10, 10,
    10, 10, 10, 10, 10, 10, 10, 11, 11, 11, 11, 11,  9, 11, 10,  9,
     9, 10, 10, 10, 10, 10, 10, 11, 11, 11, 11, 11, 11,  9, 11, 10,
    10, 10, 10, 10, 10, 10, 10, 10, 11, 11, 11, 11, 11, 11,  9, 12,
    10, 10, 10, 10, 10, 10, 10, 11, 11, 11, 11, 11, 11, 12, 12,  9,
     9,  8,  8,  8,  8,  8,  8,  8,  8,  8,  8,  8,  8,  8,  8,  9,
     5
];

#[rustfmt::skip]
static SPECTRUM_CODEBOOK11_CODES: [u32; 289] = [
    0x000, 0x006, 0x019, 0x03d, 0x09c, 0x0c6, 0x1a7, 0x390,
    0x3c2, 0x3df, 0x7e6, 0x7f3, 0xffb, 0x7ec, 0xffa, 0xffe,
    0x38e, 0x005, 0x001, 0x008, 0x014, 0x037, 0x042, 0x092,
    0x0af, 0x191, 0x1a5, 0x1b5, 0x39e, 0x3c0, 0x3a2, 0x3cd,
    0x7d6, 0x0ae, 0x017, 0x007, 0x009, 0x018, 0x039, 0x040,
    0x08e, 0x0a3, 0x0b8, 0x199, 0x1ac, 0x1c1, 0x3b1, 0x396,
    0x3be, 0x3ca, 0x09d, 0x03c, 0x015, 0x016, 0x01a, 0x03b,
    0x044, 0x091, 0x0a5, 0x0be, 0x196, 0x1ae, 0x1b9, 0x3a1,
    0x391, 0x3a5, 0x3d5, 0x094, 0x09a, 0x036, 0x038, 0x03a,
    0x041, 0x08c, 0x09b, 0x0b0, 0x0c3, 0x19e, 0x1ab, 0x1bc,
    0x39f, 0x38f, 0x3a9, 0x3cf, 0x093, 0x0bf, 0x03e, 0x03f,
    0x043, 0x045, 0x09e, 0x0a7, 0x0b9, 0x194, 0x1a2, 0x1ba,
    0x1c3, 0x3a6, 0x3a7, 0x3bb, 0x3d4, 0x09f, 0x1a0, 0x08f,
    0x08d, 0x090, 0x098, 0x0a6, 0x0b6, 0x0c4, 0x19f, 0x1af,
    0x1bf, 0x399, 0x3bf, 0x3b4, 0x3c9, 0x3e7, 0x0a8, 0x1b6,
    0x0ab, 0x0a4, 0x0aa, 0x0b2, 0x0c2, 0x0c5, 0x198, 0x1a4,
    0x1b8, 0x38c, 0x3a4, 0x3c4, 0x3c6, 0x3dd, 0x3e8, 0x0ad,
    0x3af, 0x192, 0x0bd, 0x0bc, 0x18e, 0x197, 0x19a, 0x1a3,
    0x1b1, 0x38d, 0x398, 0x3b7, 0x3d3, 0x3d1, 0x3db, 0x7dd,
    0x0b4, 0x3de, 0x1a9, 0x19b, 0x19c, 0x1a1, 0x1aa, 0x1ad,
    0x1b3, 0x38b, 0x3b2, 0x3b8, 0x3ce, 0x3e1, 0x3e0, 0x7d2,
    0x7e5, 0x0b7, 0x7e3, 0x1bb, 0x1a8, 0x1a6, 0x1b0, 0x1b2,
    0x1b7, 0x39b, 0x39a, 0x3ba, 0x3b5, 0x3d6, 0x7d7, 0x3e4,
    0x7d8, 0x7ea, 0x0ba, 0x7e8, 0x3a0, 0x1bd, 0x1b4, 0x38a,
    0x1c4, 0x392, 0x3aa, 0x3b0, 0x3bc, 0x3d7, 0x7d4, 0x7dc,
    0x7db, 0x7d5, 0x7f0, 0x0c1, 0x7fb, 0x3c8, 0x3a3, 0x395,
    0x39d, 0x3ac, 0x3ae, 0x3c5, 0x3d8, 0x3e2, 0x3e6, 0x7e4,
    0x7e7, 0x7e0, 0x7e9, 0x7f7, 0x190, 0x7f2, 0x393, 0x1be,
    0x1c0, 0x394, 0x397, 0x3ad, 0x3c3, 0x3c1, 0x3d2, 0x7da,
    0x7d9, 0x7df, 0x7eb, 0x7f4, 0x7fa, 0x195, 0x7f8, 0x3bd,
    0x39c, 0x3ab, 0x3a8, 0x3b3, 0x3b9, 0x3d0, 0x3e3, 0x3e5,
    0x7e2, 0x7de, 0x7ed, 0x7f1, 0x7f9, 0x7fc, 0x193, 0xffd,
    0x3dc, 0x3b6, 0x3c7, 0x3cc, 0x3cb, 0x3d9, 0x3da, 0x7d3,
    0x7e1, 0x7ee, 0x7ef, 0x7f5, 0x7f6, 0xffc, 0xfff, 0x19d,
    0x1c2, 0x0b5, 0x0a1, 0x096, 0x097, 0x095, 0x099, 0x0a0,
    0x0a2, 0x0ac, 0x0a9, 0x0b1, 0x0b3, 0x0bb, 0x0c0, 0x18f,
    0x004
];

#[rustfmt::skip]
const SCF_CODEBOOK_LENS: [u8; 121] = [
    18, 18, 18, 18, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19,
    19, 19, 19, 18, 19, 18, 17, 17, 16, 17, 16, 16, 16, 16, 15, 15,
    14, 14, 14, 14, 14, 14, 13, 13, 12, 12, 12, 11, 12, 11, 10, 10,
    10,  9,  9,  8,  8,  8,  7,  6,  6,  5,  4,  3,  1,  4,  4,  5,
     6,  6,  7,  7,  8,  8,  9,  9, 10, 10, 10, 11, 11, 11, 11, 12,
    12, 13, 13, 13, 14, 14, 16, 15, 16, 15, 18, 19, 19, 19, 19, 19,
    19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19,
    19, 19, 19, 19, 19, 19, 19, 19, 19
];

#[rustfmt::skip]
static SCF_CODEBOOK_CODES: [u32; 121] = [
    0x3FFE8, 0x3FFE6, 0x3FFE7, 0x3FFE5, 0x7FFF5, 0x7FFF1, 0x7FFED, 0x7FFF6,
    0x7FFEE, 0x7FFEF, 0x7FFF0, 0x7FFFC, 0x7FFFD, 0x7FFFF, 0x7FFFE, 0x7FFF7,
    0x7FFF8, 0x7FFFB, 0x7FFF9, 0x3FFE4, 0x7FFFA, 0x3FFE3, 0x1FFEF, 0x1FFF0,
    0x0FFF5, 0x1FFEE, 0x0FFF2, 0x0FFF3, 0x0FFF4, 0x0FFF1, 0x07FF6, 0x07FF7,
    0x03FF9, 0x03FF5, 0x03FF7, 0x03FF3, 0x03FF6, 0x03FF2, 0x01FF7, 0x01FF5,
    0x00FF9, 0x00FF7, 0x00FF6, 0x007F9, 0x00FF4, 0x007F8, 0x003F9, 0x003F7,
    0x003F5, 0x001F8, 0x001F7, 0x000FA, 0x000F8, 0x000F6, 0x00079, 0x0003A,
    0x00038, 0x0001A, 0x0000B, 0x00004, 0x00000, 0x0000A, 0x0000C, 0x0001B,
    0x00039, 0x0003B, 0x00078, 0x0007A, 0x000F7, 0x000F9, 0x001F6, 0x001F9,
    0x003F4, 0x003F6, 0x003F8, 0x007F5, 0x007F4, 0x007F6, 0x007F7, 0x00FF5,
    0x00FF8, 0x01FF4, 0x01FF6, 0x01FF8, 0x03FF8, 0x03FF4, 0x0FFF0, 0x07FF4,
    0x0FFF6, 0x07FF5, 0x3FFE2, 0x7FFD9, 0x7FFDA, 0x7FFDB, 0x7FFDC, 0x7FFDD,
    0x7FFDE, 0x7FFD8, 0x7FFD2, 0x7FFD3, 0x7FFD4, 0x7FFD5, 0x7FFD6, 0x7FFF2,
    0x7FFDF, 0x7FFE7, 0x7FFE8, 0x7FFE9, 0x7FFEA, 0x7FFEB, 0x7FFE6, 0x7FFE0,
    0x7FFE1, 0x7FFE2, 0x7FFE3, 0x7FFE4, 0x7FFE5, 0x7FFD7, 0x7FFEC, 0x7FFF4,
    0x7FFF3
];

static AAC_QUADS: [(u8, u8, u8, u8); 81] = [
    (0, 0, 0, 0),
    (0, 0, 0, 1),
    (0, 0, 0, 2),
    (0, 0, 1, 0),
    (0, 0, 1, 1),
    (0, 0, 1, 2),
    (0, 0, 2, 0),
    (0, 0, 2, 1),
    (0, 0, 2, 2),
    (0, 1, 0, 0),
    (0, 1, 0, 1),
    (0, 1, 0, 2),
    (0, 1, 1, 0),
    (0, 1, 1, 1),
    (0, 1, 1, 2),
    (0, 1, 2, 0),
    (0, 1, 2, 1),
    (0, 1, 2, 2),
    (0, 2, 0, 0),
    (0, 2, 0, 1),
    (0, 2, 0, 2),
    (0, 2, 1, 0),
    (0, 2, 1, 1),
    (0, 2, 1, 2),
    (0, 2, 2, 0),
    (0, 2, 2, 1),
    (0, 2, 2, 2),
    (1, 0, 0, 0),
    (1, 0, 0, 1),
    (1, 0, 0, 2),
    (1, 0, 1, 0),
    (1, 0, 1, 1),
    (1, 0, 1, 2),
    (1, 0, 2, 0),
    (1, 0, 2, 1),
    (1, 0, 2, 2),
    (1, 1, 0, 0),
    (1, 1, 0, 1),
    (1, 1, 0, 2),
    (1, 1, 1, 0),
    (1, 1, 1, 1),
    (1, 1, 1, 2),
    (1, 1, 2, 0),
    (1, 1, 2, 1),
    (1, 1, 2, 2),
    (1, 2, 0, 0),
    (1, 2, 0, 1),
    (1, 2, 0, 2),
    (1, 2, 1, 0),
    (1, 2, 1, 1),
    (1, 2, 1, 2),
    (1, 2, 2, 0),
    (1, 2, 2, 1),
    (1, 2, 2, 2),
    (2, 0, 0, 0),
    (2, 0, 0, 1),
    (2, 0, 0, 2),
    (2, 0, 1, 0),
    (2, 0, 1, 1),
    (2, 0, 1, 2),
    (2, 0, 2, 0),
    (2, 0, 2, 1),
    (2, 0, 2, 2),
    (2, 1, 0, 0),
    (2, 1, 0, 1),
    (2, 1, 0, 2),
    (2, 1, 1, 0),
    (2, 1, 1, 1),
    (2, 1, 1, 2),
    (2, 1, 2, 0),
    (2, 1, 2, 1),
    (2, 1, 2, 2),
    (2, 2, 0, 0),
    (2, 2, 0, 1),
    (2, 2, 0, 2),
    (2, 2, 1, 0),
    (2, 2, 1, 1),
    (2, 2, 1, 2),
    (2, 2, 2, 0),
    (2, 2, 2, 1),
    (2, 2, 2, 2),
];

struct VlcTable {
    codes: &'static [u32],
    lens: &'static [u8],
}

static SPECTRUM_TABLES: [VlcTable; 11] = [
    VlcTable {
        codes: &SPECTRUM_CODEBOOK1_CODES,
        lens: &SPECTRUM_CODEBOOK1_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK2_CODES,
        lens: &SPECTRUM_CODEBOOK2_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK3_CODES,
        lens: &SPECTRUM_CODEBOOK3_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK4_CODES,
        lens: &SPECTRUM_CODEBOOK4_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK5_CODES,
        lens: &SPECTRUM_CODEBOOK5_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK6_CODES,
        lens: &SPECTRUM_CODEBOOK6_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK7_CODES,
        lens: &SPECTRUM_CODEBOOK7_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK8_CODES,
        lens: &SPECTRUM_CODEBOOK8_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK9_CODES,
        lens: &SPECTRUM_CODEBOOK9_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK10_CODES,
        lens: &SPECTRUM_CODEBOOK10_LENS,
    },
    VlcTable {
        codes: &SPECTRUM_CODEBOOK11_CODES,
        lens: &SPECTRUM_CODEBOOK11_LENS,
    },
];

const ROOT_BITS: u32 = 10;
const ROOT_LEN: usize = 1 << ROOT_BITS;
const JUMP_FLAG: u32 = 0x8000_0000;

/// Single-lookup flat packed `u16` Huffman table for codebooks with `max_code_len <= 12`.
pub struct DirectVlc<const BITS: u32, const LEN: usize> {
    table: Box<[u16; LEN]>,
}

impl<const BITS: u32, const LEN: usize> DirectVlc<BITS, LEN> {
    fn build(codes: &[u32], lens: &[u8], entries: &[u16]) -> Self {
        assert_eq!(1usize << BITS, LEN, "DirectVlc LEN must equal 1 << BITS");
        assert_eq!(codes.len(), lens.len(), "code/len count mismatch");
        assert_eq!(codes.len(), entries.len(), "code/entry count mismatch");

        let mut table = Box::new([0u16; LEN]);
        for ((&code, &len), &entry) in codes.iter().zip(lens.iter()).zip(entries.iter()) {
            let len_u32 = u32::from(len);
            assert!(
                len_u32 > 0 && len_u32 <= BITS,
                "code length {len} exceeds DirectVlc width {BITS}"
            );
            assert_ne!(entry, 0, "DirectVlc entry must be non-zero");
            let pad = BITS - len_u32;
            let base = (code << pad) as usize;
            let count = 1usize << pad;
            table[base..base + count].fill(entry);
        }
        assert!(table.iter().all(|&e| e != 0), "incomplete DirectVlc table");
        Self { table }
    }

    #[inline(always)]
    pub fn lookup(&self, bits: u64) -> u16 {
        self.table[(bits >> (64 - BITS)) as usize]
    }
}

/// Two-level flat packed `u32` Huffman table (10-bit root + exact-width subtables).
pub struct FastVlc {
    root: Box<[u32; ROOT_LEN]>,
    sub: Box<[u32]>,
    max_code_len: u32,
}

impl FastVlc {
    fn build(codes: &[u32], lens: &[u8], payloads: &[u32]) -> Self {
        assert_eq!(codes.len(), lens.len(), "code/len count mismatch");
        assert_eq!(codes.len(), payloads.len(), "code/payload count mismatch");

        let mut max_code_len = 0u32;
        let mut prefix_max_len = [0u8; ROOT_LEN];
        for (&code, &len) in codes.iter().zip(lens.iter()) {
            assert!(len > 0 && len <= 19, "invalid huffman code length {len}");
            max_code_len = max_code_len.max(u32::from(len));
            if u32::from(len) > ROOT_BITS {
                let prefix = (code >> (u32::from(len) - ROOT_BITS)) as usize;
                prefix_max_len[prefix] = prefix_max_len[prefix].max(len);
            }
        }

        let mut root = Box::new([0u32; ROOT_LEN]);
        let mut sub = Vec::new();
        for (prefix, &max_len) in prefix_max_len.iter().enumerate() {
            if u32::from(max_len) > ROOT_BITS {
                let sub_bits = u32::from(max_len) - ROOT_BITS;
                let sub_off = sub.len();
                assert!(sub_off < (1 << 23), "subtable offset overflow");
                sub.resize(sub_off + (1usize << sub_bits), 0);
                root[prefix] = JUMP_FLAG | ((sub_off as u32) << 8) | sub_bits;
            }
        }

        for ((&code, &len), &payload) in codes.iter().zip(lens.iter()).zip(payloads.iter()) {
            assert!(payload < (1 << 23), "payload exceeds 23 bits");
            let entry = (payload << 8) | u32::from(len);
            let len_u32 = u32::from(len);
            if len_u32 <= ROOT_BITS {
                let pad = ROOT_BITS - len_u32;
                let base = (code << pad) as usize;
                let count = 1usize << pad;
                root[base..base + count].fill(entry);
            } else {
                let rem_bits = len_u32 - ROOT_BITS;
                let prefix = (code >> rem_bits) as usize;
                let jump = root[prefix];
                let sub_bits = jump & 0xFF;
                let sub_off = ((jump & 0x7FFF_FF00) >> 8) as usize;
                let sub_code = code & ((1u32 << rem_bits) - 1);
                let pad = sub_bits - rem_bits;
                let base = sub_off + ((sub_code << pad) as usize);
                let count = 1usize << pad;
                sub[base..base + count].fill(entry);
            }
        }

        assert!(
            root.iter().all(|&e| e != 0),
            "incomplete root huffman table"
        );
        assert!(sub.iter().all(|&e| e != 0), "incomplete sub huffman table");

        Self {
            root,
            sub: sub.into_boxed_slice(),
            max_code_len,
        }
    }

    #[inline(always)]
    pub const fn max_code_len(&self) -> u32 {
        self.max_code_len
    }

    /// Looks up `(payload, code_len)` from left-aligned cached `bits`.
    #[inline(always)]
    pub fn lookup(&self, bits: u64) -> (u32, u32) {
        let mut entry = self.root[(bits >> (64 - ROOT_BITS)) as usize];
        if (entry as i32) < 0 {
            let sub_bits = entry & 0xFF;
            let sub_off = ((entry & 0x7FFF_FF00) >> 8) as usize;
            let sub_idx = (bits << ROOT_BITS).wrapping_shr(64u32.wrapping_sub(sub_bits)) as usize;
            entry = self.sub[sub_off.wrapping_add(sub_idx)];
        }
        (entry >> 8, entry & 0xFF)
    }
}

fn build_direct_quad_signed<const BITS: u32, const LEN: usize>(
    table: &VlcTable,
) -> DirectVlc<BITS, LEN> {
    let entries: Vec<u16> = table
        .lens
        .iter()
        .enumerate()
        .map(|(cw, &len)| {
            let (a, b, c, d) = AAC_QUADS[cw];
            let p = u16::from(a) | (u16::from(b) << 2) | (u16::from(c) << 4) | (u16::from(d) << 6);
            (p << 4) | u16::from(len)
        })
        .collect();
    DirectVlc::build(table.codes, table.lens, &entries)
}

fn build_direct_quad_unsigned<const BITS: u32, const LEN: usize>(
    table: &VlcTable,
) -> DirectVlc<BITS, LEN> {
    let entries: Vec<u16> = table
        .lens
        .iter()
        .enumerate()
        .map(|(cw, &len)| {
            let (a, b, c, d) = AAC_QUADS[cw];
            let p = u16::from(a) | (u16::from(b) << 2) | (u16::from(c) << 4) | (u16::from(d) << 6);
            let n_signs =
                u16::from(a != 0) + u16::from(b != 0) + u16::from(c != 0) + u16::from(d != 0);
            let total = u16::from(len) + n_signs;
            assert!(total <= 31, "unsigned quad total bits overflow");
            (p << 8) | (n_signs << 5) | total
        })
        .collect();
    DirectVlc::build(table.codes, table.lens, &entries)
}

fn build_fast_quad_unsigned(table: &VlcTable) -> FastVlc {
    let payloads: Vec<u32> = (0..table.codes.len())
        .map(|cw| {
            let (a, b, c, d) = AAC_QUADS[cw];
            let n_signs =
                u32::from(a != 0) + u32::from(b != 0) + u32::from(c != 0) + u32::from(d != 0);
            u32::from(a)
                | (u32::from(b) << 2)
                | (u32::from(c) << 4)
                | (u32::from(d) << 6)
                | (n_signs << 8)
        })
        .collect();
    FastVlc::build(table.codes, table.lens, &payloads)
}

fn build_direct_pair_signed<const BITS: u32, const LEN: usize, const MOD: usize>(
    table: &VlcTable,
) -> DirectVlc<BITS, LEN> {
    let entries: Vec<u16> = table
        .lens
        .iter()
        .enumerate()
        .map(|(cw, &len)| {
            let a = (cw / MOD) as u16;
            let b = (cw % MOD) as u16;
            (b << 8) | (a << 4) | u16::from(len)
        })
        .collect();
    DirectVlc::build(table.codes, table.lens, &entries)
}

fn build_direct_pair_unsigned<const BITS: u32, const LEN: usize, const MOD: usize>(
    table: &VlcTable,
) -> DirectVlc<BITS, LEN> {
    let entries: Vec<u16> = table
        .lens
        .iter()
        .enumerate()
        .map(|(cw, &len)| {
            let a = (cw / MOD) as u16;
            let b = (cw % MOD) as u16;
            let n_signs = u16::from(a != 0) + u16::from(b != 0);
            let total = u16::from(len) + n_signs;
            assert!(total <= 15, "unsigned pair total bits overflow");
            (b << 12) | (a << 8) | (u16::from(len) << 4) | total
        })
        .collect();
    DirectVlc::build(table.codes, table.lens, &entries)
}

fn build_fast_pair<const MOD: usize>(table: &VlcTable, unsigned: bool) -> FastVlc {
    let payloads: Vec<u32> = (0..table.codes.len())
        .map(|cw| {
            let a = (cw / MOD) as u32;
            let b = (cw % MOD) as u32;
            let mut p = a | (b << 4);
            if unsigned {
                let n_signs = u32::from(a != 0) + u32::from(b != 0);
                p |= n_signs << 8;
            }
            p
        })
        .collect();
    FastVlc::build(table.codes, table.lens, &payloads)
}

fn build_direct_escape(table: &VlcTable) -> DirectVlc<12, 4096> {
    let entries: Vec<u16> = table
        .lens
        .iter()
        .enumerate()
        .map(|(cw, &len)| {
            let a = (cw / 17) as u16;
            let b = (cw % 17) as u16;
            let n_signs = u16::from(a != 0) + u16::from(b != 0);
            let total = u16::from(len) + n_signs;
            assert!(total <= 15, "escape pair total bits overflow");
            (b << 11) | (a << 6) | (n_signs << 4) | total
        })
        .collect();
    DirectVlc::build(table.codes, table.lens, &entries)
}

lazy_static! {
    pub static ref CB1: DirectVlc<11, 2048> = build_direct_quad_signed(&SPECTRUM_TABLES[0]);
    pub static ref CB2: DirectVlc<9, 512> = build_direct_quad_signed(&SPECTRUM_TABLES[1]);
    pub static ref CB3: FastVlc = build_fast_quad_unsigned(&SPECTRUM_TABLES[2]);
    pub static ref CB4: DirectVlc<12, 4096> = build_direct_quad_unsigned(&SPECTRUM_TABLES[3]);
    pub static ref CB5: FastVlc = build_fast_pair::<9>(&SPECTRUM_TABLES[4], false);
    pub static ref CB6: DirectVlc<11, 2048> =
        build_direct_pair_signed::<11, 2048, 9>(&SPECTRUM_TABLES[5]);
    pub static ref CB7: DirectVlc<12, 4096> =
        build_direct_pair_unsigned::<12, 4096, 8>(&SPECTRUM_TABLES[6]);
    pub static ref CB8: DirectVlc<10, 1024> =
        build_direct_pair_unsigned::<10, 1024, 8>(&SPECTRUM_TABLES[7]);
    pub static ref CB9: FastVlc = build_fast_pair::<13>(&SPECTRUM_TABLES[8], true);
    pub static ref CB10: DirectVlc<12, 4096> =
        build_direct_pair_unsigned::<12, 4096, 13>(&SPECTRUM_TABLES[9]);
    pub static ref CB11: DirectVlc<12, 4096> = build_direct_escape(&SPECTRUM_TABLES[10]);
    pub static ref SCALEFACTORS: FastVlc = {
        let payloads: Vec<u32> = (0..SCF_CODEBOOK_CODES.len() as u32).collect();
        FastVlc::build(&SCF_CODEBOOK_CODES, &SCF_CODEBOOK_LENS, &payloads)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn padded_bits(code: u32, len: u8, fill_ones: bool) -> u64 {
        let shift = 64 - u32::from(len);
        let suffix = if fill_ones && shift > 0 {
            (1u64 << shift) - 1
        } else {
            0
        };
        (u64::from(code) << shift) | suffix
    }

    #[test]
    fn all_vlc_tables_roundtrip_every_codeword() {
        for fill_ones in [false, true] {
            for (cw, (&code, &len)) in SPECTRUM_TABLES[0]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[0].lens.iter())
                .enumerate()
            {
                let e = u32::from(CB1.lookup(padded_bits(code, len, fill_ones)));
                assert_eq!(e & 0xF, u32::from(len));
                let p = (e >> 4) as usize;
                let (a, b, c, d) = AAC_QUADS[cw];
                assert_eq!(
                    (p & 3, (p >> 2) & 3, (p >> 4) & 3, (p >> 6) & 3),
                    (a.into(), b.into(), c.into(), d.into())
                );
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[1]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[1].lens.iter())
                .enumerate()
            {
                let e = u32::from(CB2.lookup(padded_bits(code, len, fill_ones)));
                assert_eq!(e & 0xF, u32::from(len));
                let p = (e >> 4) as usize;
                let (a, b, c, d) = AAC_QUADS[cw];
                assert_eq!(
                    (p & 3, (p >> 2) & 3, (p >> 4) & 3, (p >> 6) & 3),
                    (a.into(), b.into(), c.into(), d.into())
                );
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[2]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[2].lens.iter())
                .enumerate()
            {
                let (payload, got_len) = CB3.lookup(padded_bits(code, len, fill_ones));
                assert_eq!(got_len, u32::from(len));
                let (a, b, c, d) = AAC_QUADS[cw];
                let exp_signs =
                    u32::from(a != 0) + u32::from(b != 0) + u32::from(c != 0) + u32::from(d != 0);
                assert_eq!(payload >> 8, exp_signs);
                let p = payload as usize;
                assert_eq!(
                    (p & 3, (p >> 2) & 3, (p >> 4) & 3, (p >> 6) & 3),
                    (a.into(), b.into(), c.into(), d.into())
                );
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[3]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[3].lens.iter())
                .enumerate()
            {
                let e = u32::from(CB4.lookup(padded_bits(code, len, fill_ones)));
                let (a, b, c, d) = AAC_QUADS[cw];
                let exp_signs =
                    u32::from(a != 0) + u32::from(b != 0) + u32::from(c != 0) + u32::from(d != 0);
                assert_eq!(e & 0x1F, u32::from(len) + exp_signs);
                assert_eq!((e >> 5) & 7, exp_signs);
                let p = (e >> 8) as usize;
                assert_eq!(
                    (p & 3, (p >> 2) & 3, (p >> 4) & 3, (p >> 6) & 3),
                    (a.into(), b.into(), c.into(), d.into())
                );
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[4]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[4].lens.iter())
                .enumerate()
            {
                let (payload, got_len) = CB5.lookup(padded_bits(code, len, fill_ones));
                assert_eq!(got_len, u32::from(len));
                assert_eq!(
                    (payload & 15, (payload >> 4) & 15),
                    ((cw / 9) as u32, (cw % 9) as u32)
                );
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[5]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[5].lens.iter())
                .enumerate()
            {
                let e = u32::from(CB6.lookup(padded_bits(code, len, fill_ones)));
                assert_eq!(e & 0xF, u32::from(len));
                assert_eq!(
                    ((e >> 4) & 15, (e >> 8) & 15),
                    ((cw / 9) as u32, (cw % 9) as u32)
                );
            }
            for (cb_idx, modulus) in [(6usize, 8usize), (7, 8), (9, 13)] {
                for (cw, (&code, &len)) in SPECTRUM_TABLES[cb_idx]
                    .codes
                    .iter()
                    .zip(SPECTRUM_TABLES[cb_idx].lens.iter())
                    .enumerate()
                {
                    let bits = padded_bits(code, len, fill_ones);
                    let e = match cb_idx {
                        6 => u32::from(CB7.lookup(bits)),
                        7 => u32::from(CB8.lookup(bits)),
                        9 => u32::from(CB10.lookup(bits)),
                        _ => unreachable!(),
                    };
                    let a = (cw / modulus) as u32;
                    let b = (cw % modulus) as u32;
                    let exp_signs = u32::from(a != 0) + u32::from(b != 0);
                    assert_eq!(e & 0xF, u32::from(len) + exp_signs);
                    assert_eq!((e >> 4) & 0xF, u32::from(len));
                    assert_eq!(((e >> 8) & 15, e >> 12), (a, b));
                }
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[8]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[8].lens.iter())
                .enumerate()
            {
                let (payload, got_len) = CB9.lookup(padded_bits(code, len, fill_ones));
                assert_eq!(got_len, u32::from(len));
                let a = (cw / 13) as u32;
                let b = (cw % 13) as u32;
                assert_eq!(payload >> 8, u32::from(a != 0) + u32::from(b != 0));
                assert_eq!((payload & 15, (payload >> 4) & 15), (a, b));
            }
            for (cw, (&code, &len)) in SPECTRUM_TABLES[10]
                .codes
                .iter()
                .zip(SPECTRUM_TABLES[10].lens.iter())
                .enumerate()
            {
                let e = u32::from(CB11.lookup(padded_bits(code, len, fill_ones)));
                let a = (cw / 17) as u32;
                let b = (cw % 17) as u32;
                let exp_signs = u32::from(a != 0) + u32::from(b != 0);
                assert_eq!(e & 0xF, u32::from(len) + exp_signs);
                assert_eq!((e >> 4) & 3, exp_signs);
                assert_eq!(((e >> 6) & 31, e >> 11), (a, b));
            }
            for (cw, (&code, &len)) in SCF_CODEBOOK_CODES
                .iter()
                .zip(SCF_CODEBOOK_LENS.iter())
                .enumerate()
            {
                let (val, got_len) = SCALEFACTORS.lookup(padded_bits(code, len, fill_ones));
                assert_eq!((val, got_len), (cw as u32, u32::from(len)));
            }
        }
    }
}
