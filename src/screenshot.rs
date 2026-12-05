//! Native cross-session Windows desktop screenshot capture (zero external crates).
//!
//! Captures the virtual desktop (all monitors), primary monitor, or a rectangular region
//! of any logged-on Windows WTS session (Console or RDP) by running a silent in-session
//! helper via `win_runas` (`winsta0\default`) and encoding directly to lossless PNG using
//! `flate2`.

use flate2::write::ZlibEncoder;
use flate2::Compression;
#[cfg(windows)]
use serde_json::json;
#[cfg(windows)]
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::fs;
use std::io::Write;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
}

#[cfg(windows)]
impl ImageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenshotArgs {
    pub active: bool,
    pub session_id: Option<u32>,
    pub user: Option<String>,
    pub hwnd: Option<isize>,
    pub out_path: Option<PathBuf>,
    pub primary_only: bool,
    pub region: Option<CaptureRegion>,
    pub max_width: Option<u32>,
    pub include_base64: bool,
    pub capture_here: bool,
    pub format: ImageFormat,
    pub quality: u8,
    pub include_overlay: bool,
}

impl ScreenshotArgs {
    pub fn effective_quality(&self) -> u8 {
        if self.quality == 0 {
            75
        } else {
            self.quality.clamp(1, 100)
        }
    }
}

pub fn usage_text() -> &'static str {
    "Usage:\n\
  screenshot [--active | --session <id> | --user <name>] [--out <file.png|file.jpg>]\n\
             [--primary | --region <x,y,w,h>] [--max-width <px>]\n\
             [--format <png|jpeg>] [--quality <1-100>] [--include-overlay] [--base64]\n\
\n\
Captures a PNG or compact Baseline JPEG screenshot of the target Windows interactive session (default: --active, png).\n"
}

pub fn is_screenshot_command(cmd: &str) -> bool {
    let t = cmd.trim_start();
    t == "screenshot"
        || t.starts_with("screenshot ")
        || t == "session-screenshot"
        || t.starts_with("session-screenshot ")
}

fn split_args(line: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.trim().chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(&nc) = chars.peek() {
                    if nc == '"' || nc == '\\' {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                ' ' | '\t' | '\r' | '\n' => {
                    if !cur.is_empty() {
                        parts.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in screenshot arguments".to_string());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    Ok(parts)
}

fn parse_region(s: &str) -> Result<CaptureRegion, String> {
    let nums: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
    if nums.len() != 4 {
        return Err(format!("invalid --region '{}': expected x,y,w,h", s));
    }
    let x: i32 = nums[0].parse().map_err(|_| format!("invalid region x '{}'", nums[0]))?;
    let y: i32 = nums[1].parse().map_err(|_| format!("invalid region y '{}'", nums[1]))?;
    let width: u32 = nums[2].parse().map_err(|_| format!("invalid region width '{}'", nums[2]))?;
    let height: u32 = nums[3].parse().map_err(|_| format!("invalid region height '{}'", nums[3]))?;
    if width == 0 || height == 0 {
        return Err("region width and height must be > 0".to_string());
    }
    Ok(CaptureRegion { x, y, width, height })
}

pub fn parse_screenshot_tokens(tokens: &[String]) -> Result<ScreenshotArgs, String> {
    let mut out = ScreenshotArgs::default();
    let mut explicit_format = false;
    let mut i = 0usize;
    if let Some(first) = tokens.first() {
        if first.eq_ignore_ascii_case("screenshot")
            || first.eq_ignore_ascii_case("session-screenshot")
        {
            i = 1;
        }
    }
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--active" => out.active = true,
            "--primary" => out.primary_only = true,
            "--base64" => out.include_base64 = true,
            "--capture-here" => out.capture_here = true,
            "--include-overlay" => out.include_overlay = true,
            "--format" => {
                i += 1;
                let v = tokens
                    .get(i)
                    .ok_or_else(|| "missing value for --format".to_string())?;
                out.format = match v.trim().to_ascii_lowercase().as_str() {
                    "png" => ImageFormat::Png,
                    "jpg" | "jpeg" => ImageFormat::Jpeg,
                    _ => return Err(format!("invalid --format '{}': expected png or jpeg", v)),
                };
                explicit_format = true;
            }
            "--quality" => {
                i += 1;
                let v = tokens
                    .get(i)
                    .ok_or_else(|| "missing value for --quality".to_string())?;
                let q: u8 = v
                    .parse()
                    .map_err(|_| format!("invalid --quality '{}': expected 1..100", v))?;
                if !(1..=100).contains(&q) {
                    return Err("--quality must be between 1 and 100".to_string());
                }
                out.quality = q;
            }
            "--session" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --session".to_string())?;
                out.session_id = Some(
                    v.parse::<u32>()
                        .map_err(|_| format!("invalid --session id '{}'", v))?,
                );
            }
            "--user" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --user".to_string())?;
                out.user = Some(v.clone());
            }
            "--hwnd" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --hwnd".to_string())?;
                let h = if let Some(hx) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                    isize::from_str_radix(hx, 16).map_err(|_| format!("invalid --hwnd '{}'", v))?
                } else {
                    v.parse::<isize>().map_err(|_| format!("invalid --hwnd '{}'", v))?
                };
                out.hwnd = Some(h);
            }
            "-o" | "--out" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --out".to_string())?;
                out.out_path = Some(PathBuf::from(v));
            }
            "--region" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --region".to_string())?;
                out.region = Some(parse_region(v)?);
            }
            "--max-width" => {
                i += 1;
                let v = tokens
                    .get(i)
                    .ok_or_else(|| "missing value for --max-width".to_string())?;
                let mw: u32 = v
                    .parse()
                    .map_err(|_| format!("invalid --max-width '{}'", v))?;
                if mw == 0 {
                    return Err("--max-width must be > 0".to_string());
                }
                out.max_width = Some(mw);
            }
            other => {
                if !other.starts_with('-') && out.out_path.is_none() {
                    out.out_path = Some(PathBuf::from(other));
                } else {
                    return Err(format!("unknown screenshot option '{}'", other));
                }
            }
        }
        i += 1;
    }
    if !explicit_format {
        if let Some(ref p) = out.out_path {
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
                    out.format = ImageFormat::Jpeg;
                }
            }
        }
    }
    if !out.active && out.session_id.is_none() && out.user.is_none() {
        out.active = true;
    }
    Ok(out)
}

