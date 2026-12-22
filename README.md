**English** | [Türkçe](README.tr.md)

# ATK Hub Linux

An unofficial, open-source Linux control panel for the VXE Dragonfly R1 SE+ mouse, written in Rust with [Slint](https://slint.dev).
It reads the mouse over `hidraw`, changes settings only when you explicitly allow it, and checks every write by reading it back.

> [!IMPORTANT]
> **Verified hardware: VXE R1 SE+ (2.4 GHz dongle `373B:1085` & wired `3554:f58f`)**
>
> Other ATK / VXE models are **not verified yet**, and the panel does not select them or send them commands by itself. You can help add support safely:
> open **+ Add Device**, press **Copy Report** (*Rapor Kopyala*), and paste the result into a
> [device-report issue](https://github.com/egehansimarikk/atk-hub-linux/issues/new?template=device-report.yml).
> The report is built from system information only. Nothing is sent to the mouse.

This project is not affiliated with or endorsed by ATK or VXE.

![Home page with the connected mouse, its connection type and battery level](docs/screenshots/home.png)
*Home: the connected mouse, its connection type and battery level.*

The screenshots show the Turkish interface. English is built in.

## Contents

- [Features](#features)
- [Safety model](#safety-model)
- [Screenshots](#screenshots)
- [Build](#build)
- [Install](#install)
- [Permissions (udev)](#permissions-udev)
- [Usage](#usage)
- [Automatic profile switching](#automatic-profile-switching)
- [Configuration](#configuration)
- [Troubleshooting](#troubleshooting)
- [Reporting a device](#reporting-a-device)
- [Project layout](#project-layout)

## Features

**Mouse settings**
- DPI stages (values, count, active stage, LED colour) and the DPI light effect
- Polling rate up to 1000 Hz, lift-off distance, debounce, sleep timer, Motion Sync, Angle Snapping, Ripple Control and sensor mode
- Button remapping to the five mouse buttons, DPI cycle / + / −, or disabled. The only Left Click button is protected: it cannot be
  changed until another button is mapped to Left Click.
- Onboard profiles: switch, name, copy, and export to or import from a file
- Macro slots: read and edit. Macro writing is **experimental**, see [what has been tested](#what-has-been-tested-on-hardware).
- Keyboard-shortcut bindings are shown, but the panel cannot create them. Their encoding is unconfirmed.

**Wired and wireless detection**
- The panel recognises the dongle and the USB cable and shows the connection with a monochrome icon.
- If both are plugged in, the cable is used and the dongle is not opened.
- Plugging and unplugging is detected through the kernel's netlink `uevent` messages, without polling.

**Testing Center** (*Test Merkezi*)
- Button, scroll and unintended double-click detector, with an adjustable threshold (20–200 ms, default 80 ms)
- CPS tester: free run, or timed for 1, 5 or 10 seconds
- Host-observed polling rate, calculated from `evdev` timestamps. This is what the computer receives, not the configured value.
  A mouse reports only while it moves, so slow movement reads lower.
- It reads `evdev` only, while the page is open, and sends nothing to the mouse.

**Glass OSD**
- Small cards for low battery, DPI changes, profile switches and automatic switches
- Drawn by the app on a Wayland `wlr-layer-shell` surface at the bottom right. Clicks pass through and it never takes focus.
- Where layer-shell is missing (GNOME, X11), cards go to `org.freedesktop.Notifications` instead.

**Appearance** (*Görünüm*)
- Wallpaper background with frosted-glass cards. The default, `04_night_windowsill_left.jpg`, is compiled into the app.
- You can choose your own PNG, JPEG or WebP image. The wallpaper is visible in the dark theme only.

**Desktop integration**
- Turkish and English interface. It follows the system language, or you can choose one.
- Tray icon, optional start at login, and an update check that runs only when you ask for it or enable it at startup
- `atk-hub-daemon` switches the onboard profile while a chosen game or program is running.

## Safety model

**The panel does not change your mouse by default.** Without `--enable-writes`, changes are a dry run: the commands are checked and
logged, but not sent.

| Mode | How to start it | What happens to a change |
|---|---|---|
| Read-only (default) | `atk-hub-linux` | Checked and logged, never sent |
| Live write | `atk-hub-linux --enable-writes` | Sent, then read back and compared byte for byte |
| Demo | `atk-hub-linux --demo` | Simulated device, no hardware needed |

A live write works like this:
1. The mouse must be online, and the current value is read again first.
2. If the mouse already has the requested value, nothing is sent.
3. Only allowlisted memory blocks and validated values can be written.
4. The result is read back. The panel shows what the mouse reports, not what was requested.

HID traffic is kept low, because the dongle uses the same `hidraw` node for commands and mouse movement:
- **Spacing:** commands start at least 25 ms apart.
- **Per-transaction close:** the device is opened for one transaction and closed again. No handle stays open while idle.
- **Zero background polling:** the panel reads the mouse at startup, after a hotplug event, when you press Refresh or open a macro slot, and around a write.
  The battery level and other values are therefore as old as the last read, whose time is shown.

### What has been tested on hardware

Recorded live-write tests on the R1 SE+ cover these settings:

| Setting | Dongle | Cable |
|---|---|---|
| Active DPI stage | ✅ | ✅ |
| Profile switch (profiles 1 and 2) | ✅ | not recorded |

Other settings use the same checked write and read-back path, but have no recorded hardware test of their own. Macro writing has not
been verified on hardware, and an interrupted macro write can leave its slot empty. It is also not confirmed that written values
survive a power cycle, or that profiles 3 and 4 exist.

Read [WRITE_TEST_PLAN.md](WRITE_TEST_PLAN.md) before your first live write. Protocol details and open questions are in
[PROTOCOL.md](PROTOCOL.md).

## Screenshots

The red *Canlı Yazma* ("Live Writes") label means the panel was started with `--enable-writes`.

![Overview page with firmware, battery, active profile, DPI and polling rate](docs/screenshots/overview.png)
*Overview: firmware, battery, active profile, DPI and polling rate, with the time of the last read.*

![Parameters page with sensor, timing, light effect and polling rate settings](docs/screenshots/parameters.png)
*Parameters: sensor corrections, sleep timer, lift-off distance, debounce, light effect and polling rate.*

![Testing Center with button counters, CPS test and polling rate graph](docs/screenshots/testing.png)
*Testing Center: button counters, double-click detection, CPS and host-observed polling rate.*

![Appearance page with the wallpaper gallery and language setting](docs/screenshots/appearance.png)
*Appearance: wallpaper, gallery, start at login and language. Only the default wallpaper is bundled; the others shown are the user's own images.*

## Build

You need:
- Linux
- Rust 1.95 or newer, for example from [rustup](https://rustup.rs)
- A C toolchain, `pkg-config` and the Fontconfig development files

On Debian and Ubuntu:

```bash
sudo apt install build-essential pkg-config libfontconfig-dev
```

Get the source:

```bash
git clone https://github.com/egehansimarikk/atk-hub-linux.git
```

```bash
cd atk-hub-linux
```

Build it:

```bash
cargo build --release
```

Optionally run the tests. They do not need a mouse:

```bash
cargo test --workspace
```

The programs are placed in `target/release/`: `atk-hub-linux` (panel), `atk-hub-daemon` (profile switcher) and `atk-hub-probe`
(command-line diagnostics).

## Install

These commands install the panel for your user only:

```bash
install -Dm755 target/release/atk-hub-linux ~/.local/bin/atk-hub-linux
```

```bash
install -Dm644 ui/assets/atk-hub-linux.svg ~/.local/share/icons/hicolor/scalable/apps/atk-hub-linux.svg
```

```bash
install -Dm644 ui/assets/atk-hub-linux.desktop ~/.local/share/applications/atk-hub-linux.desktop
```

The menu entry starts the panel in read-only mode. Set up the permissions below before the first start.

To uninstall, delete these three files. Settings are in `~/.config/atk-hub-linux/`.

## Permissions (udev)

### Reading and configuring the mouse

The panel needs access to the mouse's `/dev/hidraw*` node. Create one rules file for the dongle (`373B:1085`) and the cable (`3554:f58f`):

```bash
sudo tee /etc/udev/rules.d/70-atk-hub-linux.rules >/dev/null <<'RULES'
KERNEL=="hidraw*", ATTRS{idVendor}=="373b", ATTRS{idProduct}=="1085", MODE="0660", TAG+="uaccess"
KERNEL=="hidraw*", ATTRS{idVendor}=="3554", ATTRS{idProduct}=="f58f", MODE="0660", TAG+="uaccess"
RULES
```

Load the rules, then unplug the dongle or cable and plug it in again:

```bash
sudo udevadm control --reload-rules && sudo udevadm trigger
```

### Testing Center

The Testing Center also needs to read the mouse's `/dev/input/event*` node. The rest of the app works without this. Choose **one** option.

**Option A: only this mouse (recommended).** Add a second rules file, reload the rules with the command above, and plug the device in again:

```bash
sudo tee /etc/udev/rules.d/70-atk-hub-linux-input.rules >/dev/null <<'RULES'
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{idVendor}=="373b", ATTRS{idProduct}=="1085", TAG+="uaccess"
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{idVendor}=="3554", ATTRS{idProduct}=="f58f", TAG+="uaccess"
RULES
```

**Option B: the `input` group.** This is simpler, but it lets every program you run read **all** input devices, including your keyboard.
Log out and back in afterwards:

```bash
sudo usermod -aG input $USER
```

## Usage

Start in read-only mode:

```bash
atk-hub-linux
```

Start with live writes:

```bash
atk-hub-linux --enable-writes
```

| Option | Effect |
|---|---|
| `--enable-writes` | Allow real writes to the mouse |
| `--demo` | Use a simulated device |
| `--test-osd` | Show sample OSD cards and exit, without opening a window or the mouse |
| `--tray`, `--minimized` | Start hidden in the tray |
| `--no-tray` | Do not create a tray icon |
| `--device /dev/hidrawN` | Use a specific `hidraw` node. This skips the supported-device check, so never point it at an unverified device. |
| `--page N` | Start on a page, 0 to 8. `--help` lists them. |

Close the panel before restarting it with different options.

The OSD appears only after a read or write by the panel or daemon. If you change DPI with the button on the mouse, the card appears at
the next read.

### Profile files

The *Profile files and copying* card on the *Profiles* page exports the active profile to a TOML file. Importing first shows a preview of every change, then writes
only the blocks that differ. Files that would leave the mouse without a Left Click button are rejected. A profile with a keyboard
shortcut or macro on a button cannot be exported.

## Automatic profile switching

`atk-hub-daemon` checks your running processes every 1.5 seconds. When a program you have bound starts, it switches the onboard profile;
when the last one exits, it returns to the default profile. It contacts the mouse only when a switch may be needed.

Add bindings on the panel's *Profiles* page. The daemon has its **own** write setting, which is also off by default. To let it switch
profiles, edit `~/.config/atk-hub-linux/config.toml`:

```toml
[[bindings]]
exe = "cs2"
profile = 1            # counted from 0, so this is Profile 2

[daemon]
default_profile = 0    # Profile 1
enable_writes = true   # false (default) = log only
```

Try it once without writing:

```bash
./target/release/atk-hub-daemon --dry-run --once
```

Install it as a user service:

```bash
install -Dm755 target/release/atk-hub-daemon ~/.local/bin/atk-hub-daemon
```

```bash
install -Dm644 daemon/atk-hub-daemon.service ~/.config/systemd/user/atk-hub-daemon.service
```

```bash
systemctl --user daemon-reload && systemctl --user enable --now atk-hub-daemon
```

Follow its log:

```bash
journalctl --user -u atk-hub-daemon -f
```

Stop and disable it:

```bash
systemctl --user disable --now atk-hub-daemon
```

## Configuration

Settings are stored in `~/.config/atk-hub-linux/config.toml`, or under `$XDG_CONFIG_HOME` if it is set. The panel manages most of them.

| Key in `[ui]` | Default | Meaning |
|---|---|---|
| `language` | `"system"` | `"system"`, `"tr"` or `"en"` |
| `osd` | `true` | OSD cards from the panel and the daemon |
| `osd_low_battery` | `20` | Low-battery warning level in percent, 1 to 50 |
| `background` | `"builtin"` | `"builtin"` or `"custom"` |
| `background_path` | empty | Image used with `"custom"` |
| `tray` | `true` | Show a tray icon |
| `close_to_tray` | `false` | Keep running in the tray when the window is closed |
| `update_check` | `false` | Check GitHub Releases once at startup |

## Troubleshooting

**"Permission required" appears.** Install the [udev rules](#permissions-udev) and plug the device in again. To check access, look for a `+`
after the permissions of the mouse's node:

```bash
ls -l /dev/hidraw*
```

**The mouse is not found.** Check that `373b:1085` or `3554:f58f` is listed. If your ID is different, the device is not supported yet;
please [report it](#reporting-a-device).

```bash
lsusb
```

**The mouse is asleep or offline.** Move or click it, then press Refresh.

**Changes are not saved to the mouse.** Read-only mode is active. Close the panel, including its tray icon, and start it with `--enable-writes`.

**The battery level looks old.** Values are not updated in the background. Press Refresh.

**The Testing Center has no permission.** It needs the separate [`evdev` permission](#testing-center). After joining the `input` group you
must log out and back in.

**The measured polling rate is too low.** Move the mouse quickly in continuous circles. Slow movement produces fewer reports.

**The OSD does not appear.** Run the preview below, and check that `osd` is on. On GNOME and X11, cards appear as normal desktop notifications.

```bash
atk-hub-linux --test-osd
```

**The window shows a generic icon.** Install the icon and desktop file from [Install](#install). Wayland desktops use them to find the icon.

**The daemon does not switch profiles.** Check that `enable_writes = true` is under `[daemon]`, then read its log.

## Reporting a device

1. Connect the mouse and open **+ Add Device** (*+ Cihaz Ekle*).
2. Press **Copy Report** (*Rapor Kopyala*).
3. Open a [device-report issue](https://github.com/egehansimarikk/atk-hub-linux/issues/new?template=device-report.yml), paste the report,
   and describe what worked and what failed.

The report contains VID:PID, device name, `hidraw` interfaces, connection type, kernel, distribution, app version and the last error.
Your user name and home folder path are removed. Unverified devices stay read-only, so please do not try to force writes on them.

## Project layout

| Path | Contents |
|---|---|
| `core/` | `hidraw` access, protocol, validation and write checks |
| `ui/` | `atk-hub-linux`, the Slint panel |
| `daemon/` | `atk-hub-daemon`, automatic profile switching |
| `osd/` | OSD shared by the panel and the daemon |
| `config/` | Shared `config.toml` format |
| `probe/` | `atk-hub-probe`, command-line diagnostics |

Protocol findings come from static analysis of ATK HUB 3.2.37 and from tests on a real R1 SE+. Anything not confirmed is marked
**UNCONFIRMED**. See [PROTOCOL.md](PROTOCOL.md) and [AUDIT_2_31.md](AUDIT_2_31.md).

## License

ATK Hub Linux is free software, licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`).
See [LICENSE](LICENSE) for the full text.

> Note: The GPL-3.0-or-later license applies only to the source code of this repository. Product images (`ui/assets/mouse-*.png`) and ATK/VXE brand names belong to their respective rights holders.
