//! Everything that touches Explorer and other apps' windows.
use crate::gfx::{fit, icon_from_bitmap, Icon, R};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

// ---------- the Windows taskbar ----------

/// Explorer's own taskbar, never the stand-in from `tray.rs`.
pub fn native_taskbar() -> Option<HWND> {
    let mut at = None;
    loop {
        let h = unsafe { FindWindowExW(None, at, windows::core::w!("Shell_TrayWnd"), None).ok()? };
        if title(h) != "glint:host" {
            return Some(h);
        }
        at = Some(h);
    }
}
/// The taskbars Explorer draws on further screens.
fn secondary() -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::new();
    while let Ok(h) = unsafe { FindWindowExW(None, v.last().copied(), windows::core::w!("Shell_SecondaryTrayWnd"), None) } {
        v.push(h);
    }
    v
}
fn abd() -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() }
}
pub fn taskbar_state() -> u32 {
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd()) as u32 }
}
fn set_taskbar_state(s: u32) {
    let mut d = abd();
    d.hWnd = native_taskbar().unwrap_or_default();
    d.lParam = LPARAM(s as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut d);
    }
}
pub fn hide_taskbar() {
    for h in native_taskbar().into_iter().chain(secondary()) {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}
static HOLD: AtomicBool = AtomicBool::new(false);
/// While held, the taskbar is put away again the moment Explorer shows it. Explorer does that whenever
/// the work area, an app bar or its own auto-hide state changes.
pub fn hold(on: bool) {
    HOLD.store(on, Relaxed);
    if on {
        hide_taskbar();
    }
}
/// Event-driven, so holding the taskbar down costs nothing while nothing happens.
pub fn watch_taskbar() {
    unsafe extern "system" fn cb(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
        if obj == 0 && HOLD.load(Relaxed) && native_taskbar() == Some(h) {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
    if let Some(t) = native_taskbar() {
        unsafe {
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(t, Some(&mut pid));
            let _ = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(cb), pid, tid, WINEVENT_OUTOFCONTEXT);
        }
    }
}
/// Auto-hide releases the strip of screen the taskbar reserved; then hide the window itself.
pub fn take_over() {
    set_taskbar_state(ABS_AUTOHIDE);
    hold(true);
}
/// Idempotent: also run by the guard process, and by `glint --restore`.
pub fn restore(original: u32) {
    hold(false);
    set_taskbar_state(original);
    unsafe {
        for h in native_taskbar().into_iter().chain(secondary()) {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
    for h in windows() {
        border(h, None);
    }
    let _ = std::fs::remove_file(state_file());
}
/// Remembers the user's own taskbar setting across a crash or power loss.
fn state_file() -> PathBuf {
    crate::config::dir().join("glint.restore")
}
pub fn original_state() -> u32 {
    if let Some(v) = std::fs::read_to_string(state_file()).ok().and_then(|s| s.trim().parse().ok()) {
        return v;
    }
    let v = taskbar_state();
    let _ = std::fs::write(state_file(), v.to_string());
    v
}

/// Reserve (or release) a strip of the screen so maximised windows stop above the dock.
pub fn reserve(h: HWND, on: bool, top: bool, mon: R, thick: i32, msg: u32) {
    let mut d = abd();
    d.hWnd = h;
    d.uCallbackMessage = msg;
    unsafe {
        if !on {
            SHAppBarMessage(ABM_REMOVE, &mut d);
            return;
        }
        SHAppBarMessage(ABM_NEW, &mut d);
        d.uEdge = if top { ABE_TOP } else { ABE_BOTTOM };
        d.rc = RECT { left: mon.x, top: mon.y, right: mon.x + mon.w, bottom: mon.y + mon.h };
        if top {
            d.rc.bottom = d.rc.top + thick;
        } else {
            d.rc.top = d.rc.bottom - thick;
        }
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        if top {
            d.rc.bottom = d.rc.top + thick;
        } else {
            d.rc.top = d.rc.bottom - thick;
        }
        SHAppBarMessage(ABM_SETPOS, &mut d);
    }
}

/// Outline one window in `Some(0xRRGGBB)`, or give it back its default border.
pub fn border(h: HWND, c: Option<u32>) {
    let v: u32 = match c {
        Some(c) => (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16 & 0xFF),
        None => DWMWA_COLOR_DEFAULT,
    };
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &v as *const u32 as *const _, 4);
    }
}

// ---------- windows ----------

fn cloaked(h: HWND) -> bool {
    let mut v = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut u32 as *mut _, 4);
    }
    v != 0
}
pub fn class_of(h: HWND) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
pub fn title(h: HWND) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
/// The same rule Alt+Tab uses, roughly: visible, unowned, titled, on this virtual desktop.
fn is_app(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() || GetWindowTextLengthW(h) == 0 {
            return false;
        }
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        if ex & WS_EX_APPWINDOW.0 == 0 {
            if ex & WS_EX_NOACTIVATE.0 != 0 || GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return false;
            }
        }
        !cloaked(h) && !matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Windows.UI.Core.CoreWindow")
    }
}
/// Top-level app windows, front to back.
pub fn windows() -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        if is_app(h) {
            (*(l.0 as *mut Vec<HWND>)).push(h);
        }
        true.into()
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}
pub fn exe_of(h: HWND) -> Option<String> {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    exe_of_pid(pid)
}
/// "C:\\...\\brave.exe" -> "Brave"
pub fn pretty(exe: &str) -> String {
    let s = std::path::Path::new(exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
pub fn exe_of_pid(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let r = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        r.ok()?;
        Some(String::from_utf16_lossy(&b[..n as usize]))
    }
}
fn aumid(h: HWND) -> Option<String> {
    unsafe {
        let s: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let key = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
        let v = s.GetValue(&key).ok()?;
        let s = v.to_string();
        (!s.is_empty()).then_some(s)
    }
}
/// What a window belongs to: the exe path, or the app id for Store apps, which all share one host exe.
pub fn app_of(h: HWND) -> String {
    let exe = exe_of(h).unwrap_or_default();
    if exe.to_lowercase().ends_with("applicationframehost.exe") {
        if let Some(a) = aumid(h) {
            return format!(r"shell:AppsFolder\{a}");
        }
    }
    exe
}

pub fn focus(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}
pub fn minimize(h: HWND) {
    unsafe {
        let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
    }
}
pub fn close(h: HWND) {
    unsafe {
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}
/// True when `h` covers its whole monitor and is not the desktop (a game, a video, a slideshow).
pub fn is_fullscreen(h: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        if h.is_invalid() || GetWindowRect(h, &mut r).is_err() || matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "XamlExplorerHostIslandWindow") {
            return false;
        }
        // A maximised window can also span the screen when nothing is reserved; it still has a caption.
        if IsZoomed(h).as_bool() && GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let m = MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(m, &mut mi);
        let s = mi.rcMonitor;
        mi.dwFlags & 1 != 0 && r.left <= s.left && r.top <= s.top && r.right >= s.right && r.bottom >= s.bottom
    }
}
/// Full bounds and work area of the primary monitor.
pub fn primary() -> (R, R) {
    unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut mi);
        let f = |r: RECT| R::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
        (f(mi.rcMonitor), f(mi.rcWork))
    }
}

