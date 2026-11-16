# Sill

A light dock for Windows 11 that replaces the taskbar with one centred glass bar of live widgets.
It is written in Rust against the Win32 and Windows.UI.Composition APIs, with no web runtime and no framework.

Sill is a personal project in active development.
It is built and tested on one Windows 11 laptop and has not been tried anywhere else yet.

## What it does

- **One bar, sized to its content.** The bar sits centred at the bottom of the screen like a macOS dock, and clicks beside it pass through to whatever is behind.
- **Glass over the wallpaper.** A shader refracts and blurs a strip of your wallpaper, follows wallpaper changes, and honours photo rotation.
- **Apps.** Your pinned taskbar shortcuts, then every running app with its open windows grouped.
  Click to launch, switch, cycle through windows, or minimise.
  Right-click for the app's windows, "Open new window" and "Close window".
- **Tray icons.** A ^ button opens a panel with the icons of apps running in the background (Discord, Teams and so on).
  Left and right clicks go to the app, so its own menu opens.
- **Widgets.**

  | Widget | Shows | Click |
  | --- | --- | --- |
  | CPU | Whole-machine load and a short history | Opens Task Manager |
  | Now playing | Previous, play or pause, next, and the title | The buttons control the player |
  | Microphone | Appears while an app is recording | Opens microphone privacy settings |
  | Language | The input language, for example ENG | Switches the language of the app in front |
  | Wi-Fi | Signal strength | Opens or closes Quick settings |
  | Volume | Level and mute | Mutes; either scroll wheel changes the level |
  | Battery | Charge and charging state | Opens Power & battery settings |
  | Clock | The time | Toggles the date |

- **Gets out of the way.** When an app goes fullscreen (a video, a game), Sill drops behind it and stops all its work until you leave.
- **Puts the taskbar back.** Explorer's taskbar is hidden while Sill runs and restored when it quits, even if Sill is killed or crashes.

Right-click anywhere on the bar that is not an app icon to quit.

## Cost

Measured on the development laptop (Windows 11 build 26200, 1920 x 1080 at 125%):

- About 13 MB of private memory, or 15 MB with the tray icons.
- Effectively no CPU while idle: under 0.05% of all cores.
- No GPU device in the process.
  Drawing uses the software renderer on purpose; the system compositor still does all blending and animation on the GPU.
  Holding a GPU device cost 64 MB of private memory instead of 11 MB.

## Build and run

You need Windows 11, the Rust stable MSVC toolchain (edition 2024), and the Visual Studio 2022 Build Tools with the C++ workload.

```powershell
cargo build --release
.\target\release\sill.exe
```

Useful flags:

| Flag | Effect |
| --- | --- |
| `--edge top` | Put the bar at the top instead |
| `--taskbar keep` | Leave Explorer's taskbar alone (`autohide` only auto-hides it) |
| `--no-tray` | Leave the tray icons to Explorer |
| `--renderer gpu` | Draw on the GPU, to compare |
| `--run-for SECONDS` | Quit by itself, for tests |
| `--headless` | Run everything with the window hidden and the taskbar untouched |
| `--log-views` | Log every widget's view when it changes |

If the taskbar ever stays hidden, `sill.exe --restore-taskbar` puts it back.
`scripts\measure.ps1` runs Sill for a few seconds and reports memory, CPU, GPU and the taskbar state before, during and after.

## How it works

Sill registers as an appbar, so Windows reserves its strip and maximised windows stop above it.
Explorer's taskbar is set to auto-hide and then hidden; Sill hides it again whenever Explorer shows it.
A second copy of `sill.exe` runs as a watchdog and restores the taskbar the moment the main process is gone.

Widgets never draw.
Each one returns a description of what to show; the bar lays those out (with `taffy`), paints them with Direct2D, and repaints only what changed.
Widgets wake on system events where Windows offers them (window changes, audio, power, network, the registry) and on timers only where it does not.

App icons are fetched by a short-lived helper copy of `sill.exe` into a disk cache, so the dock itself never loads the shell's icon machinery.

### The tray

Apps send their tray icons to the first window of class `Shell_TrayWnd` they find.
Sill creates a hidden window of that class in front of Explorer's, keeps a copy of every icon, and passes every message on to Explorer unchanged, so Explorer's own tray stays complete and takes over as soon as Sill quits.

```mermaid
flowchart TB
    keeper["Keeper thread"] -. "keeps it in front" .-> host
    apps["Apps<br/>Shell_NotifyIcon"] -- "icons" --> host["Sill tray host<br/>(Shell_TrayWnd)"]
    host -- "every message" --> explorer["Explorer's taskbar<br/>(hidden)"]
    host -- "copy of each icon" --> panel["^ panel"]
    panel -- "your clicks" --> apps
```

Two things make this harder than it sounds:

- While its taskbar auto-hides, Explorer moves it back in front of Sill's window about once a second, and apps would then talk to Explorer instead.
  A separate keeper thread follows Explorer's window events and puts Sill's window back in front within milliseconds.
- Appbar messages carry a block of shared memory made for whichever process owns the tray window, which is now Sill.
  Sill copies each block for Explorer and copies Explorer's answer back, so other apps asking where the taskbar is still get the right answer.

## Known limits

- Tested on one machine and one monitor only.
- Pinned Store apps appear only while running, and pinned apps follow the order they were pinned in, not the taskbar's own order.
- Windows offers no public way to read another app's jump list, so the app menu has no recent files.
- All tray icons go to the panel; Windows' choice of which icons to show on the taskbar is ignored.

## Next steps

1. Check the tray and the app menu with real clicks: open and close the panel, left- and right-click icons, and make sure each app's menu closes when you click elsewhere.
   Also check the Windows Security icon, which may not accept clicks.
2. Test an Explorer restart with the tray running: the taskbar, the reserved strip and every tray icon should come back.
3. Add a config file: which widgets show and in what order, the edge, and the taskbar mode.
4. Start with Windows (autostart).
5. Re-reserve the bar's strip only when its rect changes; Sill currently reserves it about 15 times in its first 6 seconds, once for every position notice from Windows.
6. Later: more pop-up panels built on the tray panel (the Wi-Fi network name, a calendar), and support for several monitors.
