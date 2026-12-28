//! Pure-Rust media muxer: joins MP4/fMP4 tracks (YouTube adaptive, DASH, fMP4 HLS)
//! and MPEG-TS / ADTS AAC segments (HLS) into standard fast-start MP4/M4A files,
//! with zero external ffmpeg dependency. Also includes pure-Rust AES-128-CBC for
//! encrypted HLS segments.

use anyhow::{anyhow, bail, Context, Result};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

// ============================================================================
// Pure-Rust AES-128-CBC (FIPS-197) + PKCS#7 unpadding for HLS EXT-X-KEY
// ============================================================================

#[rustfmt::skip]
const SBOX: [u8; 256] = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
];

#[rustfmt::skip]
const INV_SBOX: [u8; 256] = [
    0x52,0x09,0x6a,0xd5,0x30,0x36,0xa5,0x38,0xbf,0x40,0xa3,0x9e,0x81,0xf3,0xd7,0xfb,
    0x7c,0xe3,0x39,0x82,0x9b,0x2f,0xff,0x87,0x34,0x8e,0x43,0x44,0xc4,0xde,0xe9,0xcb,
    0x54,0x7b,0x94,0x32,0xa6,0xc2,0x23,0x3d,0xee,0x4c,0x95,0x0b,0x42,0xfa,0xc3,0x4e,
    0x08,0x2e,0xa1,0x66,0x28,0xd9,0x24,0xb2,0x76,0x5b,0xa2,0x49,0x6d,0x8b,0xd1,0x25,
    0x72,0xf8,0xf6,0x64,0x86,0x68,0x98,0x16,0xd4,0xa4,0x5c,0xcc,0x5d,0x65,0xb6,0x92,
    0x6c,0x70,0x48,0x50,0xfd,0xed,0xb9,0xda,0x5e,0x15,0x46,0x57,0xa7,0x8d,0x9d,0x84,
    0x90,0xd8,0xab,0x00,0x8c,0xbc,0xd3,0x0a,0xf7,0xe4,0x58,0x05,0xb8,0xb3,0x45,0x06,
    0xd0,0x2c,0x1e,0x8f,0xca,0x3f,0x0f,0x02,0xc1,0xaf,0xbd,0x03,0x01,0x13,0x8a,0x6b,
    0x3a,0x91,0x11,0x41,0x4f,0x67,0xdc,0xea,0x97,0xf2,0xcf,0xce,0xf0,0xb4,0xe6,0x73,
    0x96,0xac,0x74,0x22,0xe7,0xad,0x35,0x85,0xe2,0xf9,0x37,0xe8,0x1c,0x75,0xdf,0x6e,
    0x47,0xf1,0x1a,0x71,0x1d,0x29,0xc5,0x89,0x6f,0xb7,0x62,0x0e,0xaa,0x18,0xbe,0x1b,
    0xfc,0x56,0x3e,0x4b,0xc6,0xd2,0x79,0x20,0x9a,0xdb,0xc0,0xfe,0x78,0xcd,0x5a,0xf4,
    0x1f,0xdd,0xa8,0x33,0x88,0x07,0xc7,0x31,0xb1,0x12,0x10,0x59,0x27,0x80,0xec,0x5f,
    0x60,0x51,0x7f,0xa9,0x19,0xb5,0x4a,0x0d,0x2d,0xe5,0x7a,0x9f,0x93,0xc9,0x9c,0xef,
    0xa0,0xe0,0x3b,0x4d,0xae,0x2a,0xf5,0xb0,0xc8,0xeb,0xbb,0x3c,0x83,0x53,0x99,0x61,
    0x17,0x2b,0x04,0x7e,0xba,0x77,0xd6,0x26,0xe1,0x69,0x14,0x63,0x55,0x21,0x0c,0x7d,
];

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if x & 0x80 != 0 { 0x1b } else { 0 })
}

#[inline]
fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut w = [[0u8; 4]; 44];
    for i in 0..4 {
        w[i] = [key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]];
    }
    for i in 4..44 {
        let mut t = w[i - 1];
        if i % 4 == 0 {
            t = [
                SBOX[t[1] as usize] ^ RCON[i / 4 - 1],
                SBOX[t[2] as usize],
                SBOX[t[3] as usize],
                SBOX[t[0] as usize],
            ];
        }
        w[i] = [
            w[i - 4][0] ^ t[0],
            w[i - 4][1] ^ t[1],
            w[i - 4][2] ^ t[2],
            w[i - 4][3] ^ t[3],
        ];
    }
    let mut rks = [[0u8; 16]; 11];
    for r in 0..11 {
        for c in 0..4 {
            rks[r][4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
        }
    }
    rks
}

fn aes128_decrypt_block(block: &[u8; 16], rks: &[[u8; 16]; 11]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= rks[10][i];
    }
    for round in (1..10).rev() {
        // InvShiftRows (column-major state)
        let t1 = s[13];
        s[13] = s[9];
        s[9] = s[5];
        s[5] = s[1];
        s[1] = t1;
        s.swap(2, 10);
        s.swap(6, 14);
        let t3 = s[3];
        s[3] = s[7];
        s[7] = s[11];
        s[11] = s[15];
        s[15] = t3;
        // InvSubBytes + AddRoundKey
        for i in 0..16 {
            s[i] = INV_SBOX[s[i] as usize] ^ rks[round][i];
        }
        // InvMixColumns
        for c in 0..4 {
            let i = 4 * c;
            let (s0, s1, s2, s3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            s[i] = gmul(s0, 14) ^ gmul(s1, 11) ^ gmul(s2, 13) ^ gmul(s3, 9);
            s[i + 1] = gmul(s0, 9) ^ gmul(s1, 14) ^ gmul(s2, 11) ^ gmul(s3, 13);
            s[i + 2] = gmul(s0, 13) ^ gmul(s1, 9) ^ gmul(s2, 14) ^ gmul(s3, 11);
            s[i + 3] = gmul(s0, 11) ^ gmul(s1, 13) ^ gmul(s2, 9) ^ gmul(s3, 14);
        }
    }
    // Final round (no InvMixColumns)
    let t1 = s[13];
    s[13] = s[9];
    s[9] = s[5];
    s[5] = s[1];
    s[1] = t1;
    s.swap(2, 10);
    s.swap(6, 14);
    let t3 = s[3];
    s[3] = s[7];
    s[7] = s[11];
    s[11] = s[15];
    s[15] = t3;
    for i in 0..16 {
        s[i] = INV_SBOX[s[i] as usize] ^ rks[0][i];
    }
    s
}

#[cfg(test)]
pub(crate) fn aes128_cbc_encrypt_test(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let rks = aes128_expand_key(key);
    let pad = 16 - (data.len() % 16);
    let mut padded = data.to_vec();
    padded.extend(std::iter::repeat(pad as u8).take(pad));
    let mut cipher = Vec::with_capacity(padded.len());
    let mut prev = *iv;
    for chunk in padded.chunks_exact(16) {
        let mut blk = [0u8; 16];
        for i in 0..16 {
            blk[i] = chunk[i] ^ prev[i];
        }
        let enc = aes128_encrypt_block(&blk, &rks);
        cipher.extend_from_slice(&enc);
        prev = enc;
    }
    cipher
}

#[cfg(test)]
fn aes128_encrypt_block(block: &[u8; 16], rks: &[[u8; 16]; 11]) -> [u8; 16] {
    let mut s = *block;
    for i in 0..16 {
        s[i] ^= rks[0][i];
    }
    for round in 1..10 {
        for i in 0..16 {
            s[i] = SBOX[s[i] as usize];
        }
        let t1 = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t1;
        s.swap(2, 10);
        s.swap(6, 14);
        let t3 = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t3;
        for c in 0..4 {
            let i = 4 * c;
            let (s0, s1, s2, s3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            s[i] = gmul(s0, 2) ^ gmul(s1, 3) ^ s2 ^ s3;
            s[i + 1] = s0 ^ gmul(s1, 2) ^ gmul(s2, 3) ^ s3;
            s[i + 2] = s0 ^ s1 ^ gmul(s2, 2) ^ gmul(s3, 3);
            s[i + 3] = gmul(s0, 3) ^ s1 ^ s2 ^ gmul(s3, 2);
        }
        for i in 0..16 {
            s[i] ^= rks[round][i];
        }
    }
    for i in 0..16 {
        s[i] = SBOX[s[i] as usize];
    }
    let t1 = s[1];
    s[1] = s[5];
    s[5] = s[9];
    s[9] = s[13];
    s[13] = t1;
    s.swap(2, 10);
    s.swap(6, 14);
    let t3 = s[15];
    s[15] = s[11];
    s[11] = s[7];
    s[7] = s[3];
    s[3] = t3;
    for i in 0..16 {
        s[i] ^= rks[10][i];
    }
    s
}

/// Decrypt AES-128-CBC ciphertext with PKCS#7 padding removal.
pub fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        bail!("AES-128 encrypted segment has invalid length ({})", data.len());
    }
    let rks = aes128_expand_key(key);
    let mut out = vec![0u8; data.len()];
    let mut prev = *iv;
    for (chunk_in, chunk_out) in data.chunks_exact(16).zip(out.chunks_exact_mut(16)) {
        let mut blk = [0u8; 16];
        blk.copy_from_slice(chunk_in);
        let dec = aes128_decrypt_block(&blk, &rks);
        for i in 0..16 {
            chunk_out[i] = dec[i] ^ prev[i];
        }
        prev = blk;
    }
    let pad = *out.last().unwrap() as usize;
    if pad >= 1 && pad <= 16 && out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
        out.truncate(out.len() - pad);
    }
    Ok(out)
}

// ============================================================================
// Core Muxer Data Structures
// ============================================================================

#[derive(Clone, Debug)]
pub struct MuxSample {
    pub file_idx: usize,
    pub offset: u64,
    pub size: u32,
    pub duration: u32,
    pub cto: i32,
    pub is_sync: bool,
}

#[derive(Clone, Debug)]
pub struct EditEntry {
    pub segment_duration: u64,
    pub media_time: i64,
    pub media_rate_int: i16,
    pub media_rate_frac: i16,
}

#[derive(Clone, Debug)]
pub struct MuxTrack {
    pub handler: [u8; 4], // *b"vide" or *b"soun"
    pub timescale: u32,
    pub language: u16,
    pub width: u32,  // 16.16 fixed-point
    pub height: u32, // 16.16 fixed-point
    pub stsd_box: Vec<u8>,
    pub source_mvhd_timescale: u32,
    pub edits: Vec<EditEntry>,
    pub samples: Vec<MuxSample>,
}

/// Manages source backing files referenced by `MuxSample.file_idx`.
pub struct SourcePool {
    pub paths: Vec<PathBuf>,
}

impl SourcePool {
    pub fn new() -> Self {
        SourcePool { paths: Vec::new() }
    }
    pub fn add(&mut self, path: PathBuf) -> usize {
        let idx = self.paths.len();
        self.paths.push(path);
        idx
    }
}

// ============================================================================
// ISO BMFF (MP4 + fMP4) Demuxer
// ============================================================================

#[inline]
fn be_u16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
#[inline]
fn be_i16(b: &[u8]) -> i16 {
    i16::from_be_bytes([b[0], b[1]])
}
#[inline]
fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
#[inline]
fn be_i32(b: &[u8]) -> i32 {
    i32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
#[inline]
fn be_u64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}
#[inline]
fn be_i64(b: &[u8]) -> i64 {
    i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

#[derive(Clone, Copy, Debug)]
struct BoxRef {
    kind: [u8; 4],
    start: u64,
    payload_start: u64,
    end: u64,
}

fn read_box_at(f: &mut File, pos: u64, limit: u64) -> Result<Option<BoxRef>> {
    if pos + 8 > limit {
        return Ok(None);
    }
    f.seek(SeekFrom::Start(pos))?;
    let mut hdr = [0u8; 8];
    f.read_exact(&mut hdr)?;
    let size32 = be_u32(&hdr[0..4]) as u64;
    let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (mut header_len, end) = if size32 == 1 {
        if pos + 16 > limit {
            return Ok(None);
        }
        let mut ext = [0u8; 8];
        f.read_exact(&mut ext)?;
        let size64 = be_u64(&ext);
        if size64 < 16 || pos.saturating_add(size64) > limit {
            return Ok(None);
        }
        (16u64, pos + size64)
    } else if size32 == 0 {
        (8u64, limit)
    } else {
        if size32 < 8 || pos.saturating_add(size32) > limit {
            return Ok(None);
        }
        (8u64, pos + size32)
    };
    if kind == *b"uuid" {
        if pos + header_len + 16 > end {
            return Ok(None);
        }
        header_len += 16;
    }
    Ok(Some(BoxRef { kind, start: pos, payload_start: pos + header_len, end }))
}

fn read_slice(f: &mut File, start: u64, len: usize) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

struct ChildIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ChildIter<'a> {
    fn new(data: &'a [u8]) -> Self {
        ChildIter { data, pos: 0 }
    }
}

