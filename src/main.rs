#![windows_subsystem = "windows"]

use std::net::UdpSocket;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Globalization::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::Time::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const APP_NAME: &str = "RelogioSP";
const UTC_OFFSET_100NS: i64 = -3 * 3600 * 10_000_000;
const NTP_SERVERS: &[&str] = &["a.st1.ntp.br:123", "pool.ntp.org:123", "time.windows.com:123"];
const NTP_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_SANE_NTP_OFFSET_100NS: i64 = 24 * 3600 * 10_000_000;

const TIMER_ID: usize = 1;
const WM_TRAY: u32 = WM_APP + 1;
const MENU_AUTOSTART: usize = 100;
const MENU_EXIT: usize = 101;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

static NTP_OFFSET: AtomicI64 = AtomicI64::new(0);

struct State {
    clock_rect: RECT,
    dpi: u32,
    bg: COLORREF,
    text: Vec<u16>,
    visible: bool,
    taskbar_created_msg: u32,
}

static mut STATE: State = State {
    clock_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
    dpi: 96,
    bg: 0,
    text: Vec::new(),
    visible: false,
    taskbar_created_msg: 0,
};

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[allow(static_mut_refs)]
fn state() -> &'static mut State {
    unsafe { &mut STATE }
}

fn main() {
    unsafe {
        let mutex_name = w("Local\\RelogioSP_SingleInstance");
        CreateMutexW(null(), 1, mutex_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        std::thread::spawn(ntp_loop);

        let hinst = GetModuleHandleW(null());
        let class = w("RelogioSPOverlay");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        state().taskbar_created_msg = RegisterWindowMessageW(w("TaskbarCreated").as_ptr());

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.as_ptr(),
            w(APP_NAME).as_ptr(),
            WS_POPUP,
            0, 0, 0, 0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);

        add_tray_icon(hwnd);
        SetTimer(hwnd, TIMER_ID, 250, None);
        tick(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            tick(hwnd);
            0
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_TRAY => {
            let ev = (lp as u32) & 0xFFFF;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP {
                show_menu(hwnd);
            }
            0
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            PostQuitMessage(0);
            0
        }
        _ if msg == state().taskbar_created_msg && msg != 0 => {
            add_tray_icon(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn find_clock() -> Option<(HWND, HWND)> {
    unsafe {
        let tray = FindWindowW(w("Shell_TrayWnd").as_ptr(), null());
        if tray.is_null() {
            return None;
        }
        let notify = FindWindowExW(tray, null_mut(), w("TrayNotifyWnd").as_ptr(), null());
        if notify.is_null() {
            return None;
        }
        let clock = FindWindowExW(notify, null_mut(), w("TrayClockWClass").as_ptr(), null());
        if clock.is_null() {
            return None;
        }
        Some((tray, clock))
    }
}

fn foreground_is_fullscreen(clock: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, cls.as_mut_ptr(), cls.len() as i32) as usize;
        let name = String::from_utf16_lossy(&cls[..n]);
        if matches!(name.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        let mon = MonitorFromWindow(clock, MONITOR_DEFAULTTONEAREST);
        if MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) != mon {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(mon, &mut mi);
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(fg, &mut r);
        r.left <= mi.rcMonitor.left
            && r.top <= mi.rcMonitor.top
            && r.right >= mi.rcMonitor.right
            && r.bottom >= mi.rcMonitor.bottom
    }
}

fn tick(hwnd: HWND) {
    let st = state();
    let Some((tray, clock)) = find_clock() else {
        hide(hwnd);
        return;
    };
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(clock, &mut r);
        if IsWindowVisible(tray) == 0 || r.right - r.left <= 0 || r.bottom - r.top <= 2 || foreground_is_fullscreen(clock) {
            hide(hwnd);
            return;
        }

        let dpi = GetDpiForWindow(clock).max(96);
        let bg = sample_background(&r);
        let text = format_now(r.bottom - r.top, dpi);

        let moved = !rect_eq(&st.clock_rect, &r);
        let changed = moved || st.bg != bg || st.text != text || st.dpi != dpi || !st.visible;
        st.clock_rect = r;
        st.dpi = dpi;
        st.bg = bg;
        st.text = text;

        // Overlay starts 1px below the clock's top edge so that row stays visible for background sampling.
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            r.left,
            r.top + 1,
            r.right - r.left,
            r.bottom - r.top - 1,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        st.visible = true;
        if changed {
            InvalidateRect(hwnd, null(), 0);
        }
    }
}

fn hide(hwnd: HWND) {
    let st = state();
    if st.visible {
        unsafe { ShowWindow(hwnd, SW_HIDE) };
        st.visible = false;
    }
}

fn rect_eq(a: &RECT, b: &RECT) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

fn sample_background(r: &RECT) -> COLORREF {
    unsafe {
        let dc = GetDC(null_mut());
        let c = GetPixel(dc, (r.left + r.right) / 2, r.top);
        ReleaseDC(null_mut(), dc);
        if c == CLR_INVALID { 0x00101010 } else { c }
    }
}

fn now_sao_paulo() -> SYSTEMTIME {
    unsafe {
        let mut ft: FILETIME = std::mem::zeroed();
        GetSystemTimePreciseAsFileTime(&mut ft);
        let utc = ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64;
        let local = utc + NTP_OFFSET.load(Ordering::Relaxed) + UTC_OFFSET_100NS;
        let ft = FILETIME { dwLowDateTime: local as u32, dwHighDateTime: (local >> 32) as u32 };
        let mut st: SYSTEMTIME = std::mem::zeroed();
        FileTimeToSystemTime(&ft, &mut st);
        st
    }
}

fn line_height_px(dpi: u32) -> i32 {
    (9 * dpi as i32 * 4 / 3) / 72 + 2
}

fn format_now(height: i32, dpi: u32) -> Vec<u16> {
    let st = now_sao_paulo();
    let mut time = [0u16; 64];
    let mut date = [0u16; 64];
    unsafe {
        let tn = GetTimeFormatEx(null(), TIME_NOSECONDS, &st, null(), time.as_mut_ptr(), 64) as usize;
        let dn = GetDateFormatEx(null(), DATE_SHORTDATE, &st, null(), date.as_mut_ptr(), 64, null()) as usize;
        let mut out: Vec<u16> = time[..tn.saturating_sub(1)].to_vec();
        if height >= line_height_px(dpi) * 2 {
            out.push('\n' as u16);
            out.extend_from_slice(&date[..dn.saturating_sub(1)]);
        }
        out
    }
}

fn paint(hwnd: HWND) {
    let st = state();
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let (w_, h_) = (rc.right - rc.left, rc.bottom - rc.top);

        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w_, h_);
        let old_bmp = SelectObject(mem, bmp);

        let brush = CreateSolidBrush(st.bg);
        FillRect(mem, &rc, brush);
        DeleteObject(brush);

        let (r, g, b) = ((st.bg & 0xFF) as u32, ((st.bg >> 8) & 0xFF) as u32, ((st.bg >> 16) & 0xFF) as u32);
        let luma = (299 * r + 587 * g + 114 * b) / 1000;
        let fg: COLORREF = if luma > 140 { 0x00000000 } else { 0x00FFFFFF };

        let font_h = -((9 * st.dpi as i32) / 72);
        let face = w("Segoe UI");
        let font = CreateFontW(
            font_h, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
        );
        let old_font = SelectObject(mem, font);
        SetBkMode(mem, TRANSPARENT as i32);
        SetTextColor(mem, fg);

        let mut text = st.text.clone();
        let mut measure = rc;
        DrawTextW(mem, text.as_mut_ptr(), text.len() as i32, &mut measure, DT_CENTER | DT_CALCRECT);
        let text_h = measure.bottom - measure.top;
        // The real clock window includes the 1px row we left uncovered, so center against the full clock height.
        let full_h = h_ + 1;
        let mut target = RECT { left: 0, top: (full_h - text_h) / 2 - 1, right: w_, bottom: h_ };
        DrawTextW(mem, text.as_mut_ptr(), text.len() as i32, &mut target, DT_CENTER | DT_NOPREFIX);

        BitBlt(hdc, 0, 0, w_, h_, mem, 0, 0, SRCCOPY);

        SelectObject(mem, old_font);
        DeleteObject(font);
        SelectObject(mem, old_bmp);
        DeleteObject(bmp);
        DeleteDC(mem);
        EndPaint(hwnd, &ps);
    }
}

fn tray_data(hwnd: HWND) -> NOTIFYICONDATAW {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid
    }
}