pub fn parse_screenshot_line(line: &str) -> Result<ScreenshotArgs, String> {
    let tokens = split_args(line)?;
    parse_screenshot_tokens(&tokens)
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(payload);
    let crc = crc32_ieee(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Box-filter downsample RGB24 image proportionally if `width > max_width`.
pub fn downsample_rgb(width: u32, height: u32, rgb: &[u8], max_width: u32) -> (u32, u32, Vec<u8>) {
    if width <= max_width || max_width == 0 || width == 0 || height == 0 {
        return (width, height, rgb.to_vec());
    }
    let dst_w = max_width;
    let dst_h = (((height as u64) * (dst_w as u64) + (width as u64) / 2) / (width as u64)).max(1) as u32;
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];
    let src_w = width as usize;
    let src_h = height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    for dy in 0..dh {
        let sy0 = (dy * src_h) / dh;
        let sy1 = (((dy + 1) * src_h) / dh).max(sy0 + 1).min(src_h);
        for dx in 0..dw {
            let sx0 = (dx * src_w) / dw;
            let sx1 = (((dx + 1) * src_w) / dw).max(sx0 + 1).min(src_w);
            let mut r_sum: u64 = 0;
            let mut g_sum: u64 = 0;
            let mut b_sum: u64 = 0;
            let mut count: u64 = 0;
            for sy in sy0..sy1 {
                let row = sy * src_w * 3;
                for sx in sx0..sx1 {
                    let idx = row + sx * 3;
                    r_sum += rgb[idx] as u64;
                    g_sum += rgb[idx + 1] as u64;
                    b_sum += rgb[idx + 2] as u64;
                    count += 1;
                }
            }
            let oidx = (dy * dw + dx) * 3;
            out[oidx] = (r_sum / count) as u8;
            out[oidx + 1] = (g_sum / count) as u8;
            out[oidx + 2] = (b_sum / count) as u8;
        }
    }
    (dst_w, dst_h, out)
}

/// Encode an RGB24 buffer (`width * height * 3` bytes) into a standard lossless PNG.
pub fn encode_rgb_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(3))
        .ok_or_else(|| "image dimensions overflow".to_string())?;
    if width == 0 || height == 0 || rgb.len() != expected {
        return Err(format!(
            "invalid RGB buffer size: got {}, expected {} ({}x{}x3)",
            rgb.len(),
            expected,
            width,
            height
        ));
    }

    let mut png = Vec::with_capacity(expected / 4 + 128);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);

    let row_bytes = (width as usize) * 3;
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(expected / 4), Compression::default());
    for y in 0..(height as usize) {
        encoder
            .write_all(&[0u8]) // filter type 0 (None)
            .map_err(|e| format!("png zlib write error: {}", e))?;
        let start = y * row_bytes;
        encoder
            .write_all(&rgb[start..start + row_bytes])
            .map_err(|e| format!("png zlib row error: {}", e))?;
    }
    let idat = encoder
        .finish()
        .map_err(|e| format!("png zlib finish error: {}", e))?;
    push_png_chunk(&mut png, b"IDAT", &idat);
    push_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

const ZIGZAG_TO_NATURAL: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

const STD_LUMA_QUANT: [i32; 64] = [
    16, 11, 10, 16,  24,  40,  51,  61,
    12, 12, 14, 19,  26,  58,  60,  55,
    14, 13, 16, 24,  40,  57,  69,  56,
    14, 17, 22, 29,  51,  87,  80,  62,
    18, 22, 37, 56,  68, 109, 103,  77,
    24, 35, 55, 64,  81, 104, 113,  92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103,  99,
];