impl<'a> Iterator for ChildIter<'a> {
    type Item = ([u8; 4], &'a [u8], &'a [u8]); // (kind, full_box_bytes, payload_bytes)
    fn next(&mut self) -> Option<Self::Item> {
        if self.pos + 8 > self.data.len() {
            return None;
        }
        let start = self.pos;
        let size32 = be_u32(&self.data[start..start + 4]) as usize;
        let kind = [self.data[start + 4], self.data[start + 5], self.data[start + 6], self.data[start + 7]];
        let (hdr_len, end) = if size32 == 1 {
            if start + 16 > self.data.len() {
                return None;
            }
            let size64 = be_u64(&self.data[start + 8..start + 16]) as usize;
            if size64 < 16 || start + size64 > self.data.len() {
                return None;
            }
            (16, start + size64)
        } else if size32 == 0 {
            (8, self.data.len())
        } else {
            if size32 < 8 || start + size32 > self.data.len() {
                return None;
            }
            (8, start + size32)
        };
        let mut payload_off = start + hdr_len;
        if kind == *b"uuid" {
            if payload_off + 16 > end {
                return None;
            }
            payload_off += 16;
        }
        self.pos = end;
        Some((kind, &self.data[start..end], &self.data[payload_off..end]))
    }
}

#[derive(Default, Clone, Copy)]
struct TrexDefaults {
    default_sample_duration: u32,
    default_sample_size: u32,
    default_sample_flags: u32,
}

fn check_stsd_drm(stsd_payload: &[u8]) -> Result<()> {
    // FullBox: version(1) + flags(3) + entry_count(4) = 8 bytes
    if stsd_payload.len() < 16 {
        return Ok(());
    }
    let entry_type = &stsd_payload[12..16];
    if entry_type == b"encv" || entry_type == b"enca" {
        bail!("This video stream is DRM-protected (encrypted) and cannot be saved");
    }
    Ok(())
}

/// Parses an ISO BMFF init/media file (and optional extra `.m4s` segment files) into tracks.
/// Works for regular MP4, single-file fMP4, and multi-segment DASH/HLS fMP4!
pub fn demux_mp4_sequence(pool: &mut SourcePool, files: &[PathBuf]) -> Result<Vec<MuxTrack>> {
    if files.is_empty() {
        bail!("No MP4 files to demux");
    }
    let mut mvhd_timescale: u32 = 1000;
    let mut trex_map: HashMap<u32, TrexDefaults> = HashMap::new();
    let mut tracks_by_id: HashMap<u32, MuxTrack> = HashMap::new();
    let mut track_order: Vec<u32> = Vec::new();

    for path in files {
        let file_idx = pool.add(path.clone());
        let mut f = File::open(path).with_context(|| format!("Opening {}", path.display()))?;
        let file_len = f.metadata()?.len();
        let mut pos = 0u64;

        while let Some(bx) = read_box_at(&mut f, pos, file_len)? {
            pos = bx.end;
            if bx.kind == *b"moov" {
                let len = (bx.end - bx.payload_start) as usize;
                if len > 128 * 1024 * 1024 {
                    bail!("MP4 moov box too large ({len} bytes)");
                }
                let data = read_slice(&mut f, bx.payload_start, len)?;
                parse_moov(&data, file_idx, &mut mvhd_timescale, &mut trex_map, &mut tracks_by_id, &mut track_order)?;
            } else if bx.kind == *b"moof" {
                let len = (bx.end - bx.payload_start) as usize;
                if len > 64 * 1024 * 1024 {
                    bail!("MP4 moof box too large ({len} bytes)");
                }
                let data = read_slice(&mut f, bx.payload_start, len)?;
                parse_moof(&data, bx.start, file_idx, &trex_map, &mut tracks_by_id)?;
            }
        }
    }

    let mut out = Vec::new();
    for tid in track_order {
        if let Some(t) = tracks_by_id.remove(&tid) {
            if !t.samples.is_empty() {
                out.push(t);
            }
        }
    }
    if out.is_empty() {
        bail!("No playable video or audio samples found in MP4 stream");
    }
    Ok(out)
}

