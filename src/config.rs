//! `glint.toml` (a flat key = value file next to the exe) and Glint's one look.
use crate::gfx::Col;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Col,
    pub fg: Col,
    pub accent: Col,
}
pub const LOOK: Theme = Theme { bg: Col::hex(0x1F1112), fg: Col::hex(0xE9E7E2), accent: Col::hex(0xFA7883) };

#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub top: bool,
    pub autohide: bool,
    pub reserve_space: bool,
    pub replace_taskbar: bool,
    pub blur: bool,
    pub opacity: f32,
    pub size: i32,
    pub margin: i32,
    pub border: bool,
    pub clock_24h: bool,
    pub key_launcher: String,
    pub key_panel: String,
    pub key_tile: String,
    pub key_clipboard: String,
    pub alt_tab: bool,
    pub win_key: bool,
    pub clipboard: bool,
    pub touchpad: bool,
    pub key_quit: String,
}
impl Default for Config {
    fn default() -> Self {
        Config {
            top: false,
            autohide: true,
            reserve_space: false,
            replace_taskbar: true,
            blur: true,
            opacity: 0.72,
            size: 48,
            margin: 8,
            border: true,
            clock_24h: false,
            key_launcher: "alt+space".into(),
            key_panel: "ctrl+alt+c".into(),
            key_tile: "ctrl+alt+t".into(),
            key_clipboard: "ctrl+alt+v".into(),
            alt_tab: true,
            win_key: true,
            clipboard: true,
            touchpad: true,
            key_quit: "ctrl+alt+shift+q".into(),
        }
    }
}

pub fn dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default()
}
pub fn path() -> PathBuf {
    dir().join("glint.toml")
}

impl Config {
    pub fn parse(s: &str) -> Config {
        let mut c = Config::default();
        for line in s.lines() {
            let line = line.split('#').next().unwrap_or("");
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().trim_matches('"').trim();
            let flag = |d: bool| match v {
                "true" => true,
                "false" => false,
                _ => d,
            };
            let num = |d: i32, lo: i32, hi: i32| v.parse().map(|n: i32| n.clamp(lo, hi)).unwrap_or(d);
            match k.trim() {
                "position" => c.top = v == "top",
                "autohide" => c.autohide = flag(c.autohide),
                "reserve_space" => c.reserve_space = flag(c.reserve_space),
                "replace_taskbar" => c.replace_taskbar = flag(c.replace_taskbar),
                "blur" => c.blur = flag(c.blur),
                "opacity" => c.opacity = v.parse().unwrap_or(c.opacity).clamp(0.2, 1.0),
                "size" => c.size = num(c.size, 36, 80),
                "margin" => c.margin = num(c.margin, 0, 40),
                "border" => c.border = flag(c.border),
                "clock_24h" => c.clock_24h = flag(c.clock_24h),
                "key_launcher" => c.key_launcher = v.into(),
                "key_panel" => c.key_panel = v.into(),
                "key_tile" => c.key_tile = v.into(),
                "key_clipboard" => c.key_clipboard = v.into(),
                "alt_tab" => c.alt_tab = flag(c.alt_tab),
                "win_key" => c.win_key = flag(c.win_key),
                "clipboard" => c.clipboard = flag(c.clipboard),
                "touchpad" => c.touchpad = flag(c.touchpad),
                "key_quit" => c.key_quit = v.into(),
                _ => {}
            }
        }
        c
    }
    /// None when the file is there but cannot be read just now, for example while an editor saves it.
    /// The shipped settings are written only when there is no file, never over one.
    pub fn load() -> Option<Config> {
        match read(&path()) {
            Ok(s) => Some(Config::parse(&s)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let _ = std::fs::write(path(), include_str!("../glint.toml"));
                Some(Config::default())
            }
            Err(_) => None,
        }
    }
    /// Rewrite one setting in place, so comments and other edits survive.
    pub fn save(key: &str, val: &str) {
        let s = match read(&path()) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(_) => return,
        };
        let _ = std::fs::write(path(), with(&s, key, val));
    }
}

/// Accepts whatever encoding an editor left: a stray byte in a comment must not cost the settings.
fn read(p: &Path) -> std::io::Result<String> {
    let b = std::fs::read(p)?;
    Ok(String::from_utf8_lossy(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).into_owned())
}
fn with(s: &str, key: &str, val: &str) -> String {
    let mut done = false;
    let mut out: Vec<String> = s
        .lines()
        .map(|l| {
            if !done && l.split('=').next().map(str::trim) == Some(key) {
                done = true;
                let note = l.find('#').map_or(String::new(), |i| format!("   {}", &l[i..]));
                format!("{key} = {val}{note}")
            } else {
                l.to_string()
            }
        })
        .collect();
    if !done {
        out.push(format!("{key} = {val}"));
    }
    out.join("\n") + "\n"
}

/// "ctrl+alt+t" -> (modifier bits as RegisterHotKey wants them, virtual key)
pub fn hotkey(s: &str) -> Option<(u32, u32)> {
    let (mut m, mut vk) = (0u32, 0u32);
    for p in s.to_lowercase().split('+') {
        match p.trim() {
            "alt" => m |= 1,
            "ctrl" => m |= 2,
            "shift" => m |= 4,
            "win" => m |= 8,
            "space" => vk = 0x20,
            "tab" => vk = 0x09,
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => vk = k.as_bytes()[0].to_ascii_uppercase() as u32,
            k if k.starts_with('f') => vk = 0x6F + k[1..].parse::<u32>().ok().filter(|n| (1..=24).contains(n))?,
            _ => return None,
        }
    }
    (vk != 0 && m != 0).then_some((m, vk))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shipped_config_equals_defaults() {
        assert_eq!(Config::parse(include_str!("../glint.toml")), Config::default());
    }
    #[test]
    fn bad_values_fall_back() {
        let c = Config::parse("opacity = lots\nsize = 9999\nblur = maybe\nnonsense\n= =\n");
        assert_eq!((c.opacity, c.size, c.blur), (0.72, 80, true));
    }
    #[test]
    fn saving_one_setting_keeps_the_rest() {
        let s = with("# hi\nblur = true # x\nsize = 48\n", "blur", "false");
        assert_eq!(s, "# hi\nblur = false   # x\nsize = 48\n");
        assert_eq!(with("", "blur", "false"), "blur = false\n");
    }
    #[test]
    fn odd_bytes_do_not_lose_settings() {
        let p = std::env::temp_dir().join(format!("glint-test-{}.toml", std::process::id()));
        std::fs::write(&p, b"\xEF\xBB\xBFsize = 60\n# caf\xE9\nblur = false\n").unwrap();
        let s = read(&p);
        let _ = std::fs::remove_file(&p);
        let c = Config::parse(&s.unwrap());
        assert_eq!((c.size, c.blur), (60, false));
        assert_eq!(read(&p).unwrap_err().kind(), ErrorKind::NotFound);
    }
    #[test]
    fn hotkeys() {
        assert_eq!(hotkey("alt+space"), Some((1, 0x20)));
        assert_eq!(hotkey("Ctrl+Alt+T"), Some((3, 0x54)));
        assert_eq!(hotkey("win+f5"), Some((8, 0x74)));
        assert_eq!(hotkey("t"), None);
        assert_eq!(hotkey("alt+"), None);
    }
}
