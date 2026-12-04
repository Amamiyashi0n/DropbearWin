//! Pure-Rust 1:1 equivalent Windows Computer Use (CUA) visual overlay subsystem.
//!
//! Implements the original CUA desktop visual feedback surfaces with zero external crates:
//! 1. CodexComputerUseDisplayOverlay — Topmost click-through screen-edge breathing aura
//!    plus a live-tracking glowing frame around the bound target window (hwnd).
//! 2. CodexComputerUseStatusPill (codex-computer-use-status-pill) — Floating frosted
//!    status pill ("Codex is using your computer" with animated shimmer sweep + separator +
//!    "Esc to cancel") anchored cleanly above the taskbar.
//! 3. CodexComputerUseCursorOverlay — 60-FPS virtual pointer with radial cursor fog halo,
//!    2x2 supersampled vector arrow, cubic-Bezier motion path + velocity tilt, pressed
//!    scale-down (0.82x), and expanding click/scroll ripple rings.

use serde_json::{json, Value};

pub const OVERLAY_CLASS_PREFIX: &str = "CodexComputerUse";

pub fn is_cua_overlay_class(class_name: &str) -> bool {
    class_name.starts_with(OVERLAY_CLASS_PREFIX)
}

pub fn overlay_udp_port(session_id: u32) -> u16 {
    49720u16.wrapping_add((session_id % 500) as u16)
}

pub fn eval_cubic_bezier(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> ((f32, f32), (f32, f32)) {
    let u = t.clamp(0.0, 1.0);
    let inv = 1.0 - u;
    let inv2 = inv * inv;
    let u2 = u * u;

    let b0 = inv2 * inv;
    let b1 = 3.0 * inv2 * u;
    let b2 = 3.0 * inv * u2;
    let b3 = u2 * u;

    let x = b0 * p0.0 + b1 * p1.0 + b2 * p2.0 + b3 * p3.0;
    let y = b0 * p0.1 + b1 * p1.1 + b2 * p2.1 + b3 * p3.1;

    let dx = 3.0 * inv2 * (p1.0 - p0.0)
        + 6.0 * inv * u * (p2.0 - p1.0)
        + 3.0 * u2 * (p3.0 - p2.0);
    let dy = 3.0 * inv2 * (p1.1 - p0.1)
        + 6.0 * inv * u * (p2.1 - p1.1)
        + 3.0 * u2 * (p3.1 - p2.1);

    ((x, y), (dx, dy))
}

pub fn build_cursor_bezier_controls(p0: (f32, f32), p3: (f32, f32)) -> ((f32, f32), (f32, f32)) {
    let vx = p3.0 - p0.0;
    let vy = p3.1 - p0.1;
    let dist = (vx * vx + vy * vy).sqrt();
    if dist < 4.0 {
        return (p0, p3);
    }
    let nx = -vy / dist;
    let ny = vx / dist;
    let arc = (dist * 0.08).min(28.0);
    let p1 = (p0.0 + vx * 0.28 + nx * arc, p0.1 + vy * 0.28 + ny * arc);
    let p2 = (p0.0 + vx * 0.74 + nx * (arc * 0.35), p0.1 + vy * 0.74 + ny * (arc * 0.35));
    (p1, p2)
}

pub fn compute_motion_tilt_deg(vx: f32, vy: f32) -> f32 {
    let _ = vy;
    (vx * 0.018).clamp(-14.0, 14.0)
}

#[inline]
fn blend_premul_bgra(dst: &mut [u8], src_r: u8, src_g: u8, src_b: u8, src_a: u8) {
    if src_a == 0 {
        return;
    }
    let sa = src_a as u32;
    let inv_sa = 255 - sa;
    let sr = ((src_r as u32) * sa + 127) / 255;
    let sg = ((src_g as u32) * sa + 127) / 255;
    let sb = ((src_b as u32) * sa + 127) / 255;

    dst[0] = (sb + ((dst[0] as u32) * inv_sa + 127) / 255).min(255) as u8;
    dst[1] = (sg + ((dst[1] as u32) * inv_sa + 127) / 255).min(255) as u8;
    dst[2] = (sr + ((dst[2] as u32) * inv_sa + 127) / 255).min(255) as u8;
    dst[3] = (sa + ((dst[3] as u32) * inv_sa + 127) / 255).min(255) as u8;
}

#[inline]
fn point_in_poly(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let intersect = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / ((yj - yi) + 1e-7) + xi);
        if intersect {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[inline]
fn dist_to_segment_sq(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-6 {
        return wx * wx + wy * wy;
    }
    let t = ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0);
    let dx = px - (ax + t * vx);
    let dy = py - (ay + t * vy);
    dx * dx + dy * dy
}

fn min_dist_to_poly_edges(px: f32, py: f32, poly: &[(f32, f32)]) -> f32 {
    let mut best = f32::MAX;
    for i in 0..poly.len() {
        let (ax, ay) = poly[i];
        let (bx, by) = poly[(i + 1) % poly.len()];
        let d2 = dist_to_segment_sq(px, py, ax, ay, bx, by);
        if d2 < best {
            best = d2;
        }
    }
    best.sqrt()
}

pub fn render_cursor_sprite_bgra(
    size: usize,
    hotspot: f32,
    scale: f32,
    tilt_deg: f32,
    pressed: bool,
    ripple_progress: Option<f32>,
    master_opacity: f32,
) -> Vec<u8> {
    let mut buf = vec![0u8; size * size * 4];
    let op = master_opacity.clamp(0.0, 1.0);
    if op <= 0.005 {
        return buf;
    }

    let base_poly: [(f32, f32); 7] = [
        (0.0, 0.0),
        (0.0, 26.5),
        (6.4, 20.3),
        (11.2, 30.2),
        (15.3, 28.2),
        (10.4, 18.4),
        (18.8, 18.4),
    ];

    let rad = tilt_deg.to_radians();
    let (sin_r, cos_r) = rad.sin_cos();
    let sc = scale.clamp(0.65, 1.25);

    let mut poly = [(0.0f32, 0.0f32); 7];
    for (i, &(lx, ly)) in base_poly.iter().enumerate() {
        let sx = lx * sc;
        let sy = ly * sc;
        let rx = sx * cos_r - sy * sin_r;
        let ry = sx * sin_r + sy * cos_r;
        poly[i] = (hotspot + rx, hotspot + ry);
    }

    let fog_cx = hotspot + 6.0 * sc;
    let fog_cy = hotspot + 10.0 * sc;
    let fog_radius = if pressed { 34.0 } else { 28.0 };
    let fog_peak = if pressed { 145.0 } else { 92.0 };

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let idx = (y * size + x) * 4;

            let dfx = px - fog_cx;
            let dfy = py - fog_cy;
            let df = (dfx * dfx + dfy * dfy).sqrt();
            if df < fog_radius {
                let norm = 1.0 - (df / fog_radius);
                let fa = (norm * norm * fog_peak * op).round() as u8;
                blend_premul_bgra(&mut buf[idx..idx + 4], 59, 130, 246, fa);
            }

            if let Some(rp) = ripple_progress {
                let p = rp.clamp(0.0, 1.0);
                let ring_r = 5.0 + p * 41.0;
                let dr = ((px - hotspot).hypot(py - hotspot) - ring_r).abs();
                let ring_half_w = 2.4 * (1.0 - p * 0.45);
                if dr < ring_half_w + 1.2 {
                    let aa = (1.0 - (dr - ring_half_w).max(0.0) / 1.2).clamp(0.0, 1.0);
                    let ra = ((1.0 - p) * 215.0 * aa * op).round() as u8;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 96, 165, 250, ra);
                }
            }

            let spx = px - 2.0;
            let spy = py - 2.8;
            if spx >= hotspot - 6.0 && spx <= hotspot + 28.0 && spy >= hotspot - 4.0 && spy <= hotspot + 36.0 {
                let s_in = point_in_poly(spx, spy, &poly);
                let s_d = min_dist_to_poly_edges(spx, spy, &poly);
                if s_in || s_d < 3.2 {
                    let sa_f = if s_in { 95.0 } else { 95.0 * (1.0 - s_d / 3.2) };
                    blend_premul_bgra(&mut buf[idx..idx + 4], 8, 12, 22, (sa_f * op) as u8);
                }
            }

            if px >= hotspot - 6.0 && px <= hotspot + 28.0 && py >= hotspot - 5.0 && py <= hotspot + 36.0 {
                let offsets = [(-0.25f32, -0.25f32), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)];
                let mut fill_hits = 0u32;
                let mut stroke_hits = 0u32;
                for &(ox, oy) in &offsets {
                    let sx = x as f32 + 0.5 + ox;
                    let sy = y as f32 + 0.5 + oy;
                    let inside = point_in_poly(sx, sy, &poly);
                    let edge_d = min_dist_to_poly_edges(sx, sy, &poly);
                    if inside && edge_d > 1.35 {
                        fill_hits += 1;
                    } else if inside || edge_d <= 1.65 {
                        stroke_hits += 1;
                    }
                }
                if stroke_hits > 0 {
                    let sa = ((stroke_hits as f32 / 4.0) * 255.0 * op).round() as u8;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 255, 255, 255, sa);
                }
                if fill_hits > 0 {
                    let fa = ((fill_hits as f32 / 4.0) * 255.0 * op).round() as u8;
                    let (fr, fg, fb) = if pressed { (29, 78, 216) } else { (37, 99, 235) };
                    blend_premul_bgra(&mut buf[idx..idx + 4], fr, fg, fb, fa);
                }
            }
        }
    }
    buf
}