fn parse_moov(
    moov: &[u8],
    file_idx: usize,
    mvhd_timescale: &mut u32,
    trex_map: &mut HashMap<u32, TrexDefaults>,
    tracks_by_id: &mut HashMap<u32, MuxTrack>,
    track_order: &mut Vec<u32>,
) -> Result<()> {
    // Pass 1: mvhd and mvex/trex
    for (kind, _, payload) in ChildIter::new(moov) {
        if kind == *b"mvhd" && payload.len() >= 20 {
            let ver = payload[0];
            if ver == 0 && payload.len() >= 20 {
                *mvhd_timescale = be_u32(&payload[12..16]).max(1);
            } else if ver == 1 && payload.len() >= 28 {
                *mvhd_timescale = be_u32(&payload[20..24]).max(1);
            }
        } else if kind == *b"mvex" {
            for (mk, _, mp) in ChildIter::new(payload) {
                if mk == *b"trex" && mp.len() >= 24 {
                    let tid = be_u32(&mp[4..8]);
                    trex_map.insert(
                        tid,
                        TrexDefaults {
                            default_sample_duration: be_u32(&mp[12..16]),
                            default_sample_size: be_u32(&mp[16..20]),
                            default_sample_flags: be_u32(&mp[20..24]),
                        },
                    );
                }
            }
        }
    }

    // Pass 2: traks
    for (kind, _, payload) in ChildIter::new(moov) {
        if kind != *b"trak" {
            continue;
        }
        let mut tid = 0u32;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut edits = Vec::new();
        let mut handler = [0u8; 4];
        let mut timescale = 1000u32;
        let mut language = 0x55C4u16; // "und"
        let mut stsd_box = Vec::new();
        let mut stts: Vec<(u32, u32)> = Vec::new();
        let mut ctts: Vec<(u32, i32)> = Vec::new();
        let mut stss: Option<HashSet<u32>> = None;
        let mut stsc: Vec<(u32, u32)> = Vec::new();
        let mut stsz_const = 0u32;
        let mut stsz_count = 0u32;
        let mut stsz_sizes: Vec<u32> = Vec::new();
        let mut chunk_offsets: Vec<u64> = Vec::new();

        for (tk, _, tp) in ChildIter::new(payload) {
            if tk == *b"tkhd" && tp.len() >= 84 {
                let ver = tp[0];
                if ver == 0 && tp.len() >= 84 {
                    tid = be_u32(&tp[12..16]);
                    width = be_u32(&tp[76..80]);
                    height = be_u32(&tp[80..84]);
                } else if ver == 1 && tp.len() >= 96 {
                    tid = be_u32(&tp[20..24]);
                    width = be_u32(&tp[88..92]);
                    height = be_u32(&tp[92..96]);
                }
            } else if tk == *b"edts" {
                for (ek, _, ep) in ChildIter::new(tp) {
                    if ek == *b"elst" && ep.len() >= 8 {
                        let ver = ep[0];
                        let count = be_u32(&ep[4..8]) as usize;
                        let mut p = 8;
                        for _ in 0..count {
                            if ver == 0 && p + 12 <= ep.len() {
                                edits.push(EditEntry {
                                    segment_duration: be_u32(&ep[p..p + 4]) as u64,
                                    media_time: be_i32(&ep[p + 4..p + 8]) as i64,
                                    media_rate_int: be_i16(&ep[p + 8..p + 10]),
                                    media_rate_frac: be_i16(&ep[p + 10..p + 12]),
                                });
                                p += 12;
                            } else if ver == 1 && p + 20 <= ep.len() {
                                edits.push(EditEntry {
                                    segment_duration: be_u64(&ep[p..p + 8]),
                                    media_time: be_i64(&ep[p + 8..p + 16]),
                                    media_rate_int: be_i16(&ep[p + 16..p + 18]),
                                    media_rate_frac: be_i16(&ep[p + 18..p + 20]),
                                });
                                p += 20;
                            }
                        }
                    }
                }
            } else if tk == *b"mdia" {
                for (mk, _, mp) in ChildIter::new(tp) {
                    if mk == *b"mdhd" {
                        let ver = mp.first().copied().unwrap_or(0);
                        if ver == 0 && mp.len() >= 22 {
                            timescale = be_u32(&mp[12..16]).max(1);
                            language = be_u16(&mp[20..22]);
                        } else if ver == 1 && mp.len() >= 34 {
                            timescale = be_u32(&mp[20..24]).max(1);
                            language = be_u16(&mp[32..34]);
                        }
                    } else if mk == *b"hdlr" && mp.len() >= 12 {
                        handler.copy_from_slice(&mp[8..12]);
                    } else if mk == *b"minf" {
                        for (ik, _, ip) in ChildIter::new(mp) {
                            if ik != *b"stbl" {
                                continue;
                            }
                            for (sk, sfull, sp) in ChildIter::new(ip) {
                                match &sk {
                                    b"stsd" => {
                                        check_stsd_drm(sp)?;
                                        stsd_box = sfull.to_vec();
                                    }
                                    b"stts" if sp.len() >= 8 => {
                                        let n = be_u32(&sp[4..8]) as usize;
                                        for i in 0..n {
                                            let o = 8 + i * 8;
                                            if o + 8 <= sp.len() {
                                                stts.push((be_u32(&sp[o..o + 4]), be_u32(&sp[o + 4..o + 8])));
                                            }
                                        }
                                    }
                                    b"ctts" if sp.len() >= 8 => {
                                        let ver = sp[0];
                                        let n = be_u32(&sp[4..8]) as usize;
                                        for i in 0..n {
                                            let o = 8 + i * 8;
                                            if o + 8 <= sp.len() {
                                                let cnt = be_u32(&sp[o..o + 4]);
                                                let off = if ver == 0 {
                                                    be_u32(&sp[o + 4..o + 8]) as i32
                                                } else {
                                                    be_i32(&sp[o + 4..o + 8])
                                                };
                                                ctts.push((cnt, off));
                                            }
                                        }
                                    }
                                    b"stss" if sp.len() >= 8 => {
                                        let n = be_u32(&sp[4..8]) as usize;
                                        let mut set = HashSet::with_capacity(n);
                                        for i in 0..n {
                                            let o = 8 + i * 4;
                                            if o + 4 <= sp.len() {
                                                set.insert(be_u32(&sp[o..o + 4]));
                                            }
                                        }
                                        stss = Some(set);
                                    }
                                    b"stsc" if sp.len() >= 8 => {
                                        let n = be_u32(&sp[4..8]) as usize;
                                        for i in 0..n {
                                            let o = 8 + i * 12;
                                            if o + 12 <= sp.len() {
                                                stsc.push((be_u32(&sp[o..o + 4]), be_u32(&sp[o + 4..o + 8])));
                                            }
                                        }
                                    }
                                    b"stsz" if sp.len() >= 12 => {
                                        stsz_const = be_u32(&sp[4..8]);
                                        stsz_count = be_u32(&sp[8..12]);
                                        if stsz_const == 0 {
                                            stsz_sizes.reserve(stsz_count as usize);
                                            for i in 0..(stsz_count as usize) {
                                                let o = 12 + i * 4;
                                                if o + 4 <= sp.len() {
                                                    stsz_sizes.push(be_u32(&sp[o..o + 4]));
                                                }
                                            }
                                        }
                                    }
                                    b"stco" if sp.len() >= 8 => {
                                        let n = be_u32(&sp[4..8]) as usize;
                                        chunk_offsets.reserve(n);
                                        for i in 0..n {
                                            let o = 8 + i * 4;
                                            if o + 4 <= sp.len() {
                                                chunk_offsets.push(be_u32(&sp[o..o + 4]) as u64);
                                            }
                                        }
                                    }
                                    b"co64" if sp.len() >= 8 => {
                                        let n = be_u32(&sp[4..8]) as usize;
                                        chunk_offsets.reserve(n);
                                        for i in 0..n {
                                            let o = 8 + i * 8;
                                            if o + 8 <= sp.len() {
                                                chunk_offsets.push(be_u64(&sp[o..o + 8]));
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }

        if (handler != *b"vide" && handler != *b"soun") || stsd_box.is_empty() || tid == 0 {
            continue;
        }

        // Expand non-fragmented sample table if present
        let mut samples = Vec::new();
        if stsz_count > 0 && !chunk_offsets.is_empty() && !stsc.is_empty() {
            let total = stsz_count as usize;
            samples.reserve(total);

            // Expand stts durations
            let mut durs = Vec::with_capacity(total);
            for (cnt, delta) in &stts {
                for _ in 0..*cnt {
                    if durs.len() >= total {
                        break;
                    }
                    durs.push(*delta);
                }
            }
            while durs.len() < total {
                durs.push(durs.last().copied().unwrap_or(1));
            }

            // Expand ctts composition offsets
            let mut ctos = Vec::new();
            if !ctts.is_empty() {
                ctos.reserve(total);
                for (cnt, off) in &ctts {
                    for _ in 0..*cnt {
                        if ctos.len() >= total {
                            break;
                        }
                        ctos.push(*off);
                    }
                }
            }

            let mut sample_idx = 0usize;
            for (chunk_i, &chunk_off) in chunk_offsets.iter().enumerate() {
                let chunk_num = (chunk_i + 1) as u32;
                // Find active stsc entry
                let spc = stsc
                    .iter()
                    .rev()
                    .find(|(first, _)| *first <= chunk_num)
                    .map(|(_, s)| *s)
                    .unwrap_or(0);
                let mut cur = chunk_off;
                for _ in 0..spc {
                    if sample_idx >= total {
                        break;
                    }
                    let size = if stsz_const != 0 {
                        stsz_const
                    } else {
                        stsz_sizes.get(sample_idx).copied().unwrap_or(0)
                    };
                    let is_sync = if handler == *b"soun" {
                        true
                    } else {
                        stss.as_ref().map_or(true, |set| set.contains(&((sample_idx + 1) as u32)))
                    };
                    samples.push(MuxSample {
                        file_idx,
                        offset: cur,
                        size,
                        duration: durs[sample_idx],
                        cto: ctos.get(sample_idx).copied().unwrap_or(0),
                        is_sync,
                    });
                    cur += size as u64;
                    sample_idx += 1;
                }
            }
        }

        if let Some(existing) = tracks_by_id.get_mut(&tid) {
            existing.samples.extend(samples);
        } else {
            track_order.push(tid);
            tracks_by_id.insert(
                tid,
                MuxTrack {
                    handler,
                    timescale,
                    language,
                    width,
                    height,
                    stsd_box,
                    source_mvhd_timescale: *mvhd_timescale,
                    edits,
                    samples,
                },
            );
        }
    }
    Ok(())
}

fn parse_moof(
    moof: &[u8],
    moof_start: u64,
    file_idx: usize,
    trex_map: &HashMap<u32, TrexDefaults>,
    tracks_by_id: &mut HashMap<u32, MuxTrack>,
) -> Result<()> {
    let mut implicit_data_pos = moof_start;
    for (kind, _, traf) in ChildIter::new(moof) {
        if kind != *b"traf" {
            continue;
        }
        let mut tid = 0u32;
        let mut base_data_offset: Option<u64> = None;
        let mut default_base_is_moof = false;
        let mut def_dur: Option<u32> = None;
        let mut def_size: Option<u32> = None;
        let mut def_flags: Option<u32> = None;

        // First find tfhd
        for (tk, _, tp) in ChildIter::new(traf) {
            if tk == *b"tfhd" && tp.len() >= 8 {
                let flags = ((tp[1] as u32) << 16) | ((tp[2] as u32) << 8) | (tp[3] as u32);
                tid = be_u32(&tp[4..8]);
                let mut p = 8;
                if flags & 0x000001 != 0 && p + 8 <= tp.len() {
                    base_data_offset = Some(be_u64(&tp[p..p + 8]));
                    p += 8;
                }
                if flags & 0x000002 != 0 && p + 4 <= tp.len() {
                    p += 4; // sample_description_index
                }
                if flags & 0x000008 != 0 && p + 4 <= tp.len() {
                    def_dur = Some(be_u32(&tp[p..p + 4]));
                    p += 4;
                }
                if flags & 0x000010 != 0 && p + 4 <= tp.len() {
                    def_size = Some(be_u32(&tp[p..p + 4]));
                    p += 4;
                }
                if flags & 0x000020 != 0 && p + 4 <= tp.len() {
                    def_flags = Some(be_u32(&tp[p..p + 4]));
                }
                default_base_is_moof = flags & 0x020000 != 0;
            }
        }
        let Some(track) = tracks_by_id.get_mut(&tid) else { continue };
        let trex = trex_map.get(&tid).copied().unwrap_or_default();
        let d_dur = def_dur.unwrap_or(trex.default_sample_duration);
        let d_size = def_size.unwrap_or(trex.default_sample_size);
        let d_flags = def_flags.unwrap_or(trex.default_sample_flags);

        let base = if let Some(b) = base_data_offset {
            b
        } else if default_base_is_moof {
            moof_start
        } else {
            implicit_data_pos
        };
        let mut cursor = base;

        for (tk, _, tp) in ChildIter::new(traf) {
            if tk != *b"trun" || tp.len() < 8 {
                continue;
            }
            let ver = tp[0];
            let flags = ((tp[1] as u32) << 16) | ((tp[2] as u32) << 8) | (tp[3] as u32);
            let count = be_u32(&tp[4..8]) as usize;
            let mut p = 8;
            if flags & 0x000001 != 0 && p + 4 <= tp.len() {
                let rel = be_i32(&tp[p..p + 4]) as i64;
                cursor = (base as i64 + rel).max(0) as u64;
                p += 4;
            }
            let first_sample_flags = if flags & 0x000004 != 0 && p + 4 <= tp.len() {
                let v = be_u32(&tp[p..p + 4]);
                p += 4;
                Some(v)
            } else {
                None
            };

            track.samples.reserve(count);
            for i in 0..count {
                let duration = if flags & 0x000100 != 0 && p + 4 <= tp.len() {
                    let v = be_u32(&tp[p..p + 4]);
                    p += 4;
                    v
                } else {
                    d_dur
                };
                let size = if flags & 0x000200 != 0 && p + 4 <= tp.len() {
                    let v = be_u32(&tp[p..p + 4]);
                    p += 4;
                    v
                } else {
                    d_size
                };
                let sflags = if flags & 0x000400 != 0 && p + 4 <= tp.len() {
                    let v = be_u32(&tp[p..p + 4]);
                    p += 4;
                    v
                } else if i == 0 {
                    first_sample_flags.unwrap_or(d_flags)
                } else {
                    d_flags
                };
                let cto = if flags & 0x000800 != 0 && p + 4 <= tp.len() {
                    let v = if ver == 0 {
                        be_u32(&tp[p..p + 4]) as i32
                    } else {
                        be_i32(&tp[p..p + 4])
                    };
                    p += 4;
                    v
                } else {
                    0
                };
                let is_sync = if track.handler == *b"soun" {
                    true
                } else {
                    (sflags & 0x0001_0000) == 0
                };
                track.samples.push(MuxSample {
                    file_idx,
                    offset: cursor,
                    size,
                    duration,
                    cto,
                    is_sync,
                });
                cursor += size as u64;
            }
        }
        implicit_data_pos = cursor;
    }
    Ok(())
}

// ============================================================================
// MPEG-TS & Raw ADTS AAC Demuxer (for HLS .ts / .aac segments)
// ============================================================================

const AAC_SAMPLE_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum TsCodec {
    H264,
    H265,
    Aac,
    Mp3,
}

struct PesFrame {
    pts: i64,
    dts: i64,
    offset: u64,
    size: u32,
    is_sync: bool,
}

/// Minimal Exp-Golomb bitreader to extract coded width/height from H.264 SPS.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader { data, bit_pos: 0 }
    }
    fn read_bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.bit_pos / 8)?;
        let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
        self.bit_pos += 1;
        Some(bit as u32)
    }
    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.read_bit()?;
        }
        Some(v)
    }
    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let rest = self.read_bits(zeros)?;
        Some((1u32 << zeros) - 1 + rest)
    }
    fn read_se(&mut self) -> Option<i32> {
        let u = self.read_ue()?;
        let sign = if u & 1 == 1 { 1 } else { -1 };
        Some(sign * ((u + 1) / 2) as i32)
    }
}

fn remove_emulation_prevention(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0u8;
    for &b in nal {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    out
}

fn parse_h264_sps_dimensions(sps_nal: &[u8]) -> Option<(u16, u16)> {
    if sps_nal.len() < 4 {
        return None;
    }
    let rbsp = remove_emulation_prevention(&sps_nal[1..]);
    let mut br = BitReader::new(&rbsp);
    let profile_idc = br.read_bits(8)?;
    let _constraint = br.read_bits(8)?;
    let _level_idc = br.read_bits(8)?;
    let _sps_id = br.read_ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = 0u32;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134) {
        chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = br.read_bit()?;
        }
        let _bit_depth_luma = br.read_ue()?;
        let _bit_depth_chroma = br.read_ue()?;
        let _qpprime = br.read_bit()?;
        if br.read_bit()? == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bit()? == 1 {
                    let sz = if i < 6 { 16 } else { 64 };
                    let mut last = 8i32;
                    let mut next = 8i32;
                    for _ in 0..sz {
                        if next != 0 {
                            let delta = br.read_se()?;
                            next = (last + delta + 256) % 256;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    let _log2_max_frame_num = br.read_ue()?;
    let poc_type = br.read_ue()?;
    if poc_type == 0 {
        let _log2_max_poc = br.read_ue()?;
    } else if poc_type == 1 {
        let _delta_pic = br.read_bit()?;
        let _off_non_ref = br.read_se()?;
        let _off_top_bot = br.read_se()?;
        let num_ref = br.read_ue()?;
        for _ in 0..num_ref {
            let _ = br.read_se()?;
        }
    }
    let _max_num_ref = br.read_ue()?;
    let _gaps = br.read_bit()?;
    let pic_w_mbs = br.read_ue()? + 1;
    let pic_h_map_units = br.read_ue()? + 1;
    let frame_mbs_only = br.read_bit()?;
    if frame_mbs_only == 0 {
        let _mb_adaptive = br.read_bit()?;
    }
    let _direct_8x8 = br.read_bit()?;
    let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0u32, 0u32, 0u32, 0u32);
    if br.read_bit()? == 1 {
        crop_l = br.read_ue()?;
        crop_r = br.read_ue()?;
        crop_t = br.read_ue()?;
        crop_b = br.read_ue()?;
    }
    let (sub_w, sub_h) = match (separate_colour_plane, chroma_format_idc) {
        (0, 1) => (2u32, 2u32),
        (0, 2) => (2u32, 1u32),
        _ => (1u32, 1u32),
    };
    let crop_unit_x = sub_w;
    let crop_unit_y = sub_h * (2 - frame_mbs_only);
    let w = (pic_w_mbs * 16).saturating_sub((crop_l + crop_r) * crop_unit_x);
    let h = (pic_h_map_units * 16 * (2 - frame_mbs_only)).saturating_sub((crop_t + crop_b) * crop_unit_y);
    if w > 0 && h > 0 && w <= 16384 && h <= 16384 {
        Some((w as u16, h as u16))
    } else {
        None
    }
}

fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0;
    let len = data.len();
    let mut start: Option<usize> = None;
    while i + 2 < len {
        let sc = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 3 < len && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            4
        } else {
            0
        };
        if sc > 0 {
            if let Some(s) = start {
                let mut e = i;
                while e > s && data[e - 1] == 0 {
                    e -= 1;
                }
                if e > s {
                    nals.push(&data[s..e]);
                }
            }
            i += sc;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start {
        if s < len {
            nals.push(&data[s..len]);
        }
    }
    nals
}

fn parse_ts_timestamp(b: &[u8]) -> i64 {
    let p32_30 = ((b[0] as i64) >> 1) & 0x07;
    let p29_22 = b[1] as i64;
    let p21_15 = ((b[2] as i64) >> 1) & 0x7F;
    let p14_7 = b[3] as i64;
    let p6_0 = ((b[4] as i64) >> 1) & 0x7F;
    (p32_30 << 30) | (p29_22 << 22) | (p21_15 << 15) | (p14_7 << 7) | p6_0
}

fn build_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn build_fullbox(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(4 + body.len());
    payload.push(version);
    payload.push(((flags >> 16) & 0xFF) as u8);
    payload.push(((flags >> 8) & 0xFF) as u8);
    payload.push((flags & 0xFF) as u8);
    payload.extend_from_slice(body);
    build_box(kind, &payload)
}

fn build_avc1_stsd(sps: &[u8], pps: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut avcc = Vec::with_capacity(11 + sps.len() + pps.len());
    avcc.push(1); // configurationVersion
    avcc.push(sps.get(1).copied().unwrap_or(0x64));
    avcc.push(sps.get(2).copied().unwrap_or(0x00));
    avcc.push(sps.get(3).copied().unwrap_or(0x28));
    avcc.push(0xFF); // 4-byte NALU length size
    avcc.push(0xE1); // 1 SPS
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1); // 1 PPS
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    let avcc_box = build_box(b"avcC", &avcc);

    let mut entry = Vec::with_capacity(78 + avcc_box.len());
    entry.extend_from_slice(&[0u8; 6]); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    entry.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution 72 dpi
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution 72 dpi
    entry.extend_from_slice(&0u32.to_be_bytes()); // reserved
    entry.extend_from_slice(&1u16.to_be_bytes()); // frame_count
    entry.extend_from_slice(&[0u8; 32]); // compressorname
    entry.extend_from_slice(&0x0018u16.to_be_bytes()); // depth
    entry.extend_from_slice(&0xFFFFu16.to_be_bytes()); // pre_defined = -1
    entry.extend_from_slice(&avcc_box);
    let avc1 = build_box(b"avc1", &entry);

    let mut body = Vec::with_capacity(4 + avc1.len());
    body.extend_from_slice(&1u32.to_be_bytes()); // entry_count
    body.extend_from_slice(&avc1);
    build_fullbox(b"stsd", 0, 0, &body)
}

fn build_hvc1_stsd(vps: Option<&[u8]>, sps: &[u8], pps: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut hvcc = Vec::with_capacity(40 + sps.len() + pps.len());
    hvcc.push(1); // configurationVersion
    hvcc.push(0x01); // general_profile_space/tier/profile_idc (Main)
    hvcc.extend_from_slice(&0x6000_0000u32.to_be_bytes()); // profile_compatibility_flags
    hvcc.extend_from_slice(&[0x90, 0x00, 0x00, 0x00, 0x00, 0x00]); // constraint_indicator_flags
    hvcc.push(120); // general_level_idc (4.0)
    hvcc.extend_from_slice(&0xF000u16.to_be_bytes()); // min_spatial_segmentation_idc
    hvcc.push(0xFC); // parallelismType
    hvcc.push(0xFD); // chromaFormat (4:2:0)
    hvcc.push(0xF8); // bitDepthLumaMinus8
    hvcc.push(0xF8); // bitDepthChromaMinus8
    hvcc.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate
    hvcc.push(0x0F); // constantFrameRate=0, numTemporalLayers=1, temporalIdNested=1, lengthSizeMinusOne=3
    let num_arrays = if vps.is_some() { 3u8 } else { 2u8 };
    hvcc.push(num_arrays);
    if let Some(v) = vps {
        hvcc.push(0x80 | 32);
        hvcc.extend_from_slice(&1u16.to_be_bytes());
        hvcc.extend_from_slice(&(v.len() as u16).to_be_bytes());
        hvcc.extend_from_slice(v);
    }
    hvcc.push(0x80 | 33);
    hvcc.extend_from_slice(&1u16.to_be_bytes());
    hvcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    hvcc.extend_from_slice(sps);
    hvcc.push(0x80 | 34);
    hvcc.extend_from_slice(&1u16.to_be_bytes());
    hvcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    hvcc.extend_from_slice(pps);
    let hvcc_box = build_box(b"hvcC", &hvcc);

    let mut entry = Vec::with_capacity(78 + hvcc_box.len());
    entry.extend_from_slice(&[0u8; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 16]);
    entry.extend_from_slice(&width.to_be_bytes());
    entry.extend_from_slice(&height.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
    entry.extend_from_slice(&0u32.to_be_bytes());
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 32]);
    entry.extend_from_slice(&0x0018u16.to_be_bytes());
    entry.extend_from_slice(&0xFFFFu16.to_be_bytes());
    entry.extend_from_slice(&hvcc_box);
    let hvc1 = build_box(b"hvc1", &entry);

    let mut body = Vec::with_capacity(4 + hvc1.len());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&hvc1);
    build_fullbox(b"stsd", 0, 0, &body)
}

fn build_aac_stsd(aot: u8, freq_idx: u8, chan_cfg: u8, sample_rate: u32) -> Vec<u8> {
    let asc: u16 = ((aot as u16 & 0x1F) << 11) | ((freq_idx as u16 & 0x0F) << 7) | ((chan_cfg as u16 & 0x0F) << 3);
    let asc_bytes = asc.to_be_bytes();

    // DecoderSpecificInfo (tag 0x05, len 2)
    let dsi = [0x05, 0x02, asc_bytes[0], asc_bytes[1]];
    // DecoderConfigDescriptor (tag 0x04, len 13 + 4 = 17)
    let mut dcd = Vec::with_capacity(19);
    dcd.push(0x04);
    dcd.push((13 + dsi.len()) as u8);
    dcd.push(0x40); // MPEG-4 Audio
    dcd.push(0x15); // AudioStream (5 << 2 | 1)
    dcd.extend_from_slice(&[0x00, 0x00, 0x00]); // bufferSizeDB
    dcd.extend_from_slice(&192_000u32.to_be_bytes()); // maxBitrate
    dcd.extend_from_slice(&128_000u32.to_be_bytes()); // avgBitrate
    dcd.extend_from_slice(&dsi);

    // SLConfigDescriptor (tag 0x06, len 1, predefined=2)
    let sl = [0x06, 0x01, 0x02];
    // ES_Descriptor (tag 0x03)
    let mut es = Vec::with_capacity(5 + dcd.len() + sl.len());
    es.push(0x03);
    es.push((3 + dcd.len() + sl.len()) as u8);
    es.extend_from_slice(&2u16.to_be_bytes()); // ES_ID
    es.push(0x00); // flags
    es.extend_from_slice(&dcd);
    es.extend_from_slice(&sl);

    let esds = build_fullbox(b"esds", 0, 0, &es);
    let mut entry = Vec::with_capacity(28 + esds.len());
    entry.extend_from_slice(&[0u8; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 8]);
    entry.extend_from_slice(&(chan_cfg.max(1) as u16).to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes()); // sampleSize
    entry.extend_from_slice(&[0u8; 4]); // pre_defined + reserved
    entry.extend_from_slice(&(sample_rate << 16).to_be_bytes());
    entry.extend_from_slice(&esds);
    let mp4a = build_box(b"mp4a", &entry);

    let mut body = Vec::with_capacity(4 + mp4a.len());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&mp4a);
    build_fullbox(b"stsd", 0, 0, &body)
}

