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
}

pub fn usage_text() -> &'static str {
    "Usage:\n\
  screenshot [--active | --session <id> | --user <name>] [--out <file.png>]\n\
             [--primary | --region <x,y,w,h>] [--max-width <px>] [--base64]\n\
\n\
Captures a lossless PNG screenshot of the target Windows interactive session (default: --active).\n"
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

#[cfg(windows)]
fn default_screenshot_path(session_tag: &str) -> PathBuf {
    let dir = crate::sftp::default_transfer_dir();
    let _ = fs::create_dir_all(&dir);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    dir.join(format!("dropbear-screenshot-{}-{}.png", session_tag, ts))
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

pub fn run_screenshot_command_line(line: &str) -> crate::win_runas::RunasOutput {
    match parse_screenshot_line(line).and_then(|a| execute_screenshot(&a)) {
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
                crate::cua_overlay::client::notify_capture_visibility(cap_sid, false);
                if !screen_dc.is_null() {
                    if BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT) != 0 {
                        let s = std::slice::from_raw_parts(bits_ptr, byte_len);
                        if has_non_black_pixels(s) {
                            captured = true;
                        }
                    }
                }
                crate::cua_overlay::client::notify_capture_visibility(cap_sid, true);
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

        let png = encode_rgb_png(out_w, out_h, &final_rgb)?;
        let sid = current_session_id();
        let out_path = args
            .out_path
            .clone()
            .unwrap_or_else(|| default_screenshot_path(&format!("s{}", sid)));
        if let Some(parent) = out_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&out_path, &png)
            .map_err(|e| format!("failed to write PNG '{}': {}", out_path.display(), e))?;

        let mut resp = json!({
            "ok": true,
            "path": out_path.to_string_lossy(),
            "session_id": sid,
            "mode": mode,
            "origin_x": x,
            "origin_y": y,
            "original_width": orig_w,
            "original_height": orig_h,
            "width": out_w,
            "height": out_h,
            "bytes": png.len(),
            "sha256": sha256_hex(&png),
        });
        if args.include_base64 {
            resp["base64_png"] = serde_json::Value::String(crate::qjs::b64_encode(&png));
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
            .unwrap_or_else(|| default_screenshot_path(&tag));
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
                let png_bytes = fs::read(&out_path).map_err(|e| {
                    format!("failed to read captured PNG '{}': {}", out_path.display(), e)
                })?;
                v["base64_png"] = serde_json::Value::String(crate::qjs::b64_encode(&png_bytes));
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
}
