# Lumen

One small Windows 11 app that replaces several tools:

| Lumen module | Replaces | What it does |
|---|---|---|
| **Clock** | Rainmeter | Draws your Rainmeter skin natively (about 10 MB of RAM, near-zero CPU) with size, opacity, colour, 12/24-hour and drag-to-move. |
| **Launcher** (Alt+Space) | PowerToys Run | Apps, files, folders, calculator, units, time, values, window switcher, shell, system commands, settings pages, services, registry and web search, with a preview pane for the selected result. New apps show up without a restart. |
| **Clear taskbar** | TranslucentTB | Transparent, tinted or blurred taskbar per situation (desktop, maximized window, Start, Task View), with a restore button and a fail-safe. |
| **Island** | Dynamic-island style widgets | A floating panel with system, shelf and launch tabs, clipboard cards (you pick how many show at once) with pin, delete and search, a volume/brightness HUD, a Sound tab (dropdowns for the output and input device, per-app mixer with any colour you pick per slider, microphone volume and mute, brightness) and a Media tab. Global shortcuts can mute the microphone (Ctrl+Alt+M by default) or change its volume. The Media tab works with any player that has a Windows media session (Spotify, YouTube Music in a browser, VLC and others): title, controls, seek bar, and the album cover with a matching colour tint. When a player publishes no cover, it is looked up online by artist and title (only that text is sent). |
| **MacNotif** | Notification banners | macOS-style notification stack with real backdrop blur, app and avatar pictures, and native sounds kept. |
| **Dock** (off by default) | The taskbar's app icons | macOS-style Dock with magnification, genie minimize, window previews on hover, a downloads stack, a tray button and smart hide. It hides the Windows taskbar while on and brings it back when off, on quit, or if Lumen crashes. Includes a Launchpad: every installed app in a full-screen grid with search, A to Z order and folders, switched on or off with the other built-in Dock icons. |
| **Top bar** (off by default) | — | macOS-style menu bar with a system menu, the front app's menus, status items and glass that follows what is behind it. |
| **Hot corners** (off by default) | — | Rest the mouse in a screen corner to open Task View, the desktop, Launchpad, the launcher, lock the screen, run an app or press a shortcut, optionally only while a key is held. |
| **Window blur** | — | Solid, clear, blurred or acrylic backgrounds for the taskbar, Start menu, search and notification centre. |

Everything is configurable from a Windows 11 style settings window (a sidebar for the pages, tabs inside each page, Mica backdrop, theme colours including Ultra black, live sliders).

## Install

Download **LumenSetup.exe** from the [latest release](https://github.com/hasthij/Lumen/releases/latest) and run it. It installs for your account only (no administrator rights).
The files aren't code-signed yet, so SmartScreen may warn: choose *More info*, then *Run anyway*.

If the taskbar ever looks wrong: `lumen.exe --restore --restart-explorer`. To undo everything Lumen changed: uninstall from *Apps and features*, or run `lumen.exe --uninstall`.

## Build

Requires Rust (stable, MSVC) and the Windows 10/11 SDK.

```powershell
cargo build --release -p lumen -p lumen-tap
cargo build --release -p lumen-setup      # embeds the two files above
powershell -File scripts\package.ps1       # builds dist\LumenSetup.exe and the portable zip
```

Crates:

- `crates/lumen`: the app (clock, launcher, island, notifications, settings, taskbar controller)
- `crates/lumen-tap`: a small DLL loaded into Explorer that changes the taskbar's XAML fill (the technique TranslucentTB uses)
- `crates/lumen-setup`: the self-contained installer and uninstaller

Useful switches: `--settings`, `--launcher`, `--restore`, `--uninstall`. The `dev-logs` cargo feature writes logs to a repo folder.

## Programs run as administrator

Windows does not let Lumen minimize or close them itself, so closing one asks for administrator each time. To avoid that, build from source and run `scripts\install-reach.ps1` once. It installs a small helper (`lumen-reach.exe`) under Program Files, signs it with a certificate made and trusted on your PC only, and deletes the private key. Any program running as you can then ask the helper to minimize or close administrator windows. Force Quit still asks. Remove it with `-Uninstall`.

## License

Apache-2.0. See [LICENSE](LICENSE).