fn build_mp3_stsd(channels: u16, sample_rate: u32) -> Vec<u8> {
    let mut dcd = Vec::with_capacity(15);
    dcd.push(0x04);
    dcd.push(13);
    dcd.push(0x6B); // MPEG-1 Audio (MP3)
    dcd.push(0x15);
    dcd.extend_from_slice(&[0x00, 0x00, 0x00]);
    dcd.extend_from_slice(&320_000u32.to_be_bytes());
    dcd.extend_from_slice(&128_000u32.to_be_bytes());

    let sl = [0x06, 0x01, 0x02];
    let mut es = Vec::with_capacity(5 + dcd.len() + sl.len());
    es.push(0x03);
    es.push((3 + dcd.len() + sl.len()) as u8);
    es.extend_from_slice(&2u16.to_be_bytes());
    es.push(0x00);
    es.extend_from_slice(&dcd);
    es.extend_from_slice(&sl);

    let esds = build_fullbox(b"esds", 0, 0, &es);
    let mut entry = Vec::with_capacity(28 + esds.len());
    entry.extend_from_slice(&[0u8; 6]);
    entry.extend_from_slice(&1u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 8]);
    entry.extend_from_slice(&channels.max(1).to_be_bytes());
    entry.extend_from_slice(&16u16.to_be_bytes());
    entry.extend_from_slice(&[0u8; 4]);
    entry.extend_from_slice(&(sample_rate << 16).to_be_bytes());
    entry.extend_from_slice(&esds);
    let mp4a = build_box(b"mp4a", &entry);

    let mut body = Vec::with_capacity(4 + mp4a.len());
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&mp4a);
    build_fullbox(b"stsd", 0, 0, &body)
}

/// Detect whether a file starts with MP4/fMP4 boxes, MPEG-TS packets, or ADTS/ID3 AAC.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SegmentFormat {
    Mp4,
    MpegTs,
    AdtsAac,
}

pub fn sniff_format(path: &Path) -> Result<SegmentFormat> {
    let mut f = File::open(path)?;
    let mut buf = [0u8; 512];
    let n = f.read(&mut buf)?;
    if n >= 8 {
        let box_t = &buf[4..8];
        if matches!(box_t, b"ftyp" | b"moov" | b"moof" | b"styp" | b"sidx" | b"mdat" | b"free") {
            return Ok(SegmentFormat::Mp4);
        }
    }
    // Check MPEG-TS sync byte 0x47 at 0 and 188 (or 4 and 196 for M2TS)
    if n >= 189 && buf[0] == 0x47 && buf[188] == 0x47 {
        return Ok(SegmentFormat::MpegTs);
    }
    if n >= 197 && buf[4] == 0x47 && buf[196] == 0x47 {
        return Ok(SegmentFormat::MpegTs);
    }
    // Check ID3v2 header or ADTS AAC syncword (0xFFFx)
    if n >= 3 && &buf[0..3] == b"ID3" {
        return Ok(SegmentFormat::AdtsAac);
    }
    if n >= 2 && buf[0] == 0xFF && (buf[1] & 0xF0) == 0xF0 {
        return Ok(SegmentFormat::AdtsAac);
    }
    // Fallback: look for 0x47 sync pair anywhere in first 512 bytes
    for i in 0..n.saturating_sub(188) {
        if buf[i] == 0x47 && buf[i + 188] == 0x47 {
            return Ok(SegmentFormat::MpegTs);
        }
    }
    Ok(SegmentFormat::MpegTs)
}

/// Demux one or more raw ADTS AAC files (e.g. HLS separate audio renditions) into a `MuxTrack`.
pub fn demux_adts_sequence(
    pool: &mut SourcePool,
    files: &[PathBuf],
    backing_path: &Path,
) -> Result<MuxTrack> {
    let mut backing = BufWriter::new(File::create(backing_path)?);
    let mut cur_off = 0u64;
    let file_idx = pool.add(backing_path.to_path_buf());
    let mut samples = Vec::new();
    let mut aac_cfg: Option<(u8, u8, u8, u32)> = None;

    for path in files {
        let data = std::fs::read(path)?;
        let mut i = 0usize;
        // Skip leading ID3v2 tag (Apple HLS audio segments put timestamps in ID3)
        if data.len() >= 10 && &data[0..3] == b"ID3" {
            let sz = (((data[6] & 0x7F) as usize) << 21)
                | (((data[7] & 0x7F) as usize) << 14)
                | (((data[8] & 0x7F) as usize) << 7)
                | ((data[9] & 0x7F) as usize);
            i = (10 + sz).min(data.len());
        }
        extract_adts_frames(&data[i..], file_idx, &mut backing, &mut cur_off, &mut samples, &mut aac_cfg)?;
    }
    backing.flush()?;

    let (aot, freq_idx, chan_cfg, sr) = aac_cfg.ok_or_else(|| anyhow!("No ADTS AAC frames found"))?;
    Ok(MuxTrack {
        handler: *b"soun",
        timescale: sr,
        language: 0x55C4,
        width: 0,
        height: 0,
        stsd_box: build_aac_stsd(aot, freq_idx, chan_cfg, sr),
        source_mvhd_timescale: 1000,
        edits: Vec::new(),
        samples,
    })
}

fn extract_adts_frames(
    data: &[u8],
    file_idx: usize,
    backing: &mut BufWriter<File>,
    cur_off: &mut u64,
    samples: &mut Vec<MuxSample>,
    aac_cfg: &mut Option<(u8, u8, u8, u32)>,
) -> Result<()> {
    let mut i = 0;
    while i + 7 <= data.len() {
        if data[i] != 0xFF || (data[i + 1] & 0xF0) != 0xF0 {
            i += 1;
            continue;
        }
        let header_len = if data[i + 1] & 0x01 == 1 { 7 } else { 9 };
        let frame_len = (((data[i + 3] & 0x03) as usize) << 11)
            | ((data[i + 4] as usize) << 3)
            | (((data[i + 5] >> 5) & 0x07) as usize);
        if frame_len <= header_len || i + frame_len > data.len() {
            break;
        }
        if aac_cfg.is_none() {
            let aot = ((data[i + 2] >> 6) & 0x03) + 1;
            let freq_idx = (data[i + 2] >> 2) & 0x0F;
            let chan_cfg = ((data[i + 2] & 0x01) << 2) | ((data[i + 3] >> 6) & 0x03);
            let sr = AAC_SAMPLE_RATES.get(freq_idx as usize).copied().unwrap_or(44100);
            *aac_cfg = Some((aot, freq_idx, chan_cfg.max(1), sr));
        }
        let payload = &data[i + header_len..i + frame_len];
        backing.write_all(payload)?;
        samples.push(MuxSample {
            file_idx,
            offset: *cur_off,
            size: payload.len() as u32,
            duration: 1024,
            cto: 0,
            is_sync: true,
        });
        *cur_off += payload.len() as u64;
        i += frame_len;
    }
    Ok(())
}