/// The windows worth tiling: resizable, not minimised, on the primary monitor.
pub fn tileable() -> Vec<HWND> {
    windows()
        .into_iter()
        .filter(|h| unsafe {
            !IsIconic(*h).as_bool()
                && MonitorFromWindow(*h, MONITOR_DEFAULTTONULL) == MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
                && GetWindowLongPtrW(*h, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0
        })
        .take(6)
        .collect()
}
/// Master on the left, the rest stacked on the right. Returns each window's place so it can be undone.
pub fn tile(ws: Vec<HWND>, area: R, gap: i32) -> Vec<(isize, WINDOWPLACEMENT)> {
    let slots = layout(area, gap, ws.len());
    let mut undo = Vec::new();
    for (h, r) in ws.into_iter().zip(slots) {
        unsafe {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut p).is_ok() {
                undo.push((h.0 as isize, p));
            }
            if IsZoomed(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            // Windows 11 frames include invisible resize borders; grow the rect so visible edges line up.
            let (mut o, mut v) = (RECT::default(), RECT::default());
            let _ = GetWindowRect(h, &mut o);
            let _ = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut v as *mut _ as *mut _, size_of::<RECT>() as u32);
            let (l, t) = (v.left - o.left, v.top - o.top);
            let _ = SetWindowPos(h, None, r.x - l, r.y - t, r.w + l + o.right - v.right, r.h + t + o.bottom - v.bottom,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
    undo
}
pub fn untile(v: &[(isize, WINDOWPLACEMENT)]) {
    for (h, p) in v {
        let h = HWND(*h as *mut _);
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = SetWindowPlacement(h, p);
            }
        }
    }
}
pub fn layout(a: R, g: i32, n: usize) -> Vec<R> {
    let a = a.inset(g);
    match n {
        0 => vec![],
        1 => vec![a],
        _ => {
            let k = n as i32 - 1;
            let mw = (a.w - g) * 11 / 20;
            let h = (a.h - g * (k - 1)) / k;
            let mut v = vec![R::new(a.x, a.y, mw, a.h)];
            v.extend((0..k).map(|i| R::new(a.x + mw + g, a.y + i * (h + g), a.w - mw - g, h)));
            v
        }
    }
}

// ---------- icons, pins, app list ----------

/// Icon for a path, a .lnk or a `shell:AppsFolder\...` name.
pub fn icon_for(name: &str, size: i32) -> Option<Icon> {
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(name), None).ok()?;
        let b = f.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let i = icon_from_bitmap(b, size);
        let _ = DeleteObject(b.into());
        i
    }
}
/// Documents an app opened recently, from the same list its Windows jump list uses.
pub fn recent(app_id: &str) -> Vec<(String, String)> {
    let get = || -> windows::core::Result<Vec<(String, String)>> {
        unsafe {
            let l: IApplicationDocumentLists = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER)?;
            l.SetAppID(&HSTRING::from(app_id))?;
            let a: windows::Win32::UI::Shell::Common::IObjectArray = l.GetList(ADLT_RECENT, 8)?;
            let mut v = Vec::new();
            for i in 0..a.GetCount()? {
                let Ok(s) = a.GetAt::<IShellItem>(i) else { continue };
                let text = |k| s.GetDisplayName(k).map(|p: PWSTR| { let t = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as *const _)); t });
                if let (Ok(n), Ok(p)) = (text(SIGDN_NORMALDISPLAY), text(SIGDN_DESKTOPABSOLUTEPARSING)) {
                    v.push((n, p));
                }
            }
            Ok(v)
        }
    };
    get().unwrap_or_default()
}
/// Programs whose tray icon the user has told Windows to keep on the taskbar.
pub fn promoted() -> Vec<String> {
    use windows::Win32::System::Registry::*;
    let mut out = Vec::new();
    let root = windows::core::w!(r"Control Panel\NotifyIconSettings");
    unsafe {
        let mut k = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, root, None, KEY_READ, &mut k) != ERROR_SUCCESS {
            return out;
        }
        for i in 0.. {
            let mut n = [0u16; 64];
            let mut len = 64;
            if RegEnumKeyExW(k, i, Some(PWSTR(n.as_mut_ptr())), &mut len, None, None, None, None) != ERROR_SUCCESS {
                break;
            }
            let sub = PCWSTR(n.as_ptr());
            let (mut on, mut sz) = (0u32, 4u32);
            let _ = RegGetValueW(k, sub, windows::core::w!("IsPromoted"), RRF_RT_REG_DWORD, None, Some(&mut on as *mut u32 as *mut _), Some(&mut sz));
            let mut p = [0u16; 600];
            let mut sz = 1200u32;
            if on == 1 && RegGetValueW(k, sub, windows::core::w!("ExecutablePath"), RRF_RT_REG_SZ, None, Some(p.as_mut_ptr() as *mut _), Some(&mut sz)) == ERROR_SUCCESS {
                let s = String::from_utf16_lossy(&p[..(sz as usize / 2).saturating_sub(1)]);
                out.push(s.rsplit('\\').next().unwrap_or("").to_lowercase());
            }
        }
        let _ = RegCloseKey(k);
    }
    out
}
pub fn app_id_of(h: HWND) -> Option<String> {
    aumid(h)
}
/// Fallback: whatever icon the window itself shows.
pub fn icon_of_window(h: HWND, size: i32) -> Option<Icon> {
    unsafe {
        let mut r = 0usize;
        SendMessageTimeoutW(h, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, 80, Some(&mut r));
        if r == 0 {
            r = GetClassLongPtrW(h, GCLP_HICON);
        }
        if r == 0 {
            return None;
        }
        let mut d = crate::gfx::Dib::new(size, size);
        d.px().fill(0);
        DrawIconEx(d.dc, 0, 0, HICON(r as *mut _), size, size, 0, None, DI_NORMAL).ok()?;
        Some(fit(d.px().to_vec(), size, size, size))
    }
}

