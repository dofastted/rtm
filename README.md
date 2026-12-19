# Rust Task Manager

A fast, native replacement for the Windows Task Manager, with a live CPU / memory / GPU / disk
meter next to the clock. One executable, written in Rust.

![Processes page](docs/screenshots/processes-dark.png)

| Meter by the clock | Performance |
|---|---|
| ![Tray meter](docs/screenshots/tray.png) | ![Performance page](docs/screenshots/performance-light.png) |

| Settings | 简体中文 | 日本語 |
|---|---|---|
| ![Settings](docs/screenshots/settings-dark.png) | ![Performance page in Chinese](docs/screenshots/performance-zh.png) | ![Processes page in Japanese](docs/screenshots/processes-ja.png) |

## Why

Windows Task Manager does its heavy lifting when you open it, which is exactly when the PC is
already struggling. Rust Task Manager keeps the process list warm on a background thread, so
opening it (or pressing Ctrl+Shift+Esc once it is installed) has nothing left to load.

- **Opens instantly.** It can stay running behind its tray icon; the window is simply shown again.
- **Costs little.** One system call reads every process. Details are looked up once and cached.
  Nothing is drawn while the window is hidden. Settings shows what each refresh actually cost.
- **Explains itself.** Hover a name to see what a program is and where it lives. Ending a Windows
  system process asks first, in plain words.
- **Reversible.** Installing, taking over Ctrl+Shift+Esc and starting with Windows can each be
  undone from Settings; uninstalling restores everything.
- **Speaks your language.** English, 简体中文 and 日本語, following Windows or chosen in Settings.

## Project status

Version 0.3 is an early release. It was developed and exercised under Wine on Linux; real Windows
testing is just beginning, so expect rough edges and please report them.

Not yet confirmed on real hardware: GPU counters, per-process network use, disk activity counters,
memory composition, efficiency mode, the "Suspended" status, the UAC prompts, the Ctrl+Shift+Esc
hand-over, high-DPI scaling, and actual idle CPU / memory use. See [CONTRIBUTING.md](CONTRIBUTING.md)
for what to include in a report.

## Install

1. Download `rtm.exe` from the Releases page (or build it, see below).
2. Run it. It works as a portable program straight away.
3. To make it your Task Manager: click **Use as my Task Manager** on the welcome card or at the
   top of Settings, or run `rtm.exe --install`. Windows asks for permission, and **Undo** in
   Settings gives Ctrl+Shift+Esc back at any time.

Installing copies the program to `C:\Program Files\Rust Task Manager`, adds a Start menu shortcut
and an entry under Windows' *Installed apps*, and tells Windows to start it instead of Task
Manager. Uninstall from *Installed apps*, from Settings, or with `rtm.exe --uninstall`.

### If Windows says it is dangerous

The program is not code-signed yet, and Windows warns about every unsigned program it has not
seen before. On the blue **Windows protected your PC** box choose **More info → Run anyway**, or
right-click `rtm.exe` → Properties → **Unblock**. Each release has a `SHA256SUMS.txt` to check
your download against. What every warning means, what the program does and does not do, and how
releases get signed: [docs/windows-security-warnings.md](docs/windows-security-warnings.md).

### How replacing Task Manager works

Setup sets the `Debugger` value under
`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe`,
the documented hook that Sysinternals Process Explorer also uses. `taskmgr.exe` is not modified or
removed. To undo it by hand, from an administrator prompt:

```
reg delete "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe" /v Debugger /f
```

## Languages

English, Simplified Chinese (简体中文) and Japanese (日本語). The program follows the Windows
display language; Settings → Language overrides it, and the change applies at once. Wording
follows Windows' own Task Manager in each language.

All text lives in one table, [`src/i18n_table.rs`](src/i18n_table.rs): one line per string, one
column per language. A test fails if any text used in the code has no translation, so a
translation cannot silently fall behind. Corrections from native speakers are very welcome, and
[CONTRIBUTING.md](CONTRIBUTING.md) explains how to add a language.

## The meter by the clock

A small icon in the notification area shows CPU, memory, GPU and disk as four bars (or, if you
prefer, one history graph per resource). Hover it for the numbers, click it to open or hide the
window, right-click for the menu.

- Windows 11 tucks new icons away: open the **^** overflow at the end of the taskbar and drag the
  meter onto the taskbar, or switch it on under *Settings > Personalization > Taskbar > Other
  system tray icons*.