/// Demux a sequence of MPEG-TS (`.ts`) files into video and/or audio `MuxTrack`s.
/// `discontinuities` marks segment indices where an `#EXT-X-DISCONTINUITY` occurred.
pub fn demux_ts_sequence(
    pool: &mut SourcePool,
    files: &[PathBuf],
    discontinuities: &HashSet<usize>,
    backing_path: &Path,
    fallback_dims: Option<(u16, u16)>,
) -> Result<Vec<MuxTrack>> {
    let mut backing = BufWriter::new(File::create(backing_path)?);
    let mut cur_off = 0u64;
    let file_idx = pool.add(backing_path.to_path_buf());

    let mut pmt_pid: Option<u16> = None;
    let mut video_pid: Option<(u16, TsCodec)> = None;
    let mut audio_pid: Option<(u16, TsCodec)> = None;

    let mut video_pes = Vec::new();
    let mut audio_pes = Vec::new();

    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut vps: Option<Vec<u8>> = None;
    let mut video_frames: Vec<PesFrame> = Vec::new();

    let mut aac_cfg: Option<(u8, u8, u8, u32)> = None;
    let mut mp3_cfg: Option<(u16, u32)> = None;
    let mut audio_samples: Vec<MuxSample> = Vec::new();
    let mut first_audio_pts: Option<i64> = None;

    // Timestamp unwrap + discontinuity tracking (90 kHz ticks)
    let mut last_raw_v_dts: Option<i64> = None;
    let mut v_time_offset: i64 = 0;
    let mut last_unwrapped_v_dts: Option<i64> = None;
    let mut pending_discontinuity = false;

    let flush_video = |pes: &mut Vec<u8>,
                           codec: TsCodec,
                           backing: &mut BufWriter<File>,
                           cur_off: &mut u64,
                           sps: &mut Option<Vec<u8>>,
                           pps: &mut Option<Vec<u8>>,
                           vps: &mut Option<Vec<u8>>,
                           frames: &mut Vec<PesFrame>,
                           last_raw_dts: &mut Option<i64>,
                           time_offset: &mut i64,
                           last_unwrapped: &mut Option<i64>,
                           pending_disc: &mut bool|
     -> Result<()> {
        if pes.len() < 9 || pes[0] != 0 || pes[1] != 0 || pes[2] != 1 {
            pes.clear();
            return Ok(());
        }
        let pts_dts_flags = (pes[7] >> 6) & 0x03;
        let hdr_len = pes[8] as usize;
        let payload_start = 9 + hdr_len;
        if payload_start >= pes.len() {
            pes.clear();
            return Ok(());
        }
        let raw_pts = if pts_dts_flags >= 2 && pes.len() >= 14 {
            parse_ts_timestamp(&pes[9..14])
        } else {
            last_raw_dts.unwrap_or(0) + 3000
        };
        let raw_dts = if pts_dts_flags == 3 && pes.len() >= 19 {
            parse_ts_timestamp(&pes[14..19])
        } else {
            raw_pts
        };

        // Handle discontinuity or 33-bit wraparound
        if *pending_disc {
            if let Some(prev) = *last_unwrapped {
                *time_offset = (prev + 3000) - raw_dts;
            }
            *pending_disc = false;
        } else if let Some(prev_raw) = *last_raw_dts {
            if prev_raw - raw_dts > (1i64 << 32) {
                *time_offset += 1i64 << 33;
            } else if raw_dts - prev_raw > (1i64 << 32) {
                *time_offset -= 1i64 << 33;
            }
        }
        *last_raw_dts = Some(raw_dts);
        let dts = raw_dts + *time_offset;
        let pts = raw_pts + *time_offset;
        *last_unwrapped = Some(dts);

        let nals = split_annexb_nals(&pes[payload_start..]);
        let start_off = *cur_off;
        let mut is_sync = false;
        let mut wrote = 0u32;

        for nal in nals {
            if nal.is_empty() {
                continue;
            }
            match codec {
                TsCodec::H264 => {
                    let ntype = nal[0] & 0x1F;
                    if ntype == 7 {
                        if sps.is_none() {
                            *sps = Some(nal.to_vec());
                        }
                        continue;
                    }
                    if ntype == 8 {
                        if pps.is_none() {
                            *pps = Some(nal.to_vec());
                        }
                        continue;
                    }
                    if ntype == 9 {
                        continue; // AUD
                    }
                    if ntype == 5 {
                        is_sync = true;
                    }
                }
                TsCodec::H265 => {
                    let ntype = (nal[0] >> 1) & 0x3F;
                    if ntype == 32 {
                        if vps.is_none() {
                            *vps = Some(nal.to_vec());
                        }
                        continue;
                    }
                    if ntype == 33 {
                        if sps.is_none() {
                            *sps = Some(nal.to_vec());
                        }
                        continue;
                    }
                    if ntype == 34 {
                        if pps.is_none() {
                            *pps = Some(nal.to_vec());
                        }
                        continue;
                    }
                    if ntype == 35 {
                        continue; // AUD
                    }
                    if (16..=21).contains(&ntype) {
                        is_sync = true;
                    }
                }
                _ => {}
            }
            let nlen = nal.len() as u32;
            backing.write_all(&nlen.to_be_bytes())?;
            backing.write_all(nal)?;
            wrote += 4 + nlen;
            *cur_off += (4 + nlen) as u64;
        }
        if wrote > 0 {
            frames.push(PesFrame { pts, dts, offset: start_off, size: wrote, is_sync });
        }
        pes.clear();
        Ok(())
    };

    let flush_audio = |pes: &mut Vec<u8>,
                           codec: TsCodec,
                           backing: &mut BufWriter<File>,
                           cur_off: &mut u64,
                           samples: &mut Vec<MuxSample>,
                           aac_cfg: &mut Option<(u8, u8, u8, u32)>,
                           mp3_cfg: &mut Option<(u16, u32)>,
                           first_pts: &mut Option<i64>|
     -> Result<()> {
        if pes.len() < 9 || pes[0] != 0 || pes[1] != 0 || pes[2] != 1 {
            pes.clear();
            return Ok(());
        }
        let pts_dts_flags = (pes[7] >> 6) & 0x03;
        let hdr_len = pes[8] as usize;
        let payload_start = 9 + hdr_len;
        if payload_start >= pes.len() {
            pes.clear();
            return Ok(());
        }
        if first_pts.is_none() && pts_dts_flags >= 2 && pes.len() >= 14 {
            *first_pts = Some(parse_ts_timestamp(&pes[9..14]));
        }
        let payload = &pes[payload_start..];
        match codec {
            TsCodec::Aac => {
                extract_adts_frames(payload, file_idx, backing, cur_off, samples, aac_cfg)?;
            }
            TsCodec::Mp3 => {
                extract_mp3_frames(payload, file_idx, backing, cur_off, samples, mp3_cfg)?;
            }
            _ => {}
        }
        pes.clear();
        Ok(())
    };

    for (seg_idx, path) in files.iter().enumerate() {
        if discontinuities.contains(&seg_idx) && !video_frames.is_empty() {
            pending_discontinuity = true;
        }
        let data = std::fs::read(path).with_context(|| format!("Reading TS {}", path.display()))?;
        let mut pos = 0usize;
        while pos + 188 <= data.len() {
            if data[pos] != 0x47 {
                pos += 1;
                continue;
            }
            let pkt = &data[pos..pos + 188];
            pos += 188;

            let pusi = (pkt[1] & 0x40) != 0;
            let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
            let afc = (pkt[3] >> 4) & 0x03;
            let mut off = 4usize;
            if afc == 0 || afc == 2 {
                continue; // no payload
            }
            if afc == 3 {
                let af_len = pkt[4] as usize;
                off = 5 + af_len;
                if off >= 188 {
                    continue;
                }
            }
            let payload = &pkt[off..188];

            if pid == 0x0000 && pusi && !payload.is_empty() {
                let ptr = payload[0] as usize;
                let sec = payload.get(1 + ptr..).unwrap_or(&[]);
                if sec.len() >= 12 && sec[0] == 0x00 {
                    let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | (sec[2] as usize)).min(sec.len().saturating_sub(3));
                    let mut p = 8;
                    let end = (3 + sec_len).saturating_sub(4);
                    while p + 4 <= end && p + 4 <= sec.len() {
                        let prog = ((sec[p] as u16) << 8) | (sec[p + 1] as u16);
                        let map_pid = (((sec[p + 2] & 0x1F) as u16) << 8) | (sec[p + 3] as u16);
                        if prog != 0 {
                            pmt_pid = Some(map_pid);
                            break;
                        }
                        p += 4;
                    }
                }
            } else if Some(pid) == pmt_pid && pusi && !payload.is_empty() {
                let ptr = payload[0] as usize;
                let sec = payload.get(1 + ptr..).unwrap_or(&[]);
                if sec.len() >= 16 && sec[0] == 0x02 {
                    let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | (sec[2] as usize)).min(sec.len().saturating_sub(3));
                    let prog_info_len = (((sec[10] & 0x0F) as usize) << 8) | (sec[11] as usize);
                    let mut p = 12 + prog_info_len;
                    let end = (3 + sec_len).saturating_sub(4);
                    while p + 5 <= end && p + 5 <= sec.len() {
                        let stype = sec[p];
                        let epid = (((sec[p + 1] & 0x1F) as u16) << 8) | (sec[p + 2] as u16);
                        let es_len = (((sec[p + 3] & 0x0F) as usize) << 8) | (sec[p + 4] as usize);
                        match stype {
                            0x1B if video_pid.is_none() => video_pid = Some((epid, TsCodec::H264)),
                            0x24 if video_pid.is_none() => video_pid = Some((epid, TsCodec::H265)),
                            0x0F if audio_pid.is_none() => audio_pid = Some((epid, TsCodec::Aac)),
                            0x03 | 0x04 if audio_pid.is_none() => audio_pid = Some((epid, TsCodec::Mp3)),
                            _ => {}
                        }
                        p += 5 + es_len;
                    }
                }
            } else if let Some((vpid, vcodec)) = video_pid {
                if pid == vpid {
                    if pusi && !video_pes.is_empty() {
                        flush_video(
                            &mut video_pes, vcodec, &mut backing, &mut cur_off,
                            &mut sps, &mut pps, &mut vps, &mut video_frames,
                            &mut last_raw_v_dts, &mut v_time_offset, &mut last_unwrapped_v_dts, &mut pending_discontinuity,
                        )?;
                    }
                    if pusi || !video_pes.is_empty() {
                        video_pes.extend_from_slice(payload);
                    }
                } else if let Some((apid, acodec)) = audio_pid {
                    if pid == apid {
                        if pusi && !audio_pes.is_empty() {
                            flush_audio(
                                &mut audio_pes, acodec, &mut backing, &mut cur_off,
                                &mut audio_samples, &mut aac_cfg, &mut mp3_cfg, &mut first_audio_pts,
                            )?;
                        }
                        if pusi || !audio_pes.is_empty() {
                            audio_pes.extend_from_slice(payload);
                        }
                    }
                }
            } else if let Some((apid, acodec)) = audio_pid {
                if pid == apid {
                    if pusi && !audio_pes.is_empty() {
                        flush_audio(
                            &mut audio_pes, acodec, &mut backing, &mut cur_off,
                            &mut audio_samples, &mut aac_cfg, &mut mp3_cfg, &mut first_audio_pts,
                        )?;
                    }
                    if pusi || !audio_pes.is_empty() {
                        audio_pes.extend_from_slice(payload);
                    }
                }
            }
        }
    }

    // Flush trailing PES buffers
    if let Some((_, vcodec)) = video_pid {
        if !video_pes.is_empty() {
            flush_video(
                &mut video_pes, vcodec, &mut backing, &mut cur_off,
                &mut sps, &mut pps, &mut vps, &mut video_frames,
                &mut last_raw_v_dts, &mut v_time_offset, &mut last_unwrapped_v_dts, &mut pending_discontinuity,
            )?;
        }
    }
    if let Some((_, acodec)) = audio_pid {
        if !audio_pes.is_empty() {
            flush_audio(
                &mut audio_pes, acodec, &mut backing, &mut cur_off,
                &mut audio_samples, &mut aac_cfg, &mut mp3_cfg, &mut first_audio_pts,
            )?;
        }
    }
    backing.flush()?;

    let mut tracks = Vec::new();
    let first_video_pts = video_frames.first().map(|f| f.pts);

    if let (Some((_, vcodec)), Some(sps_b), Some(pps_b)) = (video_pid, sps.as_deref(), pps.as_deref()) {
        if !video_frames.is_empty() {
            // Compute typical frame delta (fallback 3000 = 30fps at 90kHz)
            let mut deltas: Vec<i64> = video_frames
                .windows(2)
                .map(|w| w[1].dts - w[0].dts)
                .filter(|&d| d > 0 && d < 90_000)
                .collect();
            deltas.sort_unstable();
            let default_delta = deltas.get(deltas.len() / 2).copied().unwrap_or(3000) as u32;

            let mut samples = Vec::with_capacity(video_frames.len());
            for i in 0..video_frames.len() {
                let f = &video_frames[i];
                let dur = if i + 1 < video_frames.len() {
                    let d = video_frames[i + 1].dts - f.dts;
                    if d > 0 && d < 90_000 * 5 { d as u32 } else { default_delta }
                } else {
                    default_delta
                };
                let cto = (f.pts - f.dts).clamp(-90_000 * 10, 90_000 * 10) as i32;
                samples.push(MuxSample {
                    file_idx,
                    offset: f.offset,
                    size: f.size,
                    duration: dur,
                    cto,
                    is_sync: f.is_sync,
                });
            }
            let (w, h) = match vcodec {
                TsCodec::H264 => parse_h264_sps_dimensions(sps_b).or(fallback_dims).unwrap_or((1920, 1080)),
                _ => fallback_dims.unwrap_or((1920, 1080)),
            };
            let stsd_box = match vcodec {
                TsCodec::H264 => build_avc1_stsd(sps_b, pps_b, w, h),
                TsCodec::H265 => build_hvc1_stsd(vps.as_deref(), sps_b, pps_b, w, h),
                _ => bail!("Unsupported TS video codec"),
            };
            let mut edits = Vec::new();
            if let (Some(vp), Some(ap)) = (first_video_pts, first_audio_pts) {
                let diff_ms = (vp - ap) / 90;
                if diff_ms > 20 && diff_ms < 10_000 {
                    edits.push(EditEntry { segment_duration: diff_ms as u64, media_time: -1, media_rate_int: 1, media_rate_frac: 0 });
                    let dur_ticks: u64 = samples.iter().map(|s| s.duration as u64).sum();
                    edits.push(EditEntry { segment_duration: (dur_ticks * 1000) / 90_000, media_time: 0, media_rate_int: 1, media_rate_frac: 0 });
                }
            }
            tracks.push(MuxTrack {
                handler: *b"vide",
                timescale: 90_000,
                language: 0x55C4,
                width: (w as u32) << 16,
                height: (h as u32) << 16,
                stsd_box,
                source_mvhd_timescale: 1000,
                edits,
                samples,
            });
        }
    }

    if !audio_samples.is_empty() {
        let (stsd_box, sr) = if let Some((aot, freq_idx, chan_cfg, sr)) = aac_cfg {
            (build_aac_stsd(aot, freq_idx, chan_cfg, sr), sr)
        } else if let Some((ch, sr)) = mp3_cfg {
            (build_mp3_stsd(ch, sr), sr)
        } else {
            bail!("Audio samples found without codec config");
        };
        let mut edits = Vec::new();
        if let (Some(vp), Some(ap)) = (first_video_pts, first_audio_pts) {
            let diff_ms = (ap - vp) / 90;
            if diff_ms > 20 && diff_ms < 10_000 {
                edits.push(EditEntry { segment_duration: diff_ms as u64, media_time: -1, media_rate_int: 1, media_rate_frac: 0 });
                let dur_ticks: u64 = audio_samples.iter().map(|s| s.duration as u64).sum();
                edits.push(EditEntry { segment_duration: (dur_ticks * 1000) / sr.max(1) as u64, media_time: 0, media_rate_int: 1, media_rate_frac: 0 });
            }
        }
        tracks.push(MuxTrack {
            handler: *b"soun",
            timescale: sr,
            language: 0x55C4,
            width: 0,
            height: 0,
            stsd_box,
            source_mvhd_timescale: 1000,
            edits,
            samples: audio_samples,
        });
    }

    if tracks.is_empty() {
        bail!("No H.264/H.265 or AAC/MP3 streams found in MPEG-TS segments");
    }
    Ok(tracks)
}