#[inline]
pub fn sdf_rounded_rect(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out_d = qx.max(0.0).hypot(qy.max(0.0));
    let in_d = qx.max(qy).min(0.0);
    out_d + in_d - r
}

#[cfg(not(windows))]
pub fn run_overlay_daemon_cli() -> i32 {
    1
}

#[cfg(windows)]
pub fn run_overlay_daemon_cli() -> i32 {
    win::run_daemon()
}

#[cfg(not(windows))]
pub fn notify_all_sessions_stop() {}

#[cfg(windows)]
pub fn notify_all_sessions_stop() {
    for sid in 1..=12 {
        client::notify_stop(sid);
    }
}

#[cfg(windows)]
#[allow(dead_code)]
pub mod client {
    use super::*;
    use std::net::UdpSocket;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;
    const DETACHED_PROCESS_FLAG: u32 = 0x0000_0008;

    fn overlay_disabled() -> bool {
        matches!(
            std::env::var("CUA_DISABLE_OVERLAY").ok().as_deref(),
            Some("1") | Some("true") | Some("TRUE")
        )
    }

    pub fn send_udp(sid: u32, payload: &Value) -> Option<Value> {
        if overlay_disabled() || sid == 0 {
            return None;
        }
        let sock = UdpSocket::bind("127.0.0.1:0").ok()?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(25)));
        let addr = format!("127.0.0.1:{}", overlay_udp_port(sid));
        let msg = payload.to_string();
        let _ = sock.send_to(msg.as_bytes(), &addr).ok()?;
        if payload.get("expectReply").and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut buf = [0u8; 1024];
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                return serde_json::from_slice(&buf[..n]).ok();
            }
            None
        } else {
            Some(json!({ "sent": true }))
        }
    }

    pub fn ensure_overlay(sid: u32, hwnd: Option<isize>, title: Option<&str>) -> Result<(), String> {
        if overlay_disabled() || sid == 0 {
            return Ok(());
        }
        let ping = json!({
            "cmd": "ping",
            "expectReply": true,
            "hwnd": hwnd.unwrap_or(0),
            "title": title.unwrap_or(""),
        });
        if let Some(reply) = send_udp(sid, &ping) {
            if reply.get("escaped").and_then(|v| v.as_bool()).unwrap_or(false) {
                return Err(
                    "Computer Use was stopped by the user with the physical Escape key.".to_string(),
                );
            }
            return Ok(());
        }

        if let Ok(exe) = std::env::current_exe() {
            let _ = Command::new(exe)
                .arg("--cua-overlay-daemon")
                .creation_flags(CREATE_NO_WINDOW_FLAG | DETACHED_PROCESS_FLAG)
                .spawn();
            for _ in 0..12 {
                thread::sleep(Duration::from_millis(20));
                if send_udp(sid, &ping).is_some() {
                    break;
                }
            }
        }
        Ok(())
    }

    pub fn notify_move(sid: u32, x: i32, y: i32, hwnd: Option<isize>, title: Option<&str>, wait_glide: bool) {
        if overlay_disabled() || sid == 0 {
            return;
        }
        let dur_ms = if wait_glide { 135u64 } else { 32u64 };
        let _ = send_udp(
            sid,
            &json!({
                "cmd": "move",
                "x": x,
                "y": y,
                "duration_ms": dur_ms,
                "hwnd": hwnd.unwrap_or(0),
                "title": title.unwrap_or(""),
            }),
        );
        if wait_glide {
            thread::sleep(Duration::from_millis(120));
        }
    }

    pub fn notify_press(sid: u32, x: i32, y: i32) {
        let _ = send_udp(sid, &json!({ "cmd": "press", "x": x, "y": y }));
    }

    pub fn notify_release(sid: u32, x: i32, y: i32) {
        let _ = send_udp(sid, &json!({ "cmd": "release", "x": x, "y": y }));
    }

    pub fn notify_ripple(sid: u32, x: i32, y: i32) {
        let _ = send_udp(sid, &json!({ "cmd": "ripple", "x": x, "y": y }));
    }

    pub fn notify_suppress_esc(sid: u32, ms: u64) {
        let _ = send_udp(sid, &json!({ "cmd": "suppress_esc", "ms": ms }));
    }

    pub fn notify_capture_visibility(sid: u32, visible: bool) {
        let _ = send_udp(
            sid,
            &json!({
                "cmd": if visible { "show_capture" } else { "hide_capture" },
                "expectReply": true,
            }),
        );
    }

    pub fn notify_stop(sid: u32) {
        let _ = send_udp(sid, &json!({ "cmd": "stop" }));
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::OsStr;
    use std::mem::{size_of, zeroed};
    use std::net::UdpSocket;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetDC,
        GetTextExtentPoint32W, ReleaseDC, SelectObject, SetBkColor, SetBkMode, SetTextColor,
        TextOutW, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
        DIB_RGB_COLORS, HBITMAP, OPAQUE, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetSystemMetrics, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, PeekMessageW,
        RegisterClassW, SetProcessDPIAware, SetWindowPos, ShowWindow, SystemParametersInfoW,
        TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG, PM_REMOVE, SM_CXSCREEN,
        SM_CYSCREEN, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
        SW_SHOWNOACTIVATE, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const CURSOR_WIN_SIZE: usize = 136;
    const CURSOR_HOTSPOT: f32 = 40.0;
    const EDGE_THICKNESS: i32 = 24;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn current_session_id() -> u32 {
        let mut sid: u32 = 0;
        unsafe {
            let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
        }
        sid
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    unsafe fn register_overlay_class(class_name: &str) {
        let wide = to_wide(class_name);
        let hinst = GetModuleHandleW(ptr::null());
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(overlay_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: wide.as_ptr(),
        };
        let _ = RegisterClassW(&wc);
    }

    unsafe fn create_layered_overlay(class_name: &str, win_title: &str, x: i32, y: i32, w: i32, h: i32) -> HWND {
        let cls_w = to_wide(class_name);
        let title_w = to_wide(win_title);
        let hinst = GetModuleHandleW(ptr::null());
        let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let hwnd = CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if !hwnd.is_null() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        hwnd
    }

    unsafe fn update_layered_bgra(hwnd: HWND, x: i32, y: i32, w: i32, h: i32, bgra: &[u8]) {
        if hwnd.is_null() || w <= 0 || h <= 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let screen_dc = GetDC(ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            if !screen_dc.is_null() {
                ReleaseDC(ptr::null_mut(), screen_dc);
            }
            return;
        }
        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbmp: HBITMAP = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        if !hbmp.is_null() && !bits.is_null() {
            ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), (w as usize) * (h as usize) * 4);
            let old = SelectObject(mem_dc, hbmp);
            let pt_dst = POINT { x, y };
            let sz = SIZE { cx: w, cy: h };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &pt_dst,
                &sz,
                mem_dc,
                &pt_src,
                0,
                &blend,
                ULW_ALPHA,
            );
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            SelectObject(mem_dc, old);
            DeleteObject(hbmp);
        }
        DeleteDC(mem_dc);
        if !screen_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
        }
    }

    unsafe fn rasterize_text_coverage(text: &str, font_px: i32, weight: i32) -> (usize, usize, Vec<u8>) {
        let wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
        if wide.is_empty() {
            return (1, 1, vec![0]);
        }
        let dc = CreateCompatibleDC(ptr::null_mut());
        let face = to_wide("Microsoft YaHei UI");
        let hfont = CreateFontW(
            -font_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            face.as_ptr(),
        );
        let old_f = SelectObject(dc, hfont as _);
        let mut sz: SIZE = zeroed();
        let _ = GetTextExtentPoint32W(dc, wide.as_ptr(), wide.len() as i32, &mut sz);
        let w = (sz.cx.max(1) + 4) as usize;
        let h = (sz.cy.max(1) + 4) as usize;

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w as i32;
        bmi.bmiHeader.biHeight = -(h as i32);
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
        let mut cov = vec![0u8; w * h];
        if !hbmp.is_null() && !bits.is_null() {
            ptr::write_bytes(bits.cast::<u8>(), 0, w * h * 4);
            let old_b = SelectObject(dc, hbmp);
            SetBkMode(dc, OPAQUE as i32);
            SetBkColor(dc, 0x0000_0000);
            SetTextColor(dc, 0x00FF_FFFF);
            let _ = TextOutW(dc, 2, 2, wide.as_ptr(), wide.len() as i32);
            SetBkMode(dc, TRANSPARENT as i32);
            let slice = std::slice::from_raw_parts(bits.cast::<u8>(), w * h * 4);
            for i in 0..(w * h) {
                let b = slice[i * 4] as u32;
                let g = slice[i * 4 + 1] as u32;
                let r = slice[i * 4 + 2] as u32;
                cov[i] = ((r + g + b) / 3).min(255) as u8;
            }
            SelectObject(dc, old_b);
            DeleteObject(hbmp);
        }
        SelectObject(dc, old_f);
        DeleteObject(hfont as _);
        DeleteDC(dc);
        (w, h, cov)
    }

    fn render_edge_strip_bgra(w: usize, h: usize, dir: u8, breath: f32, opacity: f32) -> Vec<u8> {
        let mut buf = vec![0u8; w * h * 4];
        let max_a = (95.0 + 70.0 * breath) * opacity.clamp(0.0, 1.0);
        let span = (12.0 + 11.0 * breath).max(4.0);

        if dir == 0 || dir == 1 {
            for y in 0..h {
                let dist = if dir == 0 { y as f32 } else { (h - 1 - y) as f32 };
                if dist < span {
                    let norm = 1.0 - dist / span;
                    let a = (norm * norm * max_a).round().clamp(0.0, 255.0) as u8;
                    let mut row_px = [0u8; 4];
                    blend_premul_bgra(&mut row_px, 37, 99, 235, a);
                    let row_off = y * w * 4;
                    for x in 0..w {
                        let o = row_off + x * 4;
                        buf[o..o + 4].copy_from_slice(&row_px);
                    }
                }
            }
        } else {
            for y in 0..h {
                let row_off = y * w * 4;
                for x in 0..w {
                    let dist = if dir == 2 { x as f32 } else { (w - 1 - x) as f32 };
                    if dist < span {
                        let norm = 1.0 - dist / span;
                        let a = (norm * norm * max_a).round().clamp(0.0, 255.0) as u8;
                        let o = row_off + x * 4;
                        blend_premul_bgra(&mut buf[o..o + 4], 37, 99, 235, a);
                    }
                }
            }
        }
        buf
    }

    fn render_win_border_strip_bgra(w: usize, h: usize, breath: f32, opacity: f32) -> Vec<u8> {
        let mut buf = vec![0u8; w * h * 4];
        let op = opacity.clamp(0.0, 1.0);
        let rim_a = ((210.0 + 42.0 * breath) * op).round().clamp(0.0, 255.0) as u8;
        let glow_a = ((90.0 + 55.0 * breath) * op).round().clamp(0.0, 255.0) as u8;
        for y in 0..h {
            let dy = (y as f32 - (h as f32 - 1.0) * 0.5).abs();
            for x in 0..w {
                let dx = (x as f32 - (w as f32 - 1.0) * 0.5).abs();
                let o = (y * w + x) * 4;
                let center_d = if w > h { dy } else { dx };
                if center_d <= 1.7 {
                    blend_premul_bgra(&mut buf[o..o + 4], 96, 165, 250, rim_a);
                } else if center_d <= 5.0 {
                    let fall = 1.0 - (center_d - 1.7) / 3.3;
                    blend_premul_bgra(&mut buf[o..o + 4], 37, 99, 235, (glow_a as f32 * fall) as u8);
                }
            }
        }
        buf
    }

    struct CachedText {
        label: String,
        w: usize,
        h: usize,
        cov: Vec<u8>,
    }

    fn render_status_pill_bgra(
        primary: &CachedText,
        cancel: &CachedText,
        shimmer_phase: f32,
        breath: f32,
        opacity: f32,
    ) -> (usize, usize, Vec<u8>) {
        let pad_margin = 10usize;
        let inner_h = 40usize;
        let inner_w = 24 + 14 + primary.w + 22 + cancel.w + 20;
        let total_w = inner_w + pad_margin * 2;
        let total_h = inner_h + pad_margin * 2;
        let mut buf = vec![0u8; total_w * total_h * 4];
        let op = opacity.clamp(0.0, 1.0);

        let cx = total_w as f32 * 0.5;
        let cy = total_h as f32 * 0.5;
        let hx = inner_w as f32 * 0.5;
        let hy = inner_h as f32 * 0.5;
        let radius = hy;

        for y in 0..total_h {
            let py = y as f32 + 0.5;
            for x in 0..total_w {
                let px = x as f32 + 0.5;
                let idx = (y * total_w + x) * 4;

                let sd = sdf_rounded_rect(px, py - 3.5, cx, cy, hx, hy, radius);
                if sd < 8.0 {
                    let s_norm = (1.0 - (sd.max(0.0) / 8.0)).clamp(0.0, 1.0);
                    let sa = (s_norm * s_norm * 105.0 * op) as u8;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 4, 7, 15, sa);
                }

                let d = sdf_rounded_rect(px, py, cx, cy, hx, hy, radius);
                if d <= 0.8 {
                    let aa = (0.8 - d).clamp(0.0, 1.0);
                    let bg_a = (238.0 * aa * op) as u8;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 18, 23, 34, bg_a);

                    if d >= -1.8 {
                        let rim_t = 1.0 - ((d + 0.5).abs() / 1.4).clamp(0.0, 1.0);
                        let ba = ((135.0 + 75.0 * breath) * rim_t * op) as u8;
                        blend_premul_bgra(&mut buf[idx..idx + 4], 59, 130, 246, ba);
                    }
                }
            }
        }

        let dot_cx = (pad_margin + 20) as f32;
        let dot_cy = cy;
        let halo_r = 8.5 + 2.5 * breath;
        for y in pad_margin..(total_h - pad_margin) {
            for x in pad_margin..(pad_margin + 38) {
                let d = ((x as f32 + 0.5) - dot_cx).hypot((y as f32 + 0.5) - dot_cy);
                let idx = (y * total_w + x) * 4;
                if d < halo_r {
                    let hn = 1.0 - d / halo_r;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 59, 130, 246, (hn * hn * 130.0 * op) as u8);
                }
                if d <= 4.6 {
                    let aa = (4.6 - d).clamp(0.0, 1.0);
                    blend_premul_bgra(&mut buf[idx..idx + 4], 96, 165, 250, (255.0 * aa * op) as u8);
                }
            }
        }

        let tx0 = pad_margin + 36;
        let ty0 = total_h.saturating_sub(primary.h) / 2;
        let shimmer_x = shimmer_phase * (primary.w as f32 + 120.0) - 60.0;
        for gy in 0..primary.h {
            let dy = ty0 + gy;
            if dy >= total_h {
                break;
            }
            for gx in 0..primary.w {
                let dx = tx0 + gx;
                if dx >= total_w {
                    break;
                }
                let cov = primary.cov[gy * primary.w + gx];
                if cov > 0 {
                    let dist_s = ((gx as f32) - shimmer_x).abs();
                    let boost = (1.0 - dist_s / 36.0).clamp(0.0, 1.0);
                    let tr = (232.0 + 23.0 * boost) as u8;
                    let tg = (240.0 + 15.0 * boost) as u8;
                    let tb = 255u8;
                    let ta = ((cov as f32) * op).round() as u8;
                    let idx = (dy * total_w + dx) * 4;
                    blend_premul_bgra(&mut buf[idx..idx + 4], tr, tg, tb, ta);
                }
            }
        }

        let sep_x = tx0 + primary.w + 10;
        let sep_y0 = pad_margin + 11;
        let sep_y1 = total_h - pad_margin - 11;
        for sy in sep_y0..sep_y1 {
            let idx = (sy * total_w + sep_x) * 4;
            blend_premul_bgra(&mut buf[idx..idx + 4], 148, 163, 184, (115.0 * op) as u8);
        }

        let cx0 = sep_x + 12;
        let cy0 = total_h.saturating_sub(cancel.h) / 2;
        for gy in 0..cancel.h {
            let dy = cy0 + gy;
            if dy >= total_h {
                break;
            }
            for gx in 0..cancel.w {
                let dx = cx0 + gx;
                if dx >= total_w {
                    break;
                }
                let cov = cancel.cov[gy * cancel.w + gx];
                if cov > 0 {
                    let ta = ((cov as f32) * 0.88 * op).round() as u8;
                    let idx = (dy * total_w + dx) * 4;
                    blend_premul_bgra(&mut buf[idx..idx + 4], 165, 180, 202, ta);
                }
            }
        }

        (total_w, total_h, buf)
    }

    pub fn run_daemon() -> i32 {
        unsafe {
            let _ = SetProcessDPIAware();
        }
        let sid = current_session_id();
        if sid == 0 {
            return 1;
        }
        let Ok(sock) = UdpSocket::bind(format!("127.0.0.1:{}", overlay_udp_port(sid))) else {
            return 0;
        };
        let _ = sock.set_nonblocking(true);

        let idle_timeout_ms: u64 = std::env::var("CUA_OVERLAY_IDLE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(22_000);

        unsafe {
            register_overlay_class("CodexComputerUseDisplayOverlay");
            register_overlay_class("CodexComputerUseWinBorderOverlay");
            register_overlay_class("CodexComputerUseStatusPill");
            register_overlay_class("CodexComputerUseCursorOverlay");
        }

        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720);
        let mut work_rect = RECT { left: 0, top: 0, right: screen_w, bottom: screen_h - 48 };
        unsafe {
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work_rect as *mut _ as *mut _, 0);
        }

        let mut pt_init = POINT { x: screen_w / 2, y: screen_h / 2 };
        unsafe {
            let _ = GetCursorPos(&mut pt_init);
        }

        let edge_top = unsafe { create_layered_overlay("CodexComputerUseDisplayOverlay", "Codex Computer Use Display Overlay", 0, 0, screen_w, EDGE_THICKNESS) };
        let edge_bot = unsafe { create_layered_overlay("CodexComputerUseDisplayOverlay", "Codex Computer Use Display Overlay", 0, screen_h - EDGE_THICKNESS, screen_w, EDGE_THICKNESS) };
        let edge_left = unsafe { create_layered_overlay("CodexComputerUseDisplayOverlay", "Codex Computer Use Display Overlay", 0, EDGE_THICKNESS, EDGE_THICKNESS, (screen_h - EDGE_THICKNESS * 2).max(1)) };
        let edge_right = unsafe { create_layered_overlay("CodexComputerUseDisplayOverlay", "Codex Computer Use Display Overlay", screen_w - EDGE_THICKNESS, EDGE_THICKNESS, EDGE_THICKNESS, (screen_h - EDGE_THICKNESS * 2).max(1)) };

        let wb_top = unsafe { create_layered_overlay("CodexComputerUseWinBorderOverlay", "Codex Window Highlight", 0, 0, 10, 10) };
        let wb_bot = unsafe { create_layered_overlay("CodexComputerUseWinBorderOverlay", "Codex Window Highlight", 0, 0, 10, 10) };
        let wb_left = unsafe { create_layered_overlay("CodexComputerUseWinBorderOverlay", "Codex Window Highlight", 0, 0, 10, 10) };
        let wb_right = unsafe { create_layered_overlay("CodexComputerUseWinBorderOverlay", "Codex Window Highlight", 0, 0, 10, 10) };
        unsafe {
            for h in [wb_top, wb_bot, wb_left, wb_right] {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }

        let pill_hwnd = unsafe { create_layered_overlay("CodexComputerUseStatusPill", "codex-computer-use-status-pill", screen_w / 2 - 200, work_rect.bottom - 68, 400, 60) };
        let cursor_hwnd = unsafe { create_layered_overlay("CodexComputerUseCursorOverlay", "Codex Computer Use Cursor Overlay", pt_init.x - CURSOR_HOTSPOT as i32, pt_init.y - CURSOR_HOTSPOT as i32, CURSOR_WIN_SIZE as i32, CURSOR_WIN_SIZE as i32) };

        let all_hwnds = [edge_top, edge_bot, edge_left, edge_right, wb_top, wb_bot, wb_left, wb_right, pill_hwnd, cursor_hwnd];

        let base_using = std::env::var("CUA_OVERLAY_USING_TEXT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Codex is using your computer".to_string());
        let cancel_str = std::env::var("CUA_OVERLAY_CANCEL_TEXT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Esc to cancel".to_string());

        let mut primary_cache = unsafe {
            let (w, h, cov) = rasterize_text_coverage(&base_using, 15, 600);
            CachedText { label: base_using.clone(), w, h, cov }
        };
        let cancel_cache = unsafe {
            let (w, h, cov) = rasterize_text_coverage(&cancel_str, 14, 400);
            CachedText { label: cancel_str, w, h, cov }
        };

        let start_t = Instant::now();
        let mut last_activity = Instant::now();
        let mut exiting_since: Option<Instant> = None;
        let mut escaped_until: Option<Instant> = None;
        let mut suppress_esc_until = Instant::now();
        let mut capture_hidden = false;

        let mut cur_pos = (pt_init.x as f32, pt_init.y as f32);
        let mut anim_p0 = cur_pos;
        let mut anim_p1 = cur_pos;
        let mut anim_p2 = cur_pos;
        let mut anim_p3 = cur_pos;
        let mut anim_start = Instant::now();
        let mut anim_dur = Duration::from_millis(1);
        let mut moving = false;

        let mut pressed = false;
        let mut ripple_start: Option<Instant> = None;
        let mut target_hwnd: isize = 0;
        let mut wb_visible = false;
        let mut frame_idx: u64 = 0;
        let mut udp_buf = [0u8; 4096];

        loop {
            unsafe {
                let mut msg: MSG = zeroed();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            let now = Instant::now();
            if now > suppress_esc_until && exiting_since.is_none() {
                let esc_state = unsafe { GetAsyncKeyState(VK_ESCAPE as i32) };
                if (esc_state as u16 & 0x8000) != 0 {
                    escaped_until = Some(now + Duration::from_millis(2500));
                    exiting_since = Some(now);
                }
            }

            while let Ok((n, src_addr)) = sock.recv_from(&mut udp_buf) {
                if let Ok(v) = serde_json::from_slice::<Value>(&udp_buf[..n]) {
                    let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
                    let expect_reply = v.get("expectReply").and_then(|b| b.as_bool()).unwrap_or(false);

                    if let Some(h) = v.get("hwnd").and_then(|x| x.as_i64()) {
                        if h > 0 {
                            target_hwnd = h as isize;
                        }
                    }
                    if let Some(t) = v.get("title").and_then(|x| x.as_str()) {
                        let trimmed = t.trim();
                        if !trimmed.is_empty() {
                            let short: String = trimmed.chars().take(24).collect();
                            let full_label = format!("{}  ·  {}", base_using, short);
                            if full_label != primary_cache.label {
                                let (w, h, cov) = unsafe { rasterize_text_coverage(&full_label, 15, 600) };
                                primary_cache = CachedText { label: full_label, w, h, cov };
                            }
                        }
                    }

                    match cmd {
                        "ping" => {
                            last_activity = now;
                            let is_esc = escaped_until.map(|u| now < u).unwrap_or(false);
                            if !is_esc {
                                exiting_since = None;
                            }
                            if expect_reply {
                                let rep = json!({ "ok": true, "escaped": is_esc }).to_string();
                                let _ = sock.send_to(rep.as_bytes(), src_addr);
                            }
                        }
                        "move" => {
                            last_activity = now;
                            exiting_since = None;
                            let tx = v.get("x").and_then(|x| x.as_i64()).unwrap_or(cur_pos.0 as i64) as f32;
                            let ty = v.get("y").and_then(|x| x.as_i64()).unwrap_or(cur_pos.1 as i64) as f32;
                            let dms = v.get("duration_ms").and_then(|x| x.as_u64()).unwrap_or(110).max(8);
                            anim_p0 = cur_pos;
                            anim_p3 = (tx, ty);
                            let (c1, c2) = build_cursor_bezier_controls(anim_p0, anim_p3);
                            anim_p1 = c1;
                            anim_p2 = c2;
                            anim_start = now;
                            anim_dur = Duration::from_millis(dms);
                            moving = true;
                        }
                        "drag_to" => {
                            last_activity = now;
                            let tx = v.get("x").and_then(|x| x.as_i64()).unwrap_or(cur_pos.0 as i64) as f32;
                            let ty = v.get("y").and_then(|x| x.as_i64()).unwrap_or(cur_pos.1 as i64) as f32;
                            cur_pos = (tx, ty);
                            moving = false;
                            pressed = true;
                        }
                        "press" => {
                            last_activity = now;
                            if let (Some(tx), Some(ty)) = (v.get("x").and_then(|x| x.as_i64()), v.get("y").and_then(|x| x.as_i64())) {
                                cur_pos = (tx as f32, ty as f32);
                                moving = false;
                            }
                            pressed = true;
                            ripple_start = Some(now);
                        }
                        "release" => {
                            last_activity = now;
                            if let (Some(tx), Some(ty)) = (v.get("x").and_then(|x| x.as_i64()), v.get("y").and_then(|x| x.as_i64())) {
                                cur_pos = (tx as f32, ty as f32);
                                moving = false;
                            }
                            pressed = false;
                        }
                        "ripple" => {
                            last_activity = now;
                            if let (Some(tx), Some(ty)) = (v.get("x").and_then(|x| x.as_i64()), v.get("y").and_then(|x| x.as_i64())) {
                                cur_pos = (tx as f32, ty as f32);
                                moving = false;
                            }
                            ripple_start = Some(now);
                        }
                        "suppress_esc" => {
                            let ms = v.get("ms").and_then(|x| x.as_u64()).unwrap_or(450);
                            suppress_esc_until = now + Duration::from_millis(ms);
                        }
                        "hide_capture" => {
                            capture_hidden = true;
                            unsafe {
                                for h in all_hwnds {
                                    if !h.is_null() {
                                        let _ = ShowWindow(h, SW_HIDE);
                                    }
                                }
                            }
                            if expect_reply {
                                let _ = sock.send_to(b"{\"ok\":true}", src_addr);
                            }
                        }
                        "show_capture" => {
                            capture_hidden = false;
                            unsafe {
                                for h in [edge_top, edge_bot, edge_left, edge_right, pill_hwnd, cursor_hwnd] {
                                    if !h.is_null() {
                                        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                                    }
                                }
                                if wb_visible {
                                    for h in [wb_top, wb_bot, wb_left, wb_right] {
                                        if !h.is_null() {
                                            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                                        }
                                    }
                                }
                            }
                            if expect_reply {
                                let _ = sock.send_to(b"{\"ok\":true}", src_addr);
                            }
                        }
                        "stop" => {
                            if exiting_since.is_none() {
                                exiting_since = Some(now);
                            }
                        }
                        _ => {}
                    }
                }
            }

            if exiting_since.is_none() && now.duration_since(last_activity).as_millis() as u64 > idle_timeout_ms {
                exiting_since = Some(now);
            }

            let elapsed_s = now.duration_since(start_t).as_secs_f32();
            let enter_op = (elapsed_s / 0.18).clamp(0.0, 1.0);
            let exit_op = if let Some(ex) = exiting_since {
                let d = now.duration_since(ex).as_secs_f32();
                if d >= 0.24 {
                    break;
                }
                (1.0 - d / 0.24).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let master_op = enter_op * exit_op;

            if !capture_hidden {
                let mut tilt_deg = 0.0f32;
                if moving {
                    let raw_t = (now.duration_since(anim_start).as_secs_f32() / anim_dur.as_secs_f32()).clamp(0.0, 1.0);
                    let eased = 1.0 - (1.0 - raw_t).powi(3);
                    let (pos, vel) = eval_cubic_bezier(anim_p0, anim_p1, anim_p2, anim_p3, eased);
                    cur_pos = pos;
                    if raw_t < 1.0 {
                        tilt_deg = compute_motion_tilt_deg(vel.0, vel.1) * (1.0 - raw_t * 0.6);
                    } else {
                        moving = false;
                    }
                } else if now.duration_since(last_activity).as_millis() > 260 && !pressed {
                    let mut os_pt = POINT { x: 0, y: 0 };
                    if unsafe { GetCursorPos(&mut os_pt) } != 0 {
                        cur_pos.0 += (os_pt.x as f32 - cur_pos.0) * 0.35;
                        cur_pos.1 += (os_pt.y as f32 - cur_pos.1) * 0.35;
                    }
                }

                let ripple_prog = ripple_start.and_then(|rs| {
                    let p = now.duration_since(rs).as_secs_f32() / 0.38;
                    if p <= 1.0 { Some(p) } else { None }
                });
                if ripple_prog.is_none() {
                    ripple_start = None;
                }

                let scale = if pressed { 0.82 } else { 1.0 };
                let cursor_bgra = render_cursor_sprite_bgra(
                    CURSOR_WIN_SIZE,
                    CURSOR_HOTSPOT,
                    scale,
                    tilt_deg,
                    pressed,
                    ripple_prog,
                    master_op,
                );
                unsafe {
                    update_layered_bgra(
                        cursor_hwnd,
                        (cur_pos.0 - CURSOR_HOTSPOT).round() as i32,
                        (cur_pos.1 - CURSOR_HOTSPOT).round() as i32,
                        CURSOR_WIN_SIZE as i32,
                        CURSOR_WIN_SIZE as i32,
                        &cursor_bgra,
                    );
                }

                if frame_idx % 3 == 0 {
                    let breath = (elapsed_s * 2.7).sin() * 0.5 + 0.5;
                    let shimmer_phase = (elapsed_s * 0.45) % 1.0;

                    let top_b = render_edge_strip_bgra(screen_w as usize, EDGE_THICKNESS as usize, 0, breath, master_op);
                    let bot_b = render_edge_strip_bgra(screen_w as usize, EDGE_THICKNESS as usize, 1, breath, master_op);
                    let side_h = (screen_h - EDGE_THICKNESS * 2).max(1) as usize;
                    let left_b = render_edge_strip_bgra(EDGE_THICKNESS as usize, side_h, 2, breath, master_op);
                    let right_b = render_edge_strip_bgra(EDGE_THICKNESS as usize, side_h, 3, breath, master_op);

                    unsafe {
                        update_layered_bgra(edge_top, 0, 0, screen_w, EDGE_THICKNESS, &top_b);
                        update_layered_bgra(edge_bot, 0, screen_h - EDGE_THICKNESS, screen_w, EDGE_THICKNESS, &bot_b);
                        update_layered_bgra(edge_left, 0, EDGE_THICKNESS, EDGE_THICKNESS, side_h as i32, &left_b);
                        update_layered_bgra(edge_right, screen_w - EDGE_THICKNESS, EDGE_THICKNESS, EDGE_THICKNESS, side_h as i32, &right_b);
                    }

                    let mut wr: RECT = unsafe { zeroed() };
                    let valid_target = target_hwnd != 0
                        && unsafe {
                            let h = target_hwnd as HWND;
                            IsWindow(h) != 0 && IsWindowVisible(h) != 0 && IsIconic(h) == 0 && GetWindowRect(h, &mut wr) != 0
                        }
                        && (wr.right - wr.left) > 40
                        && (wr.bottom - wr.top) > 40
                        && wr.left > -10000;

                    if valid_target {
                        if !wb_visible {
                            unsafe {
                                for h in [wb_top, wb_bot, wb_left, wb_right] {
                                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                                }
                            }
                            wb_visible = true;
                        }
                        let th = 10i32;
                        let wx = wr.left.clamp(0, screen_w - 20);
                        let wy = wr.top.clamp(0, screen_h - 20);
                        let ww = (wr.right.min(screen_w) - wx).max(20);
                        let wh = (wr.bottom.min(screen_h) - wy).max(20);

                        let h_strip = render_win_border_strip_bgra(ww as usize, th as usize, breath, master_op);
                        let v_strip = render_win_border_strip_bgra(th as usize, wh as usize, breath, master_op);
                        unsafe {
                            update_layered_bgra(wb_top, wx, wy - th / 2, ww, th, &h_strip);
                            update_layered_bgra(wb_bot, wx, wy + wh - th / 2, ww, th, &h_strip);
                            update_layered_bgra(wb_left, wx - th / 2, wy, th, wh, &v_strip);
                            update_layered_bgra(wb_right, wx + ww - th / 2, wy, th, wh, &v_strip);
                        }
                    } else if wb_visible {
                        unsafe {
                            for h in [wb_top, wb_bot, wb_left, wb_right] {
                                let _ = ShowWindow(h, SW_HIDE);
                            }
                        }
                        wb_visible = false;
                    }

                    let (pw, ph, pill_bgra) = render_status_pill_bgra(
                        &primary_cache,
                        &cancel_cache,
                        shimmer_phase,
                        breath,
                        master_op,
                    );
                    let pill_x = (screen_w - pw as i32) / 2;
                    let pill_y = (work_rect.bottom - ph as i32 - 14).max(16);
                    unsafe {
                        update_layered_bgra(pill_hwnd, pill_x, pill_y, pw as i32, ph as i32, &pill_bgra);
                    }

                    unsafe {
                        let _ = SetWindowPos(
                            cursor_hwnd,
                            HWND_TOPMOST,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
            }

            frame_idx = frame_idx.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(16));
        }

        unsafe {
            for h in all_hwnds {
                if !h.is_null() {
                    let _ = DestroyWindow(h);
                }
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cubic_bezier_and_motion_tilt() {
        let p0 = (100.0, 200.0);
        let p3 = (500.0, 400.0);
        let (p1, p2) = build_cursor_bezier_controls(p0, p3);
        let (s0, _) = eval_cubic_bezier(p0, p1, p2, p3, 0.0);
        let (s1, _) = eval_cubic_bezier(p0, p1, p2, p3, 1.0);
        let (mid, vel) = eval_cubic_bezier(p0, p1, p2, p3, 0.5);
        assert!((s0.0 - 100.0).abs() < 1e-3 && (s0.1 - 200.0).abs() < 1e-3);
        assert!((s1.0 - 500.0).abs() < 1e-3 && (s1.1 - 400.0).abs() < 1e-3);
        assert!((mid.0 - 300.0).hypot(mid.1 - 300.0) > 1.0);
        let tilt = compute_motion_tilt_deg(vel.0, vel.1);
        assert!(tilt > 0.0 && tilt <= 14.0);
    }

    #[test]
    fn test_cursor_sprite_premultiplied_alpha_and_ripple() {
        let sz = 136usize;
        let sprite = render_cursor_sprite_bgra(sz, 40.0, 0.85, 6.0, true, Some(0.35), 1.0);
        assert_eq!(sprite.len(), sz * sz * 4);
        let mut non_transparent = 0usize;
        for px in sprite.chunks_exact(4) {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
            if px[3] > 0 {
                non_transparent += 1;
            }
        }
        assert!(non_transparent > 400);
    }

    #[test]
    fn test_overlay_port_and_class_filter() {
        assert!(is_cua_overlay_class("CodexComputerUseCursorOverlay"));
        assert!(is_cua_overlay_class("CodexComputerUseStatusPill"));
        assert!(!is_cua_overlay_class("Chrome_WidgetWin_1"));
        assert_eq!(overlay_udp_port(2), 49722);
    }
}