- Closing the window keeps the meter running. **Exit** in the meter's menu, or Ctrl+Q, quits.
- **Start with Windows** (welcome card, Settings, or the meter's menu) starts it hidden.

## What is in it

| Page | What you can do |
|---|---|
| Processes | Apps, background and Windows processes grouped per app, heat-shaded CPU / memory / disk / network / GPU. End task, efficiency mode, switch to, memory dump, open file location, properties, search online. |
| Performance | CPU (overall or per logical processor, optional kernel times), memory with composition, every disk, network adapter and GPU. Hover a graph for the value at that moment. |
| App history | CPU time, network and disk use per app, recorded while the program runs. |
| Startup apps | Run keys and Startup folders; enable / disable (the same switch Windows uses); last BIOS time. |
| Users | Sessions and their processes; disconnect, sign off, send a message. |
| Details | One row per process, 28 selectable columns; end task or process tree, priority, affinity, suspend / resume, memory dump, go to services, copy. |
| Services | Start, stop, restart; open the Services console; go to the hosting process. |

Plus: Run new task (optionally as administrator), filter box, update speed, light / dark theme,
always on top.

It starts without a UAC prompt. **Restart as administrator** unlocks per-process network use,
the memory composition bar, protected processes and service control.

### Keyboard

| Keys | |
|---|---|
| Ctrl+1 … Ctrl+7 | Open a page |
| Ctrl+F / Esc | Filter the list / clear the filter |
| Delete | End the selected task |
| Ctrl+N | Run new task |
| F5 | Refresh now |
| F1 | Show the shortcuts |
| Ctrl+Q | Quit completely |

### Command line

```
rtm.exe                    start normally
rtm.exe --tray             start hidden behind the meter
rtm.exe --page=details     open on a page (processes, performance, apphistory, startupapps,
                           users, details, services, settings)
rtm.exe --theme=dark       light | dark, for this run
rtm.exe --install          set up for all users and replace Task Manager
                           (--keep-taskmgr: do not replace it, --quiet: no messages)
rtm.exe --uninstall        remove it again (--purge: also delete settings and history)
rtm.exe --taskmgr=use      only make Ctrl+Shift+Esc open this rtm.exe (=restore: give it back)
rtm.exe --dump             print one sample of everything as text, with timings
```

Settings and history live in `%APPDATA%\RustTaskManager\`.

## Differences from Windows Task Manager

- App history is recorded by this program; Windows' own usage database is not read.
- Startup impact is not measured; Store-app startup tasks are not listed.
- No Wi-Fi signal strength, GPU temperature, "Analyze wait chain" or UAC virtualization.
- One processor group (up to 64 logical processors).
- Per-process network use needs administrator rights.
- Extra: suspend / resume, startup type of services, the tray meter, the cost read-out.

## How it stays light

- **Process list:** one `NtQuerySystemInformation` call per refresh into a reused buffer; no
  handle is opened for a process that is already known.
- **Details** (path, description, owner, architecture, command line) are resolved once per
  process in slices of a few milliseconds, never all at once.
- **Slow counters** (GPU engines, CPU clock speed) run on their own thread.
- **Hidden means idle:** no frames, no window enumeration, no service or user lists; the working
  set is handed back to Windows. Only the cheap counters and the meter keep going.
- **Views** are rebuilt when a new sample arrives, not per frame, and only visible rows are laid out.
- **Fonts** for Chinese / Japanese / Korean are loaded only when such text appears.
- Every refresh is timed per source: see *Settings > Efficiency* or `rtm --dump`.

## Building

Rust stable on Windows 10 or 11:

```
cargo build --release
cargo test
```

The result is `target\release\rtm.exe`. Embedding the icon needs a resource compiler (`rc.exe`
from the Windows SDK, or `windres` with the GNU toolchain); without one the build still succeeds.

From Linux: `rustup target add x86_64-pc-windows-gnu`, install `mingw-w64`, then
`cargo build --release --target x86_64-pc-windows-gnu`.

### Source layout

```
src/main.rs        entry point, command line, --dump
src/collector.rs   sampler thread: budgets, demand, snapshot publishing
src/slow.rs        thread for slow counters
src/tray.rs        the meter in the notification area
src/install.rs     --install / --uninstall
src/i18n.rs        language selection, tr() / trf()
src/i18n_table.rs  every interface string in every language
src/model.rs       plain data shared between sampler and window
src/settings.rs    settings file
src/sys/           everything that calls Windows
src/app.rs         window shell, navigation, dialogs, executing actions
src/ui/            one file per page, plus theme and drawing helpers
```
感谢Linux.do的经验
## License

MIT, see [LICENSE](LICENSE).