pub struct Pin {
    pub name: String,
    pub launch: String,
    pub target: String,
}
/// The apps already pinned to the Windows taskbar.
pub fn pins() -> Vec<Pin> {
    let dir = PathBuf::from(std::env::var("APPDATA").unwrap_or_default())
        .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let mut v: Vec<(std::time::SystemTime, Pin)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .map(|e| {
            let p = e.path();
            let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let launch = p.to_string_lossy().into_owned();
            let mut target = link_target(&launch).unwrap_or_default();
            if target.is_empty() && name == "File Explorer" {
                target = format!(r"{}\explorer.exe", std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into()));
            }
            let at = e.metadata().and_then(|m| m.created()).unwrap_or(std::time::UNIX_EPOCH);
            (at, Pin { name, launch, target })
        })
        .collect();
    v.sort_by_key(|p| p.0);
    v.into_iter().map(|p| p.1).collect()
}
fn link_target(lnk: &str) -> Option<String> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        l.GetPath(&mut b, &mut WIN32_FIND_DATAW::default(), 0).ok()?;
        let n = b.iter().position(|c| *c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&b[..n]))
    }
}

#[derive(PartialEq)]
pub struct AppEntry {
    pub name: String,
    pub id: String,
}
/// Every installed app, Store and desktop alike (the same list the Start menu shows).
pub fn installed() -> Vec<AppEntry> {
    let mut out: Vec<AppEntry> = Vec::new();
    unsafe {
        let Ok(f) = SHCreateItemFromParsingName::<_, _, IShellItem>(windows::core::w!("shell:AppsFolder"), None) else { return out };
        let Ok(e) = f.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut it = [None];
            if e.Next(&mut it, None).is_err() {
                break;
            }
            let Some(i) = it[0].take() else { break };
            let get = |k| {
                i.GetDisplayName(k).ok().map(|p: PWSTR| {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
            };
            if let (Some(name), Some(id)) = (get(SIGDN_NORMALDISPLAY), get(SIGDN_PARENTRELATIVEPARSING)) {
                let l = name.to_lowercase();
                if !l.contains("uninstall") && !id.starts_with("http") {
                    out.push(AppEntry { name, id: format!(r"shell:AppsFolder\{id}") });
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}
/// Settings open in Notepad: Windows has no default program for .toml files.
pub fn edit(file: &std::path::Path) {
    let _ = std::process::Command::new("notepad.exe").arg(file).spawn();
}
pub fn open(target: &str) {
    unsafe {
        ShellExecuteW(None, windows::core::w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Uses three throwaway windows of its own, never the user's.
    #[test]
    fn tile_places_real_windows_and_undo_puts_them_back() {
        unsafe {
            let mk = |i: i32| CreateWindowExW(WS_EX_NOACTIVATE, windows::core::w!("STATIC"), windows::core::w!("glint test"),
                WS_OVERLAPPEDWINDOW, 40 + i * 30, 40 + i * 30, 500, 400, None, None, None, None).unwrap();
            let ws: Vec<HWND> = (0..3).map(mk).collect();
            let at = |h: &HWND| { let mut r = RECT::default(); GetWindowRect(*h, &mut r).unwrap(); r };
            let before: Vec<RECT> = ws.iter().map(at).collect();
            ws.iter().for_each(|h| { let _ = ShowWindow(*h, SW_SHOWNOACTIVATE); });
            let undo = tile(ws.clone(), R::new(0, 0, 1200, 800), 10);
            let moved: Vec<RECT> = ws.iter().map(at).collect();
            untile(&undo);
            let after: Vec<RECT> = ws.iter().map(at).collect();
            ws.iter().for_each(|h| { let _ = DestroyWindow(*h); });
            assert_eq!(undo.len(), 3);
            assert!(moved[0].right <= moved[1].left + 20 && moved[1].bottom <= moved[2].top + 20, "{moved:?}");
            assert_eq!(before, after);
        }
    }
    #[test]
    fn layouts_fill_without_overlap() {
        let a = R::new(0, 0, 2560, 1500);
        for n in 1..=6 {
            let v = layout(a, 10, n);
            assert_eq!(v.len(), n);
            for (i, r) in v.iter().enumerate() {
                assert!(r.x >= 10 && r.y >= 10 && r.x + r.w <= 2550 && r.y + r.h <= 1490 && r.w > 0 && r.h > 0);
                for q in &v[i + 1..] {
                    assert!(r.x + r.w <= q.x || q.x + q.w <= r.x || r.y + r.h <= q.y || q.y + q.h <= r.y);
                }
            }
        }
    }
}