fn extract_mp3_frames(
    data: &[u8],
    file_idx: usize,
    backing: &mut BufWriter<File>,
    cur_off: &mut u64,
    samples: &mut Vec<MuxSample>,
    mp3_cfg: &mut Option<(u16, u32)>,
) -> Result<()> {
    const BITRATES_V1L3: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const SR_V1: [u32; 4] = [44100, 48000, 32000, 0];
    let mut i = 0;
    while i + 4 <= data.len() {
        if data[i] != 0xFF || (data[i + 1] & 0xE0) != 0xE0 {
            i += 1;
            continue;
        }
        let ver = (data[i + 1] >> 3) & 0x03;
        let layer = (data[i + 1] >> 1) & 0x03;
        let br_idx = ((data[i + 2] >> 4) & 0x0F) as usize;
        let sr_idx = ((data[i + 2] >> 2) & 0x03) as usize;
        let pad = ((data[i + 2] >> 1) & 0x01) as usize;
        let ch = if ((data[i + 3] >> 6) & 0x03) == 3 { 1u16 } else { 2u16 };
        if ver != 3 || layer != 1 || BITRATES_V1L3[br_idx] == 0 || SR_V1[sr_idx] == 0 {
            i += 1;
            continue;
        }
        let br = BITRATES_V1L3[br_idx] * 1000;
        let sr = SR_V1[sr_idx];
        let flen = (144 * br as usize) / sr as usize + pad;
        if flen < 4 || i + flen > data.len() {
            break;
        }
        if mp3_cfg.is_none() {
            *mp3_cfg = Some((ch, sr));
        }
        backing.write_all(&data[i..i + flen])?;
        samples.push(MuxSample {
            file_idx,
            offset: *cur_off,
            size: flen as u32,
            duration: 1152,
            cto: 0,
            is_sync: true,
        });
        *cur_off += flen as u64;
        i += flen;
    }
    Ok(())
}

// ============================================================================
// Standard Fast-Start Interleaved MP4 Writer
// ============================================================================

struct ChunkPlan {
    track_idx: usize,
    sample_start: usize,
    sample_count: usize,
    sort_time: f64,
    byte_len: u64,
}