fn add_tray_icon(hwnd: HWND) {
    unsafe {
        let mut nid = tray_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
        let tip = w("Relógio São Paulo (UTC-3)");
        let n = tip.len().min(nid.szTip.len());
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = tray_data(hwnd);
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        let auto_flags = MF_STRING | if autostart_enabled() { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(menu, auto_flags, MENU_AUTOSTART, w("Iniciar com o Windows").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, w("Sair").as_ptr());

        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, null());
        DestroyMenu(menu);

        match cmd as usize {
            MENU_AUTOSTART => set_autostart(!autostart_enabled()),
            MENU_EXIT => {
                DestroyWindow(hwnd);
            }
            _ => {}
        }
    }
}

fn autostart_enabled() -> bool {
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w(RUN_KEY).as_ptr(),
            w(APP_NAME).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            null_mut(),
        ) == ERROR_SUCCESS
    }
}

fn set_autostart(enable: bool) {
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w(RUN_KEY).as_ptr(), 0, KEY_SET_VALUE, &mut key) != ERROR_SUCCESS {
            return;
        }
        let name = w(APP_NAME);
        if enable {
            let mut path = [0u16; 1024];
            let n = GetModuleFileNameW(null_mut(), path.as_mut_ptr(), path.len() as u32) as usize;
            let exe = String::from_utf16_lossy(&path[..n]);
            let value = w(&format!("\"{exe}\""));
            RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, value.as_ptr() as *const u8, (value.len() * 2) as u32);
        } else {
            RegDeleteValueW(key, name.as_ptr());
        }
        RegCloseKey(key);
    }
}

