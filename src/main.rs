#![windows_subsystem = "windows"]
mod config;
mod gfx;
mod keys;
mod net;
mod pad;
mod search;
mod shell;
mod sys;
mod tray;
mod ui;

use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const HELP: &str = "glint              start
glint --quit       stop, and give the Windows taskbar back
glint --restore    only give the Windows taskbar back (after a crash)
glint --install    copy to your user folder and start at sign-in
glint --uninstall  undo --install";

/// A second, windowless copy that sleeps until the main process ends for any reason, then
/// restores the taskbar. Without it, a crash would leave you with no taskbar at all.
pub fn spawn_guard(original: u32) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(["--guard", &std::process::id().to_string(), &original.to_string()]).spawn();
    }
}
fn guard(pid: u32, original: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, INFINITE);
        }
    }
    shell::restore(original);
}
fn quit() -> bool {
    unsafe {
        match FindWindowW(ui::CLASS, w!("glint:edge")) {
            Ok(h) => PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok(),
            Err(_) => false,
        }
    }
}

const ONE: windows::core::PCWSTR = w!(r"Local\GlintShell");
/// Whether a copy, from any folder, still holds the single-instance mark.
fn running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, ONE).map(|h| CloseHandle(h)).is_ok() }
}
const RUN: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
fn home() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Glint")
}
fn install() -> std::io::Result<()> {
    quit();
    let to = home();
    let exe = to.join("glint.exe");
    let me = std::env::current_exe()?;
    let same = std::fs::canonicalize(&me).ok() == std::fs::canonicalize(&exe).ok();
    // A running copy may live in another folder: wait for it to end, and for its guard to let go of the file.
    let locked = || !same && exe.exists() && std::fs::OpenOptions::new().write(true).open(&exe).is_err();
    for _ in 0..80 {
        if !running() && !locked() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    std::fs::create_dir_all(&to)?;
    if !same {
        std::fs::copy(&me, &exe)?;
    }
    if config::path().exists() && !to.join("glint.toml").exists() {
        std::fs::copy(config::path(), to.join("glint.toml"))?;
    }
    let v: Vec<u16> = format!("\"{}\"", exe.display()).encode_utf16().chain([0]).collect();
    let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Glint"), REG_SZ.0, Some(v.as_ptr() as *const _), v.len() as u32 * 2) };
    if r != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(r.0 as i32));
    }
    std::process::Command::new(&exe).spawn()?;
    println!("Installed to {}. It is running now and will start each time you sign in.", exe.display());
    Ok(())
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if a.first().is_some_and(|x| x != "--guard") {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    match a.first().map(String::as_str) {
        None => {}
        Some("--guard") => {
            let n = |i: usize| a.get(i).and_then(|v| v.parse().ok());
            if let (Some(p), Some(o)) = (n(1), n(2)) {
                guard(p, o);
            }
            return;
        }
        Some("--quit") => return println!("{}", if quit() { "Glint is closing." } else { "Glint is not running." }),
        Some("--restore") => {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            return shell::restore(shell::original_state());
        }
        Some("--install") => {
            if let Err(e) = install() {
                println!("Install failed: {e}");
            }
            return;
        }
        Some("--uninstall") => {
            quit();
            unsafe {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Glint"));
            }
            return println!("Sign-in entry removed. Delete {} to remove the files.", home().display());
        }
        Some(_) => return println!("{HELP}"),
    }
    unsafe {
        let m = CreateMutexW(None, false, ONE);
        if m.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
    }
    ui::run();
}