/// Mux one or more `MuxTrack`s into a single fast-start standard MP4/M4A file on disk.
/// Streams sample bytes directly from `pool.paths` into interleaved ~1s chunks in `mdat`,
/// using minimal RAM even for multi-gigabyte 4K videos.
pub fn write_mp4(pool: &SourcePool, tracks: &[MuxTrack], out_path: &Path) -> Result<()> {
    if tracks.is_empty() {
        bail!("Cannot write MP4 with zero tracks");
    }
    const MVHD_TIMESCALE: u32 = 1000;

    // 1. Partition each track into ~1 second chunks and interleave across tracks
    let mut chunks: Vec<ChunkPlan> = Vec::new();
    for (ti, track) in tracks.iter().enumerate() {
        let target_ticks = track.timescale.max(1) as u64;
        let mut idx = 0usize;
        let mut pts_ticks = 0u64;
        while idx < track.samples.len() {
            let start = idx;
            let start_ticks = pts_ticks;
            let mut chunk_ticks = 0u64;
            let mut byte_len = 0u64;
            while idx < track.samples.len() {
                let s = &track.samples[idx];
                chunk_ticks += s.duration as u64;
                byte_len += s.size as u64;
                pts_ticks += s.duration as u64;
                idx += 1;
                if chunk_ticks >= target_ticks || (idx - start) >= 120 {
                    break;
                }
            }
            chunks.push(ChunkPlan {
                track_idx: ti,
                sample_start: start,
                sample_count: idx - start,
                sort_time: start_ticks as f64 / track.timescale.max(1) as f64,
                byte_len,
            });
        }
    }
    chunks.sort_by(|a, b| {
        a.sort_time
            .partial_cmp(&b.sort_time)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.track_idx.cmp(&b.track_idx))
    });

    // Compute per-track chunk sample counts & relative mdat offsets
    let mut per_track_counts: Vec<Vec<u32>> = vec![Vec::new(); tracks.len()];
    let mut per_track_rel_offsets: Vec<Vec<u64>> = vec![Vec::new(); tracks.len()];
    let mut mdat_payload_len = 0u64;
    for ch in &chunks {
        per_track_counts[ch.track_idx].push(ch.sample_count as u32);
        per_track_rel_offsets[ch.track_idx].push(mdat_payload_len);
        mdat_payload_len += ch.byte_len;
    }

    // 2. Build ftyp
    let audio_only = tracks.iter().all(|t| t.handler == *b"soun");
    let ftyp = if audio_only {
        let mut p = Vec::with_capacity(24);
        p.extend_from_slice(b"M4A ");
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(b"M4A isommp42");
        build_box(b"ftyp", &p)
    } else {
        let mut p = Vec::with_capacity(24);
        p.extend_from_slice(b"isom");
        p.extend_from_slice(&512u32.to_be_bytes());
        p.extend_from_slice(b"isomiso2avc1mp41");
        build_box(b"ftyp", &p)
    };

    // 3. Two-pass deterministic moov build using 64-bit co64 offsets + 16-byte largesize mdat header
    let build_moov = |mdat_data_start: u64| -> Vec<u8> {
        let mut max_movie_dur = 0u64;
        let mut track_durs = Vec::with_capacity(tracks.len());
        for t in tracks {
            let media_dur: u64 = t.samples.iter().map(|s| s.duration as u64).sum();
            let mov_dur = (media_dur.saturating_mul(MVHD_TIMESCALE as u64)) / (t.timescale.max(1) as u64);
            max_movie_dur = max_movie_dur.max(mov_dur);
            track_durs.push((media_dur, mov_dur));
        }

        // mvhd v1
        let mut mvhd = Vec::with_capacity(108);
        mvhd.extend_from_slice(&0u64.to_be_bytes()); // creation_time
        mvhd.extend_from_slice(&0u64.to_be_bytes()); // modification_time
        mvhd.extend_from_slice(&MVHD_TIMESCALE.to_be_bytes());
        mvhd.extend_from_slice(&max_movie_dur.to_be_bytes());
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate = 1.0
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume = 1.0
        mvhd.extend_from_slice(&[0u8; 10]); // reserved
        // unity matrix (36 bytes)
        for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            mvhd.extend_from_slice(&v.to_be_bytes());
        }
        mvhd.extend_from_slice(&[0u8; 24]); // pre_defined
        mvhd.extend_from_slice(&((tracks.len() as u32) + 1).to_be_bytes()); // next_track_ID
        let mut moov_body = build_fullbox(b"mvhd", 1, 0, &mvhd);

        for (ti, t) in tracks.iter().enumerate() {
            let tid = (ti + 1) as u32;
            let (media_dur, mov_dur) = track_durs[ti];
            let is_audio = t.handler == *b"soun";

            // tkhd v1 (flags = 3: enabled + in_movie)
            let mut tkhd = Vec::with_capacity(92);
            tkhd.extend_from_slice(&0u64.to_be_bytes()); // creation
            tkhd.extend_from_slice(&0u64.to_be_bytes()); // mod
            tkhd.extend_from_slice(&tid.to_be_bytes());
            tkhd.extend_from_slice(&0u32.to_be_bytes()); // reserved
            tkhd.extend_from_slice(&mov_dur.to_be_bytes());
            tkhd.extend_from_slice(&[0u8; 8]); // reserved
            tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
            tkhd.extend_from_slice(&(if is_audio { 1u16 } else { 0u16 }).to_be_bytes()); // alt_group
            tkhd.extend_from_slice(&(if is_audio { 0x0100u16 } else { 0u16 }).to_be_bytes()); // volume
            tkhd.extend_from_slice(&0u16.to_be_bytes()); // reserved
            for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
                tkhd.extend_from_slice(&v.to_be_bytes());
            }
            tkhd.extend_from_slice(&t.width.to_be_bytes());
            tkhd.extend_from_slice(&t.height.to_be_bytes());
            let mut trak_body = build_fullbox(b"tkhd", 1, 3, &tkhd);

            // Optional edts / elst (scaled to MVHD_TIMESCALE; fMP4 segment_duration=0 means full track)
            if !t.edits.is_empty() {
                let src_ts = t.source_mvhd_timescale.max(1) as u64;
                let mut elst = Vec::with_capacity(4 + t.edits.len() * 20);
                elst.extend_from_slice(&(t.edits.len() as u32).to_be_bytes());
                for e in &t.edits {
                    let scaled_dur = if e.segment_duration == 0 && e.media_time >= 0 {
                        mov_dur
                    } else {
                        (e.segment_duration.saturating_mul(MVHD_TIMESCALE as u64)) / src_ts
                    };
                    elst.extend_from_slice(&scaled_dur.to_be_bytes());
                    elst.extend_from_slice(&e.media_time.to_be_bytes());
                    elst.extend_from_slice(&e.media_rate_int.to_be_bytes());
                    elst.extend_from_slice(&e.media_rate_frac.to_be_bytes());
                }
                let elst_box = build_fullbox(b"elst", 1, 0, &elst);
                trak_body.extend_from_slice(&build_box(b"edts", &elst_box));
            }

            // mdhd v1
            let mut mdhd = Vec::with_capacity(32);
            mdhd.extend_from_slice(&0u64.to_be_bytes());
            mdhd.extend_from_slice(&0u64.to_be_bytes());
            mdhd.extend_from_slice(&t.timescale.max(1).to_be_bytes());
            mdhd.extend_from_slice(&media_dur.to_be_bytes());
            mdhd.extend_from_slice(&t.language.to_be_bytes());
            mdhd.extend_from_slice(&0u16.to_be_bytes());
            let mut mdia_body = build_fullbox(b"mdhd", 1, 0, &mdhd);

            // hdlr
            let mut hdlr = Vec::with_capacity(33);
            hdlr.extend_from_slice(&0u32.to_be_bytes());
            hdlr.extend_from_slice(&t.handler);
            hdlr.extend_from_slice(&[0u8; 12]);
            hdlr.extend_from_slice(if is_audio { b"SoundHandler\0" } else { b"VideoHandler\0" });
            mdia_body.extend_from_slice(&build_fullbox(b"hdlr", 0, 0, &hdlr));

            // minf -> vmhd / smhd
            let mut minf_body = if is_audio {
                build_fullbox(b"smhd", 0, 0, &[0u8; 4])
            } else {
                build_fullbox(b"vmhd", 0, 1, &[0u8; 8])
            };

            // dinf -> dref -> url (self-contained, flags=1)
            let url_box = build_fullbox(b"url ", 0, 1, &[]);
            let mut dref = Vec::with_capacity(4 + url_box.len());
            dref.extend_from_slice(&1u32.to_be_bytes());
            dref.extend_from_slice(&url_box);
            let dref_box = build_fullbox(b"dref", 0, 0, &dref);
            minf_body.extend_from_slice(&build_box(b"dinf", &dref_box));

            // stbl
            let mut stbl_body = t.stsd_box.clone();

            // stts (run-length encoded)
            let mut stts_runs: Vec<(u32, u32)> = Vec::new();
            for s in &t.samples {
                if let Some(last) = stts_runs.last_mut() {
                    if last.1 == s.duration {
                        last.0 += 1;
                        continue;
                    }
                }
                stts_runs.push((1, s.duration));
            }
            let mut stts = Vec::with_capacity(4 + stts_runs.len() * 8);
            stts.extend_from_slice(&(stts_runs.len() as u32).to_be_bytes());
            for (cnt, dur) in stts_runs {
                stts.extend_from_slice(&cnt.to_be_bytes());
                stts.extend_from_slice(&dur.to_be_bytes());
            }
            stbl_body.extend_from_slice(&build_fullbox(b"stts", 0, 0, &stts));

            // stss (only for video when not every sample is a keyframe)
            if !is_audio && t.samples.iter().any(|s| !s.is_sync) {
                let syncs: Vec<u32> = t
                    .samples
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.is_sync)
                    .map(|(i, _)| (i + 1) as u32)
                    .collect();
                let mut stss = Vec::with_capacity(4 + syncs.len() * 4);
                stss.extend_from_slice(&(syncs.len() as u32).to_be_bytes());
                for idx1 in syncs {
                    stss.extend_from_slice(&idx1.to_be_bytes());
                }
                stbl_body.extend_from_slice(&build_fullbox(b"stss", 0, 0, &stss));
            }

            // ctts (only if any sample has non-zero composition offset)
            if t.samples.iter().any(|s| s.cto != 0) {
                let signed = t.samples.iter().any(|s| s.cto < 0);
                let mut ctts_runs: Vec<(u32, i32)> = Vec::new();
                for s in &t.samples {
                    if let Some(last) = ctts_runs.last_mut() {
                        if last.1 == s.cto {
                            last.0 += 1;
                            continue;
                        }
                    }
                    ctts_runs.push((1, s.cto));
                }
                let mut ctts = Vec::with_capacity(4 + ctts_runs.len() * 8);
                ctts.extend_from_slice(&(ctts_runs.len() as u32).to_be_bytes());
                for (cnt, off) in ctts_runs {
                    ctts.extend_from_slice(&cnt.to_be_bytes());
                    ctts.extend_from_slice(&off.to_be_bytes());
                }
                stbl_body.extend_from_slice(&build_fullbox(b"ctts", if signed { 1 } else { 0 }, 0, &ctts));
            }

            // stsc (run-length encoded over per_track_counts[ti])
            let mut stsc_runs: Vec<(u32, u32)> = Vec::new();
            for (ci, &spc) in per_track_counts[ti].iter().enumerate() {
                if stsc_runs.last().map(|r| r.1) != Some(spc) {
                    stsc_runs.push(((ci + 1) as u32, spc));
                }
            }
            let mut stsc = Vec::with_capacity(4 + stsc_runs.len() * 12);
            stsc.extend_from_slice(&(stsc_runs.len() as u32).to_be_bytes());
            for (first_chunk, spc) in stsc_runs {
                stsc.extend_from_slice(&first_chunk.to_be_bytes());
                stsc.extend_from_slice(&spc.to_be_bytes());
                stsc.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index
            }
            stbl_body.extend_from_slice(&build_fullbox(b"stsc", 0, 0, &stsc));

            // stsz
            let mut stsz = Vec::with_capacity(8 + t.samples.len() * 4);
            stsz.extend_from_slice(&0u32.to_be_bytes()); // variable sizes
            stsz.extend_from_slice(&(t.samples.len() as u32).to_be_bytes());
            for s in &t.samples {
                stsz.extend_from_slice(&s.size.to_be_bytes());
            }
            stbl_body.extend_from_slice(&build_fullbox(b"stsz", 0, 0, &stsz));

            // co64 (always 64-bit for deterministic moov size & >4GB support)
            let rels = &per_track_rel_offsets[ti];
            let mut co64 = Vec::with_capacity(4 + rels.len() * 8);
            co64.extend_from_slice(&(rels.len() as u32).to_be_bytes());
            for &rel in rels {
                co64.extend_from_slice(&(mdat_data_start + rel).to_be_bytes());
            }
            stbl_body.extend_from_slice(&build_fullbox(b"co64", 0, 0, &co64));

            minf_body.extend_from_slice(&build_box(b"stbl", &stbl_body));
            mdia_body.extend_from_slice(&build_box(b"minf", &minf_body));
            trak_body.extend_from_slice(&build_box(b"mdia", &mdia_body));
            moov_body.extend_from_slice(&build_box(b"trak", &trak_body));
        }
        build_box(b"moov", &moov_body)
    };

    let moov_pass1 = build_moov(0);
    let mdat_data_start = ftyp.len() as u64 + moov_pass1.len() as u64 + 16;
    let moov = build_moov(mdat_data_start);
    debug_assert_eq!(moov.len(), moov_pass1.len());

    // 4. Write ftyp + moov + 64-bit mdat header + interleaved sample payloads
    let mut out = BufWriter::with_capacity(256 * 1024, File::create(out_path)?);
    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    out.write_all(&1u32.to_be_bytes())?; // largesize marker
    out.write_all(b"mdat")?;
    out.write_all(&(mdat_payload_len + 16).to_be_bytes())?;

    let mut open_files: HashMap<usize, File> = HashMap::new();
    let mut copy_buf = vec![0u8; 256 * 1024];

    for ch in &chunks {
        let track = &tracks[ch.track_idx];
        let slice = &track.samples[ch.sample_start..ch.sample_start + ch.sample_count];
        for s in slice {
            if s.size == 0 {
                continue;
            }
            // Keep open file count bounded (for HLS streams with 500+ segments)
            if !open_files.contains_key(&s.file_idx) {
                if open_files.len() >= 16 {
                    open_files.clear();
                }
                let f = File::open(&pool.paths[s.file_idx])?;
                open_files.insert(s.file_idx, f);
            }
            let src = open_files.get_mut(&s.file_idx).unwrap();
            src.seek(SeekFrom::Start(s.offset))?;
            let mut rem = s.size as usize;
            while rem > 0 {
                let take = rem.min(copy_buf.len());
                src.read_exact(&mut copy_buf[..take])?;
                out.write_all(&copy_buf[..take])?;
                rem -= take;
            }
        }
    }
    out.flush()?;
    Ok(())
}

// ============================================================================
// High-Level Entry Points for Haul
// ============================================================================

/// Join a video MP4 file and an audio MP4/M4A file (e.g. YouTube adaptive streams)
/// into a single fast-start MP4 file with zero ffmpeg.
pub fn mux_video_audio_mp4(video_path: &Path, audio_path: &Path, out_path: &Path) -> Result<()> {
    let mut pool = SourcePool::new();
    let mut v_tracks = demux_mp4_sequence(&mut pool, &[video_path.to_path_buf()])?;
    let mut a_tracks = demux_mp4_sequence(&mut pool, &[audio_path.to_path_buf()])?;
    let mut tracks = Vec::new();
    if let Some(vt) = v_tracks.drain(..).find(|t| t.handler == *b"vide") {
        tracks.push(vt);
    }
    if let Some(at) = a_tracks.drain(..).find(|t| t.handler == *b"soun") {
        tracks.push(at);
    }
    if tracks.is_empty() {
        bail!("Could not find video or audio tracks to mux");
    }
    write_mp4(&pool, &tracks, out_path)
}

