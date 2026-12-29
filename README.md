<div align="center">

<img src="docs/icon.png" width="112" alt="Penline app icon">

# Penline

**See what is eating your Mac. In plain words.**

A tiny native macOS system monitor for Apple Silicon, written in Rust.<br>
CPU, memory, battery, charging watts and heavy apps, one click from your menu bar.

[**Download for Mac**](../../releases/latest) · [Looks](#pick-your-look) · [What it shows](#what-it-shows) · [Build it](#build-it) · [How the numbers work](#where-the-numbers-come-from)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/black.png">
  <img src="docs/white.png" width="820" alt="Penline window with CPU, memory and battery history above a list of running apps">
</picture>

### Watch it in 40 seconds

<a href="../../raw/main/docs/penline.mp4"><img src="docs/video.jpg" width="820" alt="Download the 40 second Penline video, with sound"></a>

<sub>Click to download the video. 3 MB, with sound.</sub>

</div>

## Your Mac, one click away

<img align="right" src="docs/summary.png" width="288" alt="Penline menu bar summary with CPU, memory, battery and charging power">

A small yellow icon lives in your menu bar. Click it for the short story: how busy the Mac is, whether memory is tight, how fast it charges, and how much of your Claude and Codex limits is used.

**Details** opens the full window. Close the window and the icon stays. **Quit Penline** closes everything. Hold Command and drag the icon to move it.

<br clear="right">

## What it shows

- **Plain answers first.** "Memory is tight", and which of your apps uses the most. No guessing from graphs.
- **CPU, memory and battery history** for the last five minutes.
- **Charging watts.** How much really goes into the battery, and what the charger is rated for.
- **Time until 5%**, or any level you pick.
- **Every app in one line.** Helper processes are counted with the app they belong to. Open an app to see each one.
- **What is that process?** Short explanations for many of the strange macOS names.
- **Claude and Codex limits.** The five-hour limit in the menu bar summary, and the weekly one in the full window, with the time each resets. Only shown if you use them. See [AI usage](#ai-usage).
- **CPU and battery temperature.** Green when cool, red when hot.
- **Search and sort** by CPU, memory or energy.
- **Three looks: Glass, White and Black.** Light mode, or a true black dark mode for OLED screens. Switch at the top right of the window. CPU is blue, memory is green, battery and energy are yellow. Red-orange always means "look here".

## Light on your Mac

- **Native.** Real Mac controls through AppKit. No Electron and no web view.
- **Nearly asleep when hidden:** 0.01 s of processor time in 4 minutes.
- **About 1.6% of one core** with the window open, plus about 0.9% for the macOS tools it reads from.
- **Private.** No account, no tracking. Penline itself goes online only when you click Update, and then only to GitHub. For AI usage it asks your own Claude Code and Codex tools, and those go online with your own login.
- **Safe.** It only reads. Apart from updating itself when you ask, the one exception is Quit: you pick an app and confirm, and Penline asks it to quit. It never force-quits, and does not offer Quit for parts of macOS.

These were measured on a MacBook Air M2 with 8 GB. See [Measured cost](#measured-cost) for how, and what is not measured yet.

## AI usage

Penline shows how much of your Claude and Codex limits you have used. It asks the tools that are already on your Mac:

- **Claude:** `claude -p /usage`, from [Claude Code](https://code.claude.com). It uses no tokens.
- **Codex:** the Codex tool inside the ChatGPT app, or the `codex` command. This covers Codex, not normal ChatGPT chats.

You see only your own numbers. Penline never reads your passwords or login keys, and sends the numbers nowhere. If a tool is missing or not signed in, its bar is not there.

It asks only while Penline is on screen, at most every 5 minutes, or when you click the small round arrow. One check takes a few seconds, and for that moment the tools use about 85 MB (Codex) and 160 MB (Claude), one after the other. Turn it off with **View > Show AI Usage**.

## Pick your look

| Glass | White | Black |
|---|---|---|
| ![Penline glass look](docs/glass.png) | ![Penline white light mode](docs/white.png) | ![Penline black OLED dark mode](docs/black.png) |

The pictures are drawn by the app itself with real readings. On a real screen, Glass also blurs whatever is behind the window.

## Download

You need a Mac with Apple Silicon (M1 or newer) and macOS 26 or newer. It was made and tested on a MacBook Air M2.

### Fastest: one line in Terminal

Open **Terminal** (press Command and Space, type `Terminal`, press Return). Paste this and press Return:

```bash
curl -fL https://github.com/haribnadim1/penline/releases/latest/download/Penline.zip -o /tmp/Penline.zip && ditto -x -k /tmp/Penline.zip /Applications && open /Applications/Penline.app
```

It downloads the newest Penline from this page, puts it in **Applications** and opens it. You do not need Claude, Codex or anything else installed. macOS does not show its "cannot check the app" question for apps installed this way, so use it only if you trust this page.

Already have Penline open? Quit it first, or click **Update** in its window instead.

### Or by hand

1. Download `Penline.zip` from [Releases](../../releases/latest), double-click it, and drag `Penline.app` to **Applications**.
2. Open Penline. macOS says it cannot check the app. Click **Done**.
3. Go to **System Settings > Privacy & Security**, scroll down, and click **Open Anyway**.

That is it, and you only do it once. macOS asks because the app is not signed with a paid Apple developer account. Penline needs no other permission to run. If macOS ever blocks an update, Penline shows a button that opens the right Settings page.

**Updating:** click **Update** at the top of the window. Penline looks on GitHub, asks you, checks the download against the checksum GitHub lists, swaps itself and opens again. It never checks on its own. Version 1.0.0 has no Update button, so download once more from there.

If you would rather not trust a download, build it yourself from the code here.

## Build it

You need Apple's Command Line Tools (`xcode-select --install`) and [Rust](https://rustup.rs). Then run this in the project folder:

    scripts/bundle.sh

The app appears in `dist/Penline.app`. Downloaded Rust packages stay in `.toolchain` inside this folder.

The script is made to be easy on a Mac with little memory. It builds with one job at low priority (`nice -n 15 cargo build --release -j 1`). It starts only when at least 25% of memory is free. If less is free, it checks again every 30 seconds and gives up after 10 minutes.

To run cargo yourself, go to this folder first and load its settings:

    cd path/to/penline
    . ./env.sh
    memory_pressure -Q        # wait if this shows under 25% free
    nice -n 15 cargo test --release -j 1

From another folder, set `MAC_MONITOR_ROOT` to the full path of this folder before loading `env.sh`.

The icon is ready in `packaging/AppIcon.icns`. Run `scripts/make-icon.sh` only if you change the drawing.

## Check the numbers

    target/release/mac-monitor --dump 10     # the app's own numbers as text
    scripts/crosscheck.sh                    # next to ps, top, vm_stat, sysctl and pmset

Both only read. The second takes about 15 to 30 seconds.

## Where the numbers come from

| Number | Source | Kind |
|---|---|---|
| Processor, whole Mac | macOS counters, 0 to 100% over all cores | measured |
| Processor, your apps | macOS counters for each process, 100% = one core | measured |
| Processor, macOS and other users | `ps`, about every 10 seconds; `kernel_task` from `top`, about once a minute | measured, a little late |
| Memory, your apps | physical footprint, the same idea as "Memory" in Activity Monitor | measured |
| Memory, macOS and other users | `top`, about every 60 seconds | measured, a little late |
| Memory used, swap, pressure | macOS counters | measured |
| Processor energy of an app | the energy counter macOS keeps for each process | reported by macOS |
| Battery power | the battery's own sensors, volts times amps | measured, new about once a minute |
| Charging power | the battery's own sensors: what goes into the battery | measured, new about once a minute |
| Charger rating, such as 30 W | what the charger tells the Mac it can deliver, not what it gives now | reported by the charger |
| Power from the charger | macOS power telemetry: runs the Mac and charges the battery, so it is higher than the charging power | reported by macOS |
| Power of the whole Mac | macOS power telemetry, if the Mac reports it | reported by macOS |
| Time to empty or full | macOS | estimate |
| Time until your chosen percent | Penline, from recent battery use | estimate |

If macOS does not give a number, Penline says so. It does not guess.

## Known limits

- `kernel_task` shows no processor use for the first minute, and none at all once it has used 100 hours of processor time since the Mac started, because `top` then gives whole hours only.
- An app's energy covers the processor only. The screen, graphics, Wi-Fi and Bluetooth are not included, so the apps do not add up to the battery power.
- macOS does not give energy for processes of other users, including most of macOS itself.
- Time estimates change when you do something else. They need a little while on battery before they appear.
- The sentence at the top names the app that uses the most. That does not prove the app is the cause of a problem.
- Some swap in use is normal, so swap alone is not shown as a warning.
- Per-app history is not kept. An app is named for heavy processor use only if the whole Mac was also busy for the last half minute.
- One small part, matching helpers to their app, uses a macOS function Apple does not document. If it disappears, some helpers may be listed on their own.

## Measured cost

Measured on 27 December 2026 on a MacBook Air M2 with 8 GB, macOS 26.5.1, on battery, about 500 processes running. Processor numbers are the change in `ps -o time`; 100% = one core.

| | Window visible | Window covered or on another desktop |
|---|---|---|
| Penline itself | 1.6% of one core (2.80 s in 180 s) | under 0.01% (0.01 s in 4 minutes) |
| `ps` and `top`, which Penline starts | about 0.9% of one core, estimated | not started |

- The second row is worked out, not measured in the running app: one `ps` run took 0.026 s and one `top` run 0.41 s of processor time, about 18 and 3 runs in 3 minutes.
- Memory footprint: 36 to 37 MB in one run, 43 to 75 MB in another, with a peak of 77 MB.
- No sign of a leak: 281 mach ports at the start and 282 after 4 minutes in one run, 327 and 328 over 14 minutes in the other. Threads moved between 6 and 10. No leftover child processes.

Charging was checked with a 30 W charger: the rating matched `pmset -g ac`, and power from the charger equalled what the Mac used plus what went into the battery.

Not verified:

- The cost table is from the build just before the menu bar icon, glass and colors were added.
- Quit on another app, and VoiceOver.
- The energy Penline itself uses, and runs longer than 15 minutes.

## For design reviews

Penline can draw its own window into a PNG and exit. The window does not appear on screen and no settings are saved. The options are listed in `src/ui/capture.rs`.

    MAC_MONITOR_SNAPSHOT=/tmp/penline.png MAC_MONITOR_LOOK=black dist/Penline.app/Contents/MacOS/Penline
