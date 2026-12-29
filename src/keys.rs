//! Alt+Tab, the bare Win key, Win+1..9 and Win+A. Windows will not let a program register these as hotkeys, so a
//! low-level hook watches for exactly those and ignores every other key: nothing is stored,
//! logged or passed on. When it sees one it presses an otherwise unused key (F17) instead, which
//! *is* registered. Arriving as a real hotkey matters: it gives us the right to take focus.
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub static ALT_TAB: AtomicBool = AtomicBool::new(false);
pub static WIN: AtomicBool = AtomicBool::new(false);
/// Win is down and nothing else has been pressed since.
static BARE: AtomicBool = AtomicBool::new(false);
/// What the next Win+F17 means: 0 opens Start, 1..=9 is that app on the bar, 10 is the control panel.
pub static CODE: AtomicI32 = AtomicI32::new(0);
/// Marks our own key presses so the hook lets them through.
const MINE: usize = 0x474C_494E;

fn press(keys: &[(VIRTUAL_KEY, bool)]) {
    let v: Vec<INPUT> = keys
        .iter()
        .map(|(k, up)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: *k,
                    dwFlags: if *up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                    dwExtraInfo: MINE,
                    ..Default::default()
                },
            },
        })
        .collect();
    unsafe {
        SendInput(&v, size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if k.dwExtraInfo != MINE {
            let vk = VIRTUAL_KEY(k.vkCode as u16);
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            if vk == VK_LWIN && WIN.load(Relaxed) {
                if down {
                    // Auto-repeat keeps arriving while held; only the first press starts a tap.
                    if GetAsyncKeyState(VK_LWIN.0 as i32) >= 0 {
                        BARE.store(true, Relaxed);
                    }
                } else if BARE.swap(false, Relaxed) {
                    press(&[(VK_F17, false), (VK_F17, true), (VK_LWIN, true)]);
                    return LRESULT(1);
                }
            } else if down {
                BARE.store(false, Relaxed);
                let held = |k: VIRTUAL_KEY| GetAsyncKeyState(k.0 as i32) < 0;
                let code = match vk.0 {
                    0x31..=0x39 => vk.0 as i32 - 0x30,
                    0x41 => 10, // A
                    _ => 0,
                };
                if code > 0 && WIN.load(Relaxed) && held(VK_LWIN) && !held(VK_CONTROL) && !held(VK_SHIFT) && !held(VK_MENU) {
                    CODE.store(code, Relaxed);
                    press(&[(VK_F17, false), (VK_F17, true)]);
                    return LRESULT(1);
                }
                if vk == VK_TAB && k.flags.contains(LLKHF_ALTDOWN) && ALT_TAB.load(Relaxed) && GetAsyncKeyState(VK_CONTROL.0 as i32) >= 0 {
                    press(&[(VK_F17, false), (VK_F17, true)]);
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// The hook gets a thread of its own, so typing never waits for Glint to finish drawing.
/// Calling this again does nothing.
pub fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().stack_size(128 << 10).spawn(|| unsafe {
        let Ok(_h) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0) else { return };
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {}
    });
}