/// Mux downloaded segment sequences (video and optional separate audio) of MP4/fMP4,
/// MPEG-TS, or ADTS AAC into a clean fast-start MP4/M4A file.
pub fn mux_segments(
    video_files: &[PathBuf],
    video_discontinuities: &HashSet<usize>,
    audio_files: &[PathBuf],
    audio_discontinuities: &HashSet<usize>,
    work_dir: &Path,
    fallback_dims: Option<(u16, u16)>,
    out_path: &Path,
) -> Result<()> {
    let mut pool = SourcePool::new();
    let mut tracks = Vec::new();

    if !video_files.is_empty() {
        let fmt = sniff_format(&video_files[0])?;
        let mut vt = match fmt {
            SegmentFormat::Mp4 => demux_mp4_sequence(&mut pool, video_files)?,
            SegmentFormat::MpegTs => demux_ts_sequence(
                &mut pool,
                video_files,
                video_discontinuities,
                &work_dir.join("ts_vid.raw"),
                fallback_dims,
            )?,
            SegmentFormat::AdtsAac => vec![demux_adts_sequence(&mut pool, video_files, &work_dir.join("adts_v.raw"))?],
        };
        // If we have a separate audio rendition, keep only the video track from video_files
        if !audio_files.is_empty() {
            vt.retain(|t| t.handler == *b"vide");
        }
        tracks.extend(vt);
    }

    if !audio_files.is_empty() {
        let fmt = sniff_format(&audio_files[0])?;
        let mut at = match fmt {
            SegmentFormat::Mp4 => demux_mp4_sequence(&mut pool, audio_files)?,
            SegmentFormat::MpegTs => demux_ts_sequence(
                &mut pool,
                audio_files,
                audio_discontinuities,
                &work_dir.join("ts_aud.raw"),
                None,
            )?,
            SegmentFormat::AdtsAac => vec![demux_adts_sequence(&mut pool, audio_files, &work_dir.join("adts_a.raw"))?],
        };
        at.retain(|t| t.handler == *b"soun");
        tracks.extend(at);
    }

    if tracks.is_empty() {
        bail!("No video or audio tracks found in downloaded segments");
    }
    write_mp4(&pool, &tracks, out_path)
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes128_nist_fips197_and_cbc_roundtrip() {
        // FIPS-197 Appendix B test vector
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let pt: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d,
            0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07, 0x34,
        ];
        let ct_expected: [u8; 16] = [
            0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb,
            0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a, 0x0b, 0x32,
        ];
        let rks = aes128_expand_key(&key);
        let ct = aes128_encrypt_block(&pt, &rks);
        assert_eq!(ct, ct_expected);
        assert_eq!(aes128_decrypt_block(&ct, &rks), pt);

        // Multi-block CBC with PKCS#7 padding
        let iv: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let msg = b"Haul native HLS AES-128-CBC test payload!";
        let pad = 16 - (msg.len() % 16);
        let mut padded = msg.to_vec();
        padded.extend(std::iter::repeat(pad as u8).take(pad));
        let mut cipher = Vec::new();
        let mut prev = iv;
        for chunk in padded.chunks_exact(16) {
            let mut blk = [0u8; 16];
            for i in 0..16 {
                blk[i] = chunk[i] ^ prev[i];
            }
            let enc = aes128_encrypt_block(&blk, &rks);
            cipher.extend_from_slice(&enc);
            prev = enc;
        }
        let plain = aes128_cbc_decrypt(&key, &iv, &cipher).unwrap();
        assert_eq!(plain, msg);
    }

    fn make_ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; 188] {
        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        if payload.len() < 184 {
            // adaptation field padding
            let pad = 184 - payload.len();
            pkt[3] = 0x30 | (cc & 0x0F);
            pkt[4] = (pad - 1) as u8;
            if pad >= 2 {
                pkt[5] = 0x00;
                for b in &mut pkt[6..4 + pad] {
                    *b = 0xFF;
                }
            }
            pkt[4 + pad..188].copy_from_slice(payload);
        } else {
            pkt[3] = 0x10 | (cc & 0x0F);
            pkt[4..188].copy_from_slice(&payload[..184]);
        }
        pkt
    }

    fn encode_pts(marker_hi: u8, pts: u64) -> [u8; 5] {
        [
            (marker_hi << 4) | (((pts >> 30) as u8 & 0x07) << 1) | 1,
            ((pts >> 22) & 0xFF) as u8,
            (((pts >> 15) as u8 & 0x7F) << 1) | 1,
            ((pts >> 7) & 0xFF) as u8,
            (((pts as u8) & 0x7F) << 1) | 1,
        ]
    }

    #[test]
    fn ts_to_mp4_and_mp4_video_audio_mux_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("haul_mux_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Build a valid synthetic MPEG-TS file with PAT + PMT + H.264 (SPS+PPS+IDR+P) + ADTS AAC
        let mut ts_bytes = Vec::new();
        // PAT: program 1 -> PMT PID 0x0100
        let pat = [0x00, 0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xE1, 0x00, 0, 0, 0, 0];
        ts_bytes.extend_from_slice(&make_ts_packet(0x0000, true, 0, &pat));
        // PMT: H.264 on PID 0x0101, AAC on PID 0x0102
        let pmt = [
            0x00, 0x02, 0xB0, 0x17, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x01, 0xF0, 0x00,
            0x1B, 0xE1, 0x01, 0xF0, 0x00, // H.264
            0x0F, 0xE1, 0x02, 0xF0, 0x00, // AAC
            0, 0, 0, 0,
        ];
        ts_bytes.extend_from_slice(&make_ts_packet(0x0100, true, 0, &pmt));

        // Minimal H.264 Baseline SPS (640x360) + PPS + IDR frame
        let sps: &[u8] = &[0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x00, 0xA0, 0x2F, 0xFE, 0x58, 0x40, 0x00, 0x00, 0x03, 0x00, 0x40, 0x00, 0x00, 0x0F, 0x03, 0xC5, 0x8B, 0x65, 0x80];
        let pps: &[u8] = &[0x68, 0xCE, 0x3C, 0x80];
        let idr: &[u8] = &[0x65, 0x88, 0x84, 0x00, 0x11, 0x22, 0x33, 0x44];
        let pframe: &[u8] = &[0x41, 0x9A, 0x22, 0x33, 0x44, 0x55];

        let mut pes_v1 = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x80, 0x05];
        pes_v1.extend_from_slice(&encode_pts(0x02, 90_000));
        pes_v1.extend_from_slice(&[0, 0, 0, 1]);
        pes_v1.extend_from_slice(sps);
        pes_v1.extend_from_slice(&[0, 0, 0, 1]);
        pes_v1.extend_from_slice(pps);
        pes_v1.extend_from_slice(&[0, 0, 0, 1]);
        pes_v1.extend_from_slice(idr);
        ts_bytes.extend_from_slice(&make_ts_packet(0x0101, true, 0, &pes_v1));

        let mut pes_v2 = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x80, 0x05];
        pes_v2.extend_from_slice(&encode_pts(0x02, 93_000));
        pes_v2.extend_from_slice(&[0, 0, 0, 1]);
        pes_v2.extend_from_slice(pframe);
        ts_bytes.extend_from_slice(&make_ts_packet(0x0101, true, 1, &pes_v2));

        // ADTS AAC frame: AAC-LC (profile=1), 44100 Hz (freq_idx=4), stereo (chan=2), total len = 7 + 8 = 15
        let aac_payload = [0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04];
        let flen = 7 + aac_payload.len();
        let adts_hdr = [
            0xFF,
            0xF1,
            (1 << 6) | (4 << 2),
            (2 << 6) | ((flen >> 11) as u8 & 0x03),
            ((flen >> 3) & 0xFF) as u8,
            (((flen & 0x07) as u8) << 5) | 0x1F,
            0xFC,
        ];
        let mut pes_a = vec![0x00, 0x00, 0x01, 0xC0, 0x00, 0x00, 0x80, 0x80, 0x05];
        pes_a.extend_from_slice(&encode_pts(0x02, 90_000));
        pes_a.extend_from_slice(&adts_hdr);
        pes_a.extend_from_slice(&aac_payload);
        pes_a.extend_from_slice(&adts_hdr);
        pes_a.extend_from_slice(&aac_payload);
        ts_bytes.extend_from_slice(&make_ts_packet(0x0102, true, 0, &pes_a));

        let ts_path = tmp.join("seg0.ts");
        std::fs::write(&ts_path, &ts_bytes).unwrap();
        assert_eq!(sniff_format(&ts_path).unwrap(), SegmentFormat::MpegTs);

        let mp4_path = tmp.join("out.mp4");
        mux_segments(&[ts_path], &HashSet::new(), &[], &HashSet::new(), &tmp, Some((640, 360)), &mp4_path).unwrap();
        assert_eq!(sniff_format(&mp4_path).unwrap(), SegmentFormat::Mp4);

        // Re-demux the generated MP4 and verify both tracks & exact sample data!
        let mut pool = SourcePool::new();
        let tracks = demux_mp4_sequence(&mut pool, &[mp4_path.clone()]).unwrap();
        assert_eq!(tracks.len(), 2);
        let vt = tracks.iter().find(|t| t.handler == *b"vide").unwrap();
        let at = tracks.iter().find(|t| t.handler == *b"soun").unwrap();
        assert_eq!(vt.samples.len(), 2);
        assert!(vt.samples[0].is_sync);
        assert!(!vt.samples[1].is_sync);
        assert_eq!(vt.samples[0].duration, 3000);
        assert_eq!(at.samples.len(), 2);
        assert_eq!(at.timescale, 44100);
        assert_eq!(at.samples[0].size, 8);

        // Verify audio sample bytes match verbatim
        let mut f = File::open(&mp4_path).unwrap();
        let got_aac = read_slice(&mut f, at.samples[0].offset, at.samples[0].size as usize).unwrap();
        assert_eq!(got_aac, aac_payload);

        // Test splitting into video-only MP4 and audio-only MP4, then re-muxing via mux_video_audio_mp4
        let v_only = tmp.join("v.mp4");
        let a_only = tmp.join("a.m4a");
        write_mp4(&pool, &[vt.clone()], &v_only).unwrap();
        write_mp4(&pool, &[at.clone()], &a_only).unwrap();

        let combined = tmp.join("combined.mp4");
        mux_video_audio_mp4(&v_only, &a_only, &combined).unwrap();
        let mut pool2 = SourcePool::new();
        let tracks2 = demux_mp4_sequence(&mut pool2, &[combined]).unwrap();
        assert_eq!(tracks2.len(), 2);
        assert_eq!(tracks2[0].samples.len(), 2);
        assert_eq!(tracks2[1].samples.len(), 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fmp4_init_and_moof_mdat_remux() {
        let tmp = std::env::temp_dir().join(format!("haul_fmp4_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Build an init segment (ftyp + moov with empty stbl + mvex/trex)
        let sps: &[u8] = &[0x67, 0x64, 0x00, 0x1F];
        let pps: &[u8] = &[0x68, 0xEE, 0x3C, 0x80];
        let stsd = build_avc1_stsd(sps, pps, 1280, 720);
        let empty_stts = build_fullbox(b"stts", 0, 0, &0u32.to_be_bytes());
        let empty_stsc = build_fullbox(b"stsc", 0, 0, &0u32.to_be_bytes());
        let empty_stsz = build_fullbox(b"stsz", 0, 0, &[0u8; 8]);
        let empty_stco = build_fullbox(b"stco", 0, 0, &0u32.to_be_bytes());
        let mut stbl_b = stsd;
        stbl_b.extend_from_slice(&empty_stts);
        stbl_b.extend_from_slice(&empty_stsc);
        stbl_b.extend_from_slice(&empty_stsz);
        stbl_b.extend_from_slice(&empty_stco);
        let url_b = build_fullbox(b"url ", 0, 1, &[]);
        let mut dref_b = 1u32.to_be_bytes().to_vec();
        dref_b.extend_from_slice(&url_b);
        let mut minf_b = build_fullbox(b"vmhd", 0, 1, &[0u8; 8]);
        minf_b.extend_from_slice(&build_box(b"dinf", &build_fullbox(b"dref", 0, 0, &dref_b)));
        minf_b.extend_from_slice(&build_box(b"stbl", &stbl_b));

        let mut mdhd = vec![0u8; 20];
        mdhd[8..12].copy_from_slice(&30_000u32.to_be_bytes()); // timescale = 30000
        let mut hdlr = vec![0u8; 21];
        hdlr[4..8].copy_from_slice(b"vide");
        let mut mdia_b = build_fullbox(b"mdhd", 0, 0, &mdhd);
        mdia_b.extend_from_slice(&build_fullbox(b"hdlr", 0, 0, &hdlr));
        mdia_b.extend_from_slice(&build_box(b"minf", &minf_b));

        let mut tkhd = vec![0u8; 80];
        tkhd[8..12].copy_from_slice(&1u32.to_be_bytes()); // track_id = 1
        tkhd[72..76].copy_from_slice(&(1280u32 << 16).to_be_bytes());
        tkhd[76..80].copy_from_slice(&(720u32 << 16).to_be_bytes());
        let mut trak_b = build_fullbox(b"tkhd", 0, 3, &tkhd);
        trak_b.extend_from_slice(&build_box(b"mdia", &mdia_b));

        let mut trex = Vec::new();
        trex.extend_from_slice(&1u32.to_be_bytes()); // track_id
        trex.extend_from_slice(&1u32.to_be_bytes()); // sdi
        trex.extend_from_slice(&1000u32.to_be_bytes()); // default dur
        trex.extend_from_slice(&0u32.to_be_bytes()); // default size
        trex.extend_from_slice(&0u32.to_be_bytes()); // default flags
        let mvex_b = build_box(b"mvex", &build_fullbox(b"trex", 0, 0, &trex));

        let mut mvhd = vec![0u8; 96];
        mvhd[8..12].copy_from_slice(&1000u32.to_be_bytes());
        let mut moov_b = build_fullbox(b"mvhd", 0, 0, &mvhd);
        moov_b.extend_from_slice(&build_box(b"trak", &trak_b));
        moov_b.extend_from_slice(&mvex_b);

        let mut init_bytes = build_box(b"ftyp", b"isom\0\0\x02\0isomiso6");
        init_bytes.extend_from_slice(&build_box(b"moov", &moov_b));
        let init_path = tmp.join("init.mp4");
        std::fs::write(&init_path, &init_bytes).unwrap();

        // Build a media segment (moof + mdat) with 2 samples
        let s1 = b"\x00\x00\x00\x04\x65\xAA\xBB\xCC";
        let s2 = b"\x00\x00\x00\x03\x41\x11\x22";
        let tfhd = build_fullbox(b"tfhd", 0, 0x020000, &1u32.to_be_bytes()); // default_base_is_moof
        let mfhd = build_fullbox(b"mfhd", 0, 0, &1u32.to_be_bytes());

        let make_moof = |data_off: i32| {
            let mut trun = Vec::new();
            trun.extend_from_slice(&2u32.to_be_bytes()); // 2 samples
            trun.extend_from_slice(&data_off.to_be_bytes());
            // sample 1: size + flags (sync)
            trun.extend_from_slice(&(s1.len() as u32).to_be_bytes());
            trun.extend_from_slice(&0x0200_0000u32.to_be_bytes());
            // sample 2: size + flags (non-sync bit 16)
            trun.extend_from_slice(&(s2.len() as u32).to_be_bytes());
            trun.extend_from_slice(&0x0101_0000u32.to_be_bytes());
            let trun_box = build_fullbox(b"trun", 0, 0x000001 | 0x000200 | 0x000400, &trun);
            let mut traf_b = tfhd.clone();
            traf_b.extend_from_slice(&trun_box);
            let mut moof_b = mfhd.clone();
            moof_b.extend_from_slice(&build_box(b"traf", &traf_b));
            build_box(b"moof", &moof_b)
        };
        let moof_len = make_moof(0).len() as i32;
        let moof = make_moof(moof_len + 8);
        let mut mdat_p = Vec::new();
        mdat_p.extend_from_slice(s1);
        mdat_p.extend_from_slice(s2);
        let mut seg_bytes = moof;
        seg_bytes.extend_from_slice(&build_box(b"mdat", &mdat_p));
        let seg_path = tmp.join("seg1.m4s");
        std::fs::write(&seg_path, &seg_bytes).unwrap();

        let out_path = tmp.join("remuxed.mp4");
        mux_segments(&[init_path, seg_path], &HashSet::new(), &[], &HashSet::new(), &tmp, None, &out_path).unwrap();

        let mut pool = SourcePool::new();
        let tracks = demux_mp4_sequence(&mut pool, &[out_path.clone()]).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].samples.len(), 2);
        assert!(tracks[0].samples[0].is_sync);
        assert!(!tracks[0].samples[1].is_sync);
        let mut f = File::open(&out_path).unwrap();
        assert_eq!(read_slice(&mut f, tracks[0].samples[0].offset, s1.len()).unwrap(), s1);
        assert_eq!(read_slice(&mut f, tracks[0].samples[1].offset, s2.len()).unwrap(), s2);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