const STD_CHROMA_QUANT: [i32; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
      1,   2,   3,   0,   4,  17,   5,  18,  33,  49,  65,   6,  19,  81,  97,   7,
     34, 113,  20,  50, 129, 145, 161,   8,  35,  66, 177, 193,  21,  82, 209, 240,
     36,  51,  98, 114, 130,   9,  10,  22,  23,  24,  25,  26,  37,  38,  39,  40,
     41,  42,  52,  53,  54,  55,  56,  57,  58,  67,  68,  69,  70,  71,  72,  73,
     74,  83,  84,  85,  86,  87,  88,  89,  90,  99, 100, 101, 102, 103, 104, 105,
    106, 115, 116, 117, 118, 119, 120, 121, 122, 131, 132, 133, 134, 135, 136, 137,
    138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165, 166, 167,
    168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195, 196, 197,
    198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218, 225, 226,
    227, 228, 229, 230, 231, 232, 233, 234, 241, 242, 243, 244, 245, 246, 247, 248,
    249, 250,
];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
      0,   1,   2,   3,  17,   4,   5,  33,  49,   6,  18,  65,  81,   7,  97, 113,
     19,  34,  50, 129,   8,  20,  66, 145, 161, 177, 193,   9,  35,  51,  82, 240,
     21,  98, 114, 209,  10,  22,  36,  52, 225,  37, 241,  23,  24,  25,  26,  38,
     39,  40,  41,  42,  53,  54,  55,  56,  57,  58,  67,  68,  69,  70,  71,  72,
     73,  74,  83,  84,  85,  86,  87,  88,  89,  90,  99, 100, 101, 102, 103, 104,
    105, 106, 115, 116, 117, 118, 119, 120, 121, 122, 130, 131, 132, 133, 134, 135,
    136, 137, 138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165,
    166, 167, 168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195,
    196, 197, 198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218,
    226, 227, 228, 229, 230, 231, 232, 233, 234, 242, 243, 244, 245, 246, 247, 248,
    249, 250,
];

fn build_huff_lut(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut lut = [(0u16, 0u8); 256];
    let mut code: u32 = 0;
    let mut idx = 0usize;
    for len in 1u8..=16 {
        let cnt = bits[(len - 1) as usize] as usize;
        for _ in 0..cnt {
            lut[vals[idx] as usize] = (code as u16, len);
            code += 1;
            idx += 1;
        }
        code <<= 1;
    }
    lut
}

#[inline]
fn jpeg_mag_cat(v: i32) -> (u8, u16) {
    if v == 0 {
        return (0, 0);
    }
    let av = v.unsigned_abs();
    let nbits = (32 - av.leading_zeros()) as u8;
    let bits = if v > 0 {
        v as u16
    } else {
        (((1i32 << nbits) - 1) + v) as u16
    };
    (nbits, bits)
}

struct JpegBitWriter {
    out: Vec<u8>,
    bit_buf: u64,
    bit_cnt: u8,
}

impl JpegBitWriter {
    #[inline]
    fn put_bits(&mut self, val: u16, nbits: u8) {
        if nbits == 0 {
            return;
        }
        let mask = (1u64 << nbits) - 1;
        self.bit_buf = (self.bit_buf << nbits) | ((val as u64) & mask);
        self.bit_cnt += nbits;
        while self.bit_cnt >= 8 {
            self.bit_cnt -= 8;
            let b = ((self.bit_buf >> self.bit_cnt) & 0xFF) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0x00);
            }
        }
        if self.bit_cnt > 0 {
            self.bit_buf &= (1u64 << self.bit_cnt) - 1;
        } else {
            self.bit_buf = 0;
        }
    }

    fn flush_pad_ones(&mut self) {
        if self.bit_cnt > 0 {
            let pad = 8 - self.bit_cnt;
            self.put_bits(((1u16 << pad) - 1) as u16, pad);
        }
    }
}

fn fdct8x8(blk: &[f32; 64], cos_lut: &[[f32; 8]; 8]) -> [f32; 64] {
    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        let row = y * 8;
        for u in 0..8 {
            let mut s = 0.0f32;
            for x in 0..8 {
                s += blk[row + x] * cos_lut[u][x];
            }
            tmp[row + u] = s;
        }
    }
    let mut out = [0.0f32; 64];
    for x in 0..8 {
        for v in 0..8 {
            let mut s = 0.0f32;
            for y in 0..8 {
                s += tmp[y * 8 + x] * cos_lut[v][y];
            }
            out[v * 8 + x] = s;
        }
    }
    out
}

fn encode_jpeg_block(
    bw: &mut JpegBitWriter,
    blk: &[f32; 64],
    cos_lut: &[[f32; 8]; 8],
    qt_zz: &[u8; 64],
    prev_dc: i32,
    dc_lut: &[(u16, u8); 256],
    ac_lut: &[(u16, u8); 256],
) -> i32 {
    let dct = fdct8x8(blk, cos_lut);
    let mut zz = [0i32; 64];
    zz[0] = (dct[0] / (qt_zz[0] as f32)).round().clamp(-1023.0, 1023.0) as i32;
    for i in 1..64 {
        let nat = ZIGZAG_TO_NATURAL[i];
        zz[i] = (dct[nat] / (qt_zz[i] as f32)).round().clamp(-1023.0, 1023.0) as i32;
    }

    let diff = (zz[0] - prev_dc).clamp(-2047, 2047);
    let (dc_cat, dc_bits) = jpeg_mag_cat(diff);
    let (dc_code, dc_len) = dc_lut[dc_cat as usize];
    bw.put_bits(dc_code, dc_len);
    bw.put_bits(dc_bits, dc_cat);

    let mut last_nz = 0usize;
    for k in (1..64).rev() {
        if zz[k] != 0 {
            last_nz = k;
            break;
        }
    }
    if last_nz == 0 {
        let (eob_c, eob_l) = ac_lut[0x00];
        bw.put_bits(eob_c, eob_l);
        return zz[0];
    }

    let mut zero_run = 0u8;
    for &v in &zz[1..=last_nz] {
        if v == 0 {
            zero_run += 1;
        } else {
            while zero_run >= 16 {
                let (zrl_c, zrl_l) = ac_lut[0xF0];
                bw.put_bits(zrl_c, zrl_l);
                zero_run -= 16;
            }
            let (ac_cat, ac_bits) = jpeg_mag_cat(v);
            let sym = ((zero_run << 4) | ac_cat) as usize;
            let (ac_c, ac_l) = ac_lut[sym];
            bw.put_bits(ac_c, ac_l);
            bw.put_bits(ac_bits, ac_cat);
            zero_run = 0;
        }
    }
    if last_nz < 63 {
        let (eob_c, eob_l) = ac_lut[0x00];
        bw.put_bits(eob_c, eob_l);
    }
    zz[0]
}