fn system_filetime() -> i64 {
    unsafe {
        let mut ft: FILETIME = std::mem::zeroed();
        GetSystemTimePreciseAsFileTime(&mut ft);
        ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
    }
}

fn ntp_to_filetime(b: &[u8]) -> i64 {
    const NTP_TO_FILETIME_SECS: i64 = 9_435_484_800;
    let secs = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as i64;
    let frac = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as i64;
    (secs + NTP_TO_FILETIME_SECS) * 10_000_000 + ((frac * 10_000_000) >> 32)
}

fn query_ntp(server: &str) -> Option<i64> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    sock.connect(server).ok()?;
    let mut req = [0u8; 48];
    req[0] = 0x23;
    let t0 = system_filetime();
    sock.send(&req).ok()?;
    let mut resp = [0u8; 48];
    let n = sock.recv(&mut resp).ok()?;
    let t3 = system_filetime();
    if n < 48 || resp[1] == 0 {
        return None;
    }
    let t1 = ntp_to_filetime(&resp[32..40]);
    let t2 = ntp_to_filetime(&resp[40..48]);
    let offset = ((t1 - t0) + (t2 - t3)) / 2;
    (offset.abs() < MAX_SANE_NTP_OFFSET_100NS).then_some(offset)
}

fn ntp_loop() {
    loop {
        if let Some(off) = NTP_SERVERS.iter().find_map(|s| query_ntp(s)) {
            NTP_OFFSET.store(off, Ordering::Relaxed);
            std::thread::sleep(NTP_INTERVAL);
        } else {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}
