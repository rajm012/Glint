# Glint

A small desktop shell for Windows 11 in Rust. It replaces the Windows taskbar, tray, Start, Alt+Tab and quick
settings with its own. One exe, one dependency (Microsoft's `windows` crate), no web view and no GPU context:
everything is painted by a small software canvas in `src/gfx.rs`.

![The bar at the bottom of the screen: control panel on the left, apps in the middle, tray, Wi-Fi, volume, battery, notifications and clock on the right](docs/bar.jpg)

![The three parts of the bar up close](docs/parts.jpg)

All three parts are out here (`autohide = false`). Normally they stay hidden, and each comes out when you touch the edge
of the screen near it.

## Download

Get `glint.exe` from the [latest release](https://github.com/rajm012/glint/releases/latest). It needs 64-bit Windows 11
and nothing else.

1. Put it in a folder of its own and double-click it. Your Windows taskbar goes away and Glint takes its place: touch the
   bottom edge of the screen to bring it out.
2. To stop, press Ctrl+Alt+Shift+Q. The Windows taskbar comes back.
3. To keep it, open a terminal in that folder and run `.\glint.exe --install`. It then starts every time you sign in.

The file is not signed, so Windows may warn you the first time ("More info", then "Run anyway"). If you would rather not,
build it yourself: see [Build](#build).

## Run

    glint              start
    glint --quit       stop, and give the Windows taskbar back
    glint --restore    only give the Windows taskbar back
    glint --install    copy to your user folder, start it, and start it at every sign-in
    glint --uninstall  remove the sign-in entry

To try it beside the normal taskbar, set `replace_taskbar = false` in `glint.toml` first.

## Use

| Keys | What |
| --- | --- |
| Touch the bottom edge | bring out the part of the bar that lives there (left, middle or right), over your windows |
| Win, or Alt+Space | Start: app grid, then search as you type |
| Win+1 to Win+9 | that app on the bar; again to go through its windows |
| Win+A | control panel |
| Alt+Tab | switcher with live previews |
| Ctrl+Alt+V | clipboard history, Enter pastes |
| Ctrl+Alt+C, or click the pill | control panel |
| Ctrl+Alt+T | tile windows, again to undo |
| Ctrl+Alt+Shift+Q | quit |

On a laptop with a precision touchpad, slide one finger along its right edge for volume and its left edge for
brightness, or swipe along the bottom edge for the next track (right) or the previous one (left). The pointer stays where
it is. `touchpad = false` turns this off.

Start also understands sums (`12*(3+4)`), `timer 10`, `timer 90s tea`, `lock`, `sleep`, `restart` and `shut down`.
Sleep, restart and shut down ask first, here and in the control panel.

The bar has the control panel at the far left, your apps in the middle, and tray, Wi-Fi, volume, battery and clock at the
far right. On it:

- Rest the pointer on anything to see what it is. On an open app you get live previews of its windows: click one to
  switch, or use its x to close it.
- Click an app to open it, click again to go through its windows. Middle-click opens a new one, right-click shows
  its windows, recent files and pinning. Drag to reorder.
- The up arrow holds the tray icons. Left, right and double click reach the program as usual; middle-click keeps an
  icon on the bar.
- Click the bell for your notifications, the clock for the calendar, the Wi-Fi mark for networks, the pill for the
  control panel. Scroll over the volume to change it. The line at the far end shows the desktop.
- Right-click an empty spot for Task Manager, settings, and "Bring back the Windows taskbar".

Settings live in `glint.toml` next to the exe and apply within two seconds of saving. The bar never takes space from
your windows unless you set both `autohide = false` and `reserve_space = true`.

## If something goes wrong

A second tiny copy of Glint waits for the first to end, for any reason, and then restores the taskbar.
If both are gone, run `glint --restore`.

## Privacy

Glint makes no network requests of its own; it asks Windows for the Wi-Fi list and leaves passwords to Windows. "Search
the web" in Start hands your words to Google in your browser, only when you pick it. Copied texts stay in memory (the last 30) and are gone when it quits; anything a
password manager marks as private is skipped. The keyboard hook that provides Win, Win+1 to 9, Win+A and Alt+Tab looks for
those keys only (`src/keys.rs`). Finger positions on the touchpad are used only to spot a slide along an edge, and are
never kept (`src/pad.rs`). Turn the features off with `clipboard`, `win_key` and `alt_tab`.

## How the tray works

Programs look for a window of class `Shell_TrayWnd`. Glint keeps one in front of Explorer's and passes every message on,
so both stay in step and nothing is injected anywhere (`src/tray.rs`).

## Build

    cargo build --release

Keep the project in a short path: the GNU toolchain fails when the build folder goes past 260 characters.

## Limits

The bar appears on the primary screen only. The list of past notifications is still the Windows one
(the bell, or Win+N), because Windows shares it only with packaged apps. Joining a new network that needs a password opens the
Windows prompt. App-defined jump list tasks and preview buttons are not shown. While a program running as administrator
is in front, Win and Alt+Tab go to Windows.

## License

[MIT](LICENSE)