/// Encode an RGB24 buffer (`width * height * 3` bytes) into a standard JFIF 1.01 Baseline DCT JPEG.
pub fn encode_rgb_jpeg(width: u32, height: u32, rgb: &[u8], quality: u8) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(3))
        .ok_or_else(|| "image dimensions overflow".to_string())?;
    if width == 0 || height == 0 || width > 65535 || height > 65535 || rgb.len() != expected {
        return Err(format!(
            "invalid JPEG RGB buffer or dimensions: got {} bytes for {}x{}",
            rgb.len(),
            width,
            height
        ));
    }

    let q = quality.clamp(1, 100) as i32;
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let mut qt_y = [1u8; 64];
    let mut qt_c = [1u8; 64];
    for i in 0..64 {
        let nat = ZIGZAG_TO_NATURAL[i];
        qt_y[i] = ((STD_LUMA_QUANT[nat] * scale + 50) / 100).clamp(1, 255) as u8;
        qt_c[i] = ((STD_CHROMA_QUANT[nat] * scale + 50) / 100).clamp(1, 255) as u8;
    }

    let dc_y = build_huff_lut(&DC_LUMA_BITS, &DC_LUMA_VALS);
    let ac_y = build_huff_lut(&AC_LUMA_BITS, &AC_LUMA_VALS);
    let dc_c = build_huff_lut(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
    let ac_c = build_huff_lut(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

    let mut cos_lut = [[0.0f32; 8]; 8];
    let inv_sqrt2 = core::f32::consts::FRAC_1_SQRT_2;
    for u in 0..8 {
        let alpha = if u == 0 { inv_sqrt2 } else { 1.0 };
        for x in 0..8 {
            cos_lut[u][x] = 0.5
                * alpha
                * (((2 * x + 1) * u) as f32 * core::f32::consts::PI / 16.0).cos();
        }
    }

    let mut out = Vec::with_capacity(expected / 8 + 640);
    // SOI + APP0 (JFIF 1.01)
    out.extend_from_slice(&[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00,
        0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
    ]);
    // DQT (Luma=0, Chroma=1)
    for (tid, qt) in [(0u8, &qt_y), (1u8, &qt_c)] {
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, tid]);
        out.extend_from_slice(qt);
    }
    // SOF0 (Baseline DCT, 4:4:4 YCbCr for razor-sharp UI text & cursor outlines)
    let w16 = width as u16;
    let h16 = height as u16;
    out.extend_from_slice(&[
        0xFF,
        0xC0,
        0x00,
        17,
        8,
        (h16 >> 8) as u8,
        (h16 & 0xFF) as u8,
        (w16 >> 8) as u8,
        (w16 & 0xFF) as u8,
        3,
        1,
        0x11,
        0,
        2,
        0x11,
        1,
        3,
        0x11,
        1,
    ]);
    // DHT (4 standard tables)
    let dht_tables: [(u8, &[u8; 16], &[u8]); 4] = [
        (0x00, &DC_LUMA_BITS, &DC_LUMA_VALS),
        (0x10, &AC_LUMA_BITS, &AC_LUMA_VALS),
        (0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS),
        (0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS),
    ];
    for (tc_th, bits, vals) in dht_tables {
        let slen = (2 + 1 + 16 + vals.len()) as u16;
        out.extend_from_slice(&[0xFF, 0xC4, (slen >> 8) as u8, (slen & 0xFF) as u8, tc_th]);
        out.extend_from_slice(bits);
        out.extend_from_slice(vals);
    }
    // SOS
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut bw = JpegBitWriter {
        out,
        bit_buf: 0,
        bit_cnt: 0,
    };
    let w_usize = width as usize;
    let h_usize = height as usize;
    let mut prev_y = 0i32;
    let mut prev_cb = 0i32;
    let mut prev_cr = 0i32;

    let mut yb = [0.0f32; 64];
    let mut cbb = [0.0f32; 64];
    let mut crb = [0.0f32; 64];

    let mut by = 0usize;
    while by < h_usize {
        let mut bx = 0usize;
        while bx < w_usize {
            for ly in 0..8 {
                let py = (by + ly).min(h_usize - 1);
                let row_off = py * w_usize * 3;
                for lx in 0..8 {
                    let px = (bx + lx).min(w_usize - 1);
                    let idx = row_off + px * 3;
                    let r = rgb[idx] as f32;
                    let g = rgb[idx + 1] as f32;
                    let b = rgb[idx + 2] as f32;
                    let k = ly * 8 + lx;
                    yb[k] = 0.29900 * r + 0.58700 * g + 0.11400 * b - 128.0;
                    cbb[k] = -0.168736 * r - 0.331264 * g + 0.50000 * b;
                    crb[k] = 0.50000 * r - 0.418688 * g - 0.081312 * b;
                }
            }
            prev_y = encode_jpeg_block(&mut bw, &yb, &cos_lut, &qt_y, prev_y, &dc_y, &ac_y);
            prev_cb = encode_jpeg_block(&mut bw, &cbb, &cos_lut, &qt_c, prev_cb, &dc_c, &ac_c);
            prev_cr = encode_jpeg_block(&mut bw, &crb, &cos_lut, &qt_c, prev_cr, &dc_c, &ac_c);
            bx += 8;
        }
        by += 8;
    }

    bw.flush_pad_ones();
    bw.out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(bw.out)
}

#[cfg(windows)]
fn default_screenshot_path(session_tag: &str, format: ImageFormat) -> PathBuf {
    let dir = crate::sftp::default_transfer_dir();
    let _ = fs::create_dir_all(&dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    dir.join(format!(
        "dropbear-screenshot-{}-{}.{}",
        session_tag,
        ts,
        format.ext()
    ))
}

#[cfg(windows)]
fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

#[cfg(not(windows))]
pub fn execute_screenshot(_args: &ScreenshotArgs) -> Result<String, String> {
    Err("session screenshot capture is only supported on Windows".to_string())
}

#[cfg(windows)]
pub fn execute_screenshot(args: &ScreenshotArgs) -> Result<String, String> {
    imp::execute_screenshot_win(args)
}

pub fn run_screenshot_command_line(line: &str, cwd: Option<&std::path::Path>) -> crate::win_runas::RunasOutput {
    match parse_screenshot_line(line).and_then(|mut args| {
        if let (Some(cwd), Some(path)) = (cwd, &mut args.out_path) {
            *path = cwd.join(&*path);
        }
        execute_screenshot(&args)
    }) {
        Ok(json_out) => crate::win_runas::RunasOutput {
            stdout: format!("{}\n", json_out).into_bytes(),
            stderr: Vec::new(),
            exit_code: 0,
        },
        Err(e) => crate::win_runas::RunasOutput {
            stdout: Vec::new(),
            stderr: format!("{}\n", e).into_bytes(),
            exit_code: 1,
        },
    }
}

pub fn run_screenshot_cli(cli_args: &[String]) -> i32 {
    match parse_screenshot_tokens(cli_args).and_then(|a| execute_screenshot(&a)) {
        Ok(json_out) => {
            println!("{}", json_out);
            0
        }
        Err(e) => {
            eprintln!("screenshot error: {}", e);
            1
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ptr;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC,
        ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT,
        DIB_RGB_COLORS, HBITMAP, HDC, SRCCOPY,
    };
    use windows_sys::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetSystemMetrics, GetWindowRect, IsIconic, IsWindowVisible,
        SetProcessDPIAware, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    const PW_RENDERFULLCONTENT_FLAG: PRINT_WINDOW_FLAGS = 2;

    fn current_session_id() -> u32 {
        let mut sid: u32 = 0;
        unsafe {
            let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
        }
        sid
    }

    unsafe fn alloc_dib32(dc: HDC, w: i32, h: i32) -> Result<(HBITMAP, *mut u8), String> {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down BGRA32
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            return Err("CreateDIBSection failed".to_string());
        }
        Ok((hbmp, bits.cast::<u8>()))
    }

    fn has_non_black_pixels(bgra: &[u8]) -> bool {
        let step = (bgra.len() / 4096).max(4) & !3;
        let mut idx = 0usize;
        while idx + 2 < bgra.len() {
            if bgra[idx] != 0 || bgra[idx + 1] != 0 || bgra[idx + 2] != 0 {
                return true;
            }
            idx += step.max(4);
        }
        false
    }

    #[derive(Clone, Copy)]
    struct VisWin {
        hwnd: HWND,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    }

    unsafe extern "system" fn enum_vis_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
            return 1;
        }
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 4 || h <= 4 || r.left <= -20000 || r.top <= -20000 {
            return 1;
        }
        let mut cbuf = [0u16; 128];
        let clen = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
        if clen > 0 && crate::cua_overlay::is_cua_overlay_class(&String::from_utf16_lossy(&cbuf[..clen as usize])) {
            return 1;
        }
        let vec = &mut *(lparam as *mut Vec<VisWin>);
        vec.push(VisWin { hwnd, x: r.left, y: r.top, w, h });
        1
    }

    unsafe fn render_hwnd_via_print_window(hwnd: HWND, dst_dc: HDC, dst_x: i32, dst_y: i32, w: i32, h: i32) -> bool {
        let win_dc = CreateCompatibleDC(ptr::null_mut());
        if win_dc.is_null() {
            return false;
        }
        let Ok((wbmp, wbits)) = alloc_dib32(win_dc, w, h) else {
            DeleteDC(win_dc);
            return false;
        };
        let old = SelectObject(win_dc, wbmp);
        let mut ok = PrintWindow(hwnd, win_dc, PW_RENDERFULLCONTENT_FLAG) != 0;
        let slice = std::slice::from_raw_parts(wbits, (w as usize) * (h as usize) * 4);
        if !ok || !has_non_black_pixels(slice) {
            ok = PrintWindow(hwnd, win_dc, 0) != 0;
        }
        if ok {
            let _ = BitBlt(dst_dc, dst_x, dst_y, w, h, win_dc, 0, 0, SRCCOPY);
        }
        SelectObject(win_dc, old);
        DeleteObject(wbmp);
        DeleteDC(win_dc);
        ok
    }

    fn capture_desktop_here(args: &ScreenshotArgs) -> Result<String, String> {
        unsafe {
            let _ = SetProcessDPIAware();
        }
        let (x, y, w, h, mut mode) = if let Some(target_h) = args.hwnd {
            let mut r: RECT = unsafe { std::mem::zeroed() };
            if unsafe { GetWindowRect(target_h as HWND, &mut r) } == 0 {
                return Err(format!("GetWindowRect(hwnd={}) failed", target_h));
            }
            let rw = (r.right - r.left).max(1);
            let rh = (r.bottom - r.top).max(1);
            (r.left, r.top, rw, rh, "window")
        } else if let Some(ref r) = args.region {
            (r.x, r.y, r.width as i32, r.height as i32, "region")
        } else if args.primary_only {
            let w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1920);
            let h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1080);
            (0, 0, w, h, "primary")
        } else {
            let mut x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
            let mut y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
            let mut w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
            let mut h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
            if w <= 0 || h <= 0 {
                x = 0;
                y = 0;
                w = 1920;
                h = 1080;
            }
            (x, y, w, h, "virtual_desktop")
        };

        let (orig_w, orig_h) = (w as u32, h as u32);
        let byte_len = (orig_w as usize) * (orig_h as usize) * 4;
        let mut bgra = vec![0u8; byte_len];

        unsafe {
            let screen_dc = GetDC(ptr::null_mut());
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                if !screen_dc.is_null() {
                    ReleaseDC(ptr::null_mut(), screen_dc);
                }
                return Err("CreateCompatibleDC failed".to_string());
            }
            let (dib, bits_ptr) = match alloc_dib32(mem_dc, w, h) {
                Ok(v) => v,
                Err(e) => {
                    DeleteDC(mem_dc);
                    if !screen_dc.is_null() {
                        ReleaseDC(ptr::null_mut(), screen_dc);
                    }
                    return Err(e);
                }
            };
            let old_obj = SelectObject(mem_dc, dib);
            let mut captured = false;

            if let Some(target_h) = args.hwnd {
                // Prefer DWM offscreen PrintWindow(PW_RENDERFULLCONTENT) for bound window capture:
                // works even when occluded or when RDP session display is minimized/suppressed!
                if render_hwnd_via_print_window(target_h as HWND, mem_dc, 0, 0, w, h) {
                    let s = std::slice::from_raw_parts(bits_ptr, byte_len);
                    if has_non_black_pixels(s) {
                        captured = true;
                        mode = "print_window";
                    }
                }
                if !captured && !screen_dc.is_null() {
                    if BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT) != 0 {
                        captured = true;
                    }
                }
            } else {
                let cap_sid = current_session_id();
                if !args.include_overlay {
                    crate::cua_overlay::client::notify_capture_visibility(cap_sid, false);
                }
                if !screen_dc.is_null() {
                    if BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT) != 0 {
                        let s = std::slice::from_raw_parts(bits_ptr, byte_len);
                        if has_non_black_pixels(s) {
                            captured = true;
                        }
                    }
                }
                if !args.include_overlay {
                    crate::cua_overlay::client::notify_capture_visibility(cap_sid, true);
                }
                // Automatic fallback for minimized/suppressed RDP sessions:
                // composite all visible top-level windows back-to-front via PrintWindow!
                if !captured {
                    let mut wins: Vec<VisWin> = Vec::new();
                    EnumWindows(Some(enum_vis_cb), (&mut wins as *mut Vec<VisWin>) as LPARAM);
                    wins.reverse(); // Back-to-front Z-order
                    let mut any_ok = false;
                    for vw in wins {
                        if render_hwnd_via_print_window(vw.hwnd, mem_dc, vw.x - x, vw.y - y, vw.w, vw.h) {
                            any_ok = true;
                        }
                    }
                    if any_ok {
                        captured = true;
                        mode = "composited_windows";
                    }
                }
            }

            if captured {
                ptr::copy_nonoverlapping(bits_ptr, bgra.as_mut_ptr(), byte_len);
                if args.include_overlay && mode == "composited_windows" && args.hwnd.is_none() {
                    let _ = crate::cua_overlay::composite_live_overlay_onto_bgra(
                        current_session_id(),
                        x,
                        y,
                        orig_w,
                        orig_h,
                        &mut bgra,
                    );
                }
            }
            SelectObject(mem_dc, old_obj);
            DeleteObject(dib);
            DeleteDC(mem_dc);
            if !screen_dc.is_null() {
                ReleaseDC(ptr::null_mut(), screen_dc);
            }
            if !captured {
                return Err("BitBlt and PrintWindow fallback failed (desktop locked or no renderable windows)".to_string());
            }
        }

        // Convert BGRA -> RGB
        let mut rgb = Vec::with_capacity((orig_w as usize) * (orig_h as usize) * 3);
        for px in bgra.chunks_exact(4) {
            rgb.push(px[2]); // R
            rgb.push(px[1]); // G
            rgb.push(px[0]); // B
        }

        let (out_w, out_h, final_rgb) = match args.max_width {
            Some(mw) if mw < orig_w => downsample_rgb(orig_w, orig_h, &rgb, mw),
            _ => (orig_w, orig_h, rgb),
        };

        let encoded = match args.format {
            ImageFormat::Png => encode_rgb_png(out_w, out_h, &final_rgb)?,
            ImageFormat::Jpeg => encode_rgb_jpeg(out_w, out_h, &final_rgb, args.effective_quality())?,
        };
        let sid = current_session_id();
        let out_path = args
            .out_path
            .clone()
            .unwrap_or_else(|| default_screenshot_path(&format!("s{}", sid), args.format));
        if let Some(parent) = out_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&out_path, &encoded)
            .map_err(|e| format!("failed to write screenshot '{}': {}", out_path.display(), e))?;

        let mut resp = json!({
            "ok": true,
            "path": out_path.to_string_lossy(),
            "session_id": sid,
            "mode": mode,
            "format": args.format.as_str(),
            "mime_type": args.format.mime_type(),
            "include_overlay": args.include_overlay,
            "origin_x": x,
            "origin_y": y,
            "original_width": orig_w,
            "original_height": orig_h,
            "width": out_w,
            "height": out_h,
            "bytes": encoded.len(),
            "sha256": sha256_hex(&encoded),
        });
        if args.format == ImageFormat::Jpeg {
            resp["quality"] = json!(args.effective_quality());
        }
        if args.include_base64 {
            let b64 = crate::qjs::b64_encode(&encoded);
            resp["base64"] = serde_json::Value::String(b64.clone());
            match args.format {
                ImageFormat::Png => resp["base64_png"] = serde_json::Value::String(b64),
                ImageFormat::Jpeg => resp["base64_jpeg"] = serde_json::Value::String(b64),
            }
        }
        serde_json::to_string(&resp).map_err(|e| format!("json error: {}", e))
    }

    fn quote_arg(s: &str) -> String {
        if s.contains(' ') || s.contains('"') || s.contains('\t') {
            format!("\"{}\"", s.replace('"', "\\\""))
        } else {
            s.to_string()
        }
    }

    pub fn execute_screenshot_win(args: &ScreenshotArgs) -> Result<String, String> {
        let cur_sid = current_session_id();
        let wants_current = args.capture_here
            || (cur_sid != 0
                && args.user.is_none()
                && args.session_id.map(|s| s == cur_sid).unwrap_or(true));
        if wants_current {
            return capture_desktop_here(args);
        }

        // Delegate silently into the target interactive WTS session (winsta0\default) via win_runas.
        let exe = std::env::current_exe()
            .map_err(|e| format!("cannot resolve current_exe: {}", e))?;
        let tag = if let Some(sid) = args.session_id {
            format!("s{}", sid)
        } else if let Some(ref u) = args.user {
            u.clone()
        } else {
            "active".to_string()
        };
        let out_path = args
            .out_path
            .clone()
            .unwrap_or_else(|| default_screenshot_path(&tag, args.format));
        if let Some(parent) = out_path.parent() {
            let _ = fs::create_dir_all(parent);
        }

        let mut child_cmd = format!(
            "{} --session-screenshot --capture-here --out {}",
            quote_arg(&exe.to_string_lossy()),
            quote_arg(&out_path.to_string_lossy())
        );
        if args.primary_only {
            child_cmd.push_str(" --primary");
        }
        if let Some(h) = args.hwnd {
            child_cmd.push_str(&format!(" --hwnd {}", h));
        }
        if let Some(ref r) = args.region {
            child_cmd.push_str(&format!(
                " --region {},{},{},{}",
                r.x, r.y, r.width, r.height
            ));
        }
        if let Some(mw) = args.max_width {
            child_cmd.push_str(&format!(" --max-width {}", mw));
        }
        if args.format == ImageFormat::Jpeg {
            child_cmd.push_str(&format!(
                " --format jpeg --quality {}",
                args.effective_quality()
            ));
        }
        if args.include_overlay {
            child_cmd.push_str(" --include-overlay");
        }

        let runas_line = if let Some(sid) = args.session_id {
            format!("runas-user --in-session --session {} {}", sid, child_cmd)
        } else if let Some(ref u) = args.user {
            format!("runas-user --in-session {} {}", quote_arg(u), child_cmd)
        } else {
            format!("runas-user --in-session --active {}", child_cmd)
        };

        let res = crate::win_runas::run_runas_command(&runas_line);
        if res.exit_code != 0 {
            let err_txt = String::from_utf8_lossy(&res.stderr).trim().to_string();
            let out_txt = String::from_utf8_lossy(&res.stdout).trim().to_string();
            return Err(format!(
                "in-session screenshot helper failed (exit={}): {}{}",
                res.exit_code,
                err_txt,
                if out_txt.is_empty() {
                    String::new()
                } else {
                    format!(" {}", out_txt)
                }
            ));
        }

        let mut raw_json = String::from_utf8_lossy(&res.stdout).trim().to_string();
        if args.include_base64 {
            if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw_json) {
                let img_bytes = fs::read(&out_path).map_err(|e| {
                    format!("failed to read captured screenshot '{}': {}", out_path.display(), e)
                })?;
                let b64 = crate::qjs::b64_encode(&img_bytes);
                v["base64"] = serde_json::Value::String(b64.clone());
                match args.format {
                    ImageFormat::Png => v["base64_png"] = serde_json::Value::String(b64),
                    ImageFormat::Jpeg => v["base64_jpeg"] = serde_json::Value::String(b64),
                }
                raw_json = serde_json::to_string(&v).unwrap_or(raw_json);
            }
        }
        Ok(raw_json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    #[test]
    fn test_parse_screenshot_args() {
        let a = parse_screenshot_line("screenshot").unwrap();
        assert!(a.active && !a.primary_only && a.region.is_none());

        let b = parse_screenshot_line(
            "screenshot --session 2 --region 10,20,640,480 --max-width 320 --base64 --out C:/Temp/a.png",
        )
        .unwrap();
        assert_eq!(b.session_id, Some(2));
        assert_eq!(
            b.region,
            Some(CaptureRegion {
                x: 10,
                y: 20,
                width: 640,
                height: 480
            })
        );
        assert_eq!(b.max_width, Some(320));
        assert!(b.include_base64);
        assert_eq!(b.out_path, Some(PathBuf::from("C:/Temp/a.png")));

        assert!(parse_screenshot_line("screenshot --region 1,2,0,10").is_err());
        assert!(parse_screenshot_line("screenshot --max-width 0").is_err());
    }

    #[test]
    fn test_encode_rgb_png_and_downsample() {
        let (w, h) = (16u32, 8u32);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push((x * 16) as u8);
                rgb.push((y * 32) as u8);
                rgb.push(128);
            }
        }
        let (dw, dh, small) = downsample_rgb(w, h, &rgb, 8);
        assert_eq!((dw, dh), (8, 4));
        assert_eq!(small.len(), (8 * 4 * 3) as usize);

        let png = encode_rgb_png(dw, dh, &small).unwrap();
        assert_eq!(&png[0..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        let parsed_w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let parsed_h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        assert_eq!((parsed_w, parsed_h), (8, 4));

        // Verify IDAT zlib stream decompresses cleanly to expected scanline bytes
        let idat_len = u32::from_be_bytes([png[33], png[34], png[35], png[36]]) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let mut dec = ZlibDecoder::new(&png[41..41 + idat_len]);
        let mut raw = Vec::new();
        dec.read_to_end(&mut raw).unwrap();
        assert_eq!(raw.len(), (4 * (1 + 8 * 3)) as usize);
    }

    #[test]
    fn test_parse_jpeg_and_overlay_args() {
        let j = parse_screenshot_line(
            "screenshot --session 2 --format jpeg --quality 70 --include-overlay --max-width 1280",
        )
        .unwrap();
        assert_eq!(j.format, ImageFormat::Jpeg);
        assert_eq!(j.effective_quality(), 70);
        assert!(j.include_overlay);

        let inferred = parse_screenshot_line("screenshot --out C:/Temp/snap.jpg").unwrap();
        assert_eq!(inferred.format, ImageFormat::Jpeg);
        assert_eq!(inferred.effective_quality(), 75);
        assert!(!inferred.include_overlay);

        assert!(parse_screenshot_line("screenshot --format bmp").is_err());
        assert!(parse_screenshot_line("screenshot --quality 0").is_err());
        assert!(parse_screenshot_line("screenshot --quality 101").is_err());
    }

    #[test]
    fn test_encode_rgb_jpeg_markers_and_compression() {
        let (w, h) = (69u32, 43u32);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push(((x * 3) % 256) as u8);
                rgb.push(((y * 5) % 256) as u8);
                rgb.push(210);
            }
        }
        let jpg70 = encode_rgb_jpeg(w, h, &rgb, 70).unwrap();
        let jpg95 = encode_rgb_jpeg(w, h, &rgb, 95).unwrap();
        assert_eq!(&jpg70[0..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg70[2..4], &[0xFF, 0xE0]);
        assert_eq!(&jpg70[6..11], b"JFIF\0");
        assert_eq!(&jpg70[jpg70.len() - 2..], &[0xFF, 0xD9]);
        assert!(
            jpg70.len() < rgb.len() / 5,
            "expected >=5x compression on smooth UI gradient: jpg={} raw={}",
            jpg70.len(),
            rgb.len()
        );
        assert!(jpg95.len() > jpg70.len());

        // Verify SOF0 dimensions and absence of unstuffed 0xFF inside entropy scan
        let mut i = 2usize;
        let mut found_sof0 = false;
        let mut scan_start = 0usize;
        while i + 1 < jpg70.len() {
            assert_eq!(jpg70[i], 0xFF);
            let m = jpg70[i + 1];
            if m == 0xD9 {
                break;
            }
            let slen = u16::from_be_bytes([jpg70[i + 2], jpg70[i + 3]]) as usize;
            if m == 0xC0 {
                let sh = u16::from_be_bytes([jpg70[i + 5], jpg70[i + 6]]) as u32;
                let sw = u16::from_be_bytes([jpg70[i + 7], jpg70[i + 8]]) as u32;
                assert_eq!((sw, sh), (w, h));
                found_sof0 = true;
            } else if m == 0xDA {
                scan_start = i + 2 + slen;
                break;
            }
            i += 2 + slen;
        }
        assert!(found_sof0 && scan_start > 0);
        let scan = &jpg70[scan_start..jpg70.len() - 2];
        let mut k = 0usize;
        while k < scan.len() {
            if scan[k] == 0xFF {
                assert_eq!(scan[k + 1], 0x00, "unstuffed 0xFF inside JPEG scan");
                k += 2;
            } else {
                k += 1;
            }
        }
    }
}
