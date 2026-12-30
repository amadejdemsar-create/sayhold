# Sayhold

Hold a key, speak and let go. Your words land in the text field you are in, on a Mac, Windows or Linux.

It sits in the menu bar or tray and does nothing else. Speech is recognised on your own computer by a free model you choose, or by Soniox if you add a key.

<img src="window.png" width="540" alt="The first window: choose a speech model, give permissions, try it">

| System | Status |
| --- | --- |
| macOS 13+, Apple silicon | I use its private predecessor daily. This version passed its tests on an M1 Max. |
| Intel Mac | Builds. Nobody has run it yet. |
| Windows 10/11 x64 | **Experimental.** Nobody has used it on a real Windows computer yet. |
| Linux with X11 | **Experimental.** Nobody has used it on a real Linux desktop yet. |
| Linux with Wayland | **Experimental**, with [limits](#wayland). Needs GNOME 48 or newer. KDE Plasma 6 may work but was not tried. On Sway and others, dictation starts only from the menu. |

[What was tried and what was not](#what-was-tried) says it in detail.

[Handy](https://github.com/cjpais/Handy) does the same job, is more mature, comes ready to install and offers more speech models. Sayhold can also use Soniox. It [goes back to the app you started in](#where-your-words-go) (not on Wayland) and tells you when a paste did not arrive.

## Install

Sayhold is available as source only. Install [Rust](https://rustup.rs) first.

### Mac

You need the Xcode command line tools.

```sh
git clone https://github.com/amadejdemsar-create/sayhold
cd sayhold
./install.sh
```

Open `~/Applications/Sayhold.app`. Its window asks for the Microphone, to hear you, and for Accessibility, to notice the held key and press Cmd+V.

Without a signing identity, macOS asks again after each update. If you have one, install with `SIGN="Apple Development" ./install.sh`.

To use Fn, go to System Settings > Keyboard and set “Press Globe key to” to “Do Nothing”.

### Windows

Install the C++ build tools that rustup offers. In PowerShell, run:

```powershell
git clone https://github.com/amadejdemsar-create/sayhold
cd sayhold
cargo build --release
.\target\release\Sayhold.exe
```

### Linux

You need a C compiler. Sayhold also uses `libpulse-simple`, `pactl` and `fc-match`, which most desktops already have. On Debian and Ubuntu:

```sh
sudo apt install build-essential libpulse0 pulseaudio-utils fontconfig wl-clipboard
git clone https://github.com/amadejdemsar-create/sayhold
cd sayhold
./install.sh
```

Start Sayhold from the menu of your desktop. GNOME shows tray symbols only with the [AppIndicator extension](https://extensions.gnome.org/extension/615/appindicator-support/), which Ubuntu includes. Without it, start Sayhold a second time to open its window.

#### Wayland

On Wayland your desktop decides what an app may do. Sayhold needs its GlobalShortcuts, RemoteDesktop and Clipboard portals.

- Your desktop asks which keys Sayhold may use, and suggests Super+Z for dictation. A modifier key alone, such as Ctrl+Super, is not possible. Without the first portal there is no key to hold.
- It then asks to share control. Turn on **Allow Remote Interaction**, otherwise Sayhold only copies the text and you press Ctrl+V. GNOME shows an orange sign while an app has this permission.
- An app cannot see which window you are in. The text goes to the window in front when it is ready, even if you started in another one.
- Escape cannot cancel a dictation.

An X11 session has none of these limits.

## The first start

A window opens and takes you through three steps: choose how speech is recognised, give the permissions your system asks for, try it. **Settings…** in the menu opens it again. On Linux it opens in your browser, on Windows in a window of Edge. Only your own computer can reach the page.

**On your computer.** Free, works offline, and your audio stays with you. Say which languages you speak, and the window marks the model that fits and shows how many words each one gets right. Click to download it. The checksum is verified.

| Model | Download | Languages | Words right in English, German, Slovenian |
| --- | --- | --- | --- |
| Parakeet Ultra | 740 MB | 25 European | 96%, 95%, 81% |
| Canary 1B v2 | 1.1 GB | 25 European, one at a time | 96%, 96%, 87% |
| Whisper large-v3-turbo | 886 MB | almost every | 96%, 95%, 79% |
| Whisper Small | 269 MB | almost every | 93%, 90%, 47% |

The numbers come from the FLEURS recordings, as each model's [card](https://huggingface.co/handy-computer) gives them. A four second sentence takes 0.8 to 1.5 seconds on a MacBook Pro M1 Max. Without a graphics card it is much slower: about 9 seconds with Whisper Turbo in a Linux virtual machine.

**Online with Soniox.** A paid cloud service that needs no download. The same sentence appears after 0.3 to 0.5 seconds. Paste your [API key](https://console.soniox.com) in the window, which checks it first. Your speech then goes to Soniox while you dictate. If you transcribe a saved recording, Sayhold uploads it and then asks Soniox to delete the file and its text. You pay Soniox directly.

If you set up both, the model on your computer takes over when Soniox fails.

Sayhold has no account, telemetry or server of its own.

## Use Sayhold

| What you do | What happens |
| --- | --- |
| Hold Fn on Mac, Ctrl+Win on Windows, Ctrl+Super on Linux with X11 or Super+Z with Wayland. The window has other keys, except on Wayland. | Speak, then release to paste. |
| Press Escape (not on Wayland). | Cancels dictation. |
| Open **Recent dictations**. | Click one to copy its text. If it has none yet, Sayhold transcribes the recording and copies the result. |

To dictate without holding a key, press Ctrl+Option+D on Mac or Ctrl+Alt+Shift+D on Windows and Linux. Press it again to finish. A dictation ends by itself after ten minutes.

If your microphone is a wireless headset, Sayhold uses the computer's own microphone instead, because a headset takes a moment to connect. To use the headset, choose **Use the microphone of a wireless headset** in the window. Nobody has tried that in this version yet.

## Where your words go

Sayhold saves each dictation as you speak in `~/.sayhold/recordings` for 7 days. You can recover it even after a cancellation or crash.

If another app jumps in front while you speak, Sayhold returns to yours before pasting. If you click into another field yourself, the text goes there. (Wayland always uses the window in front.) It says “Pasted” only after an app reads the clipboard, then restores your previous clipboard contents. Otherwise your text stays on the clipboard.

## Settings

**Settings…** opens the window. **Settings file** in it opens `~/.sayhold/settings.txt`, which also takes any combination of modifier keys to hold (on Wayland your desktop sets the keys) and names that are often misheard. Only Soniox uses those names.

## What was tried

Tests from December 2026. The spoken words came from a recording.

| | Mac, M1 Max | Windows, in Wine | Linux, in a virtual machine |
| --- | --- | --- | --- |
| Hold the key, dictate, paste | Yes | Yes, into Notepad | Yes, on X11 with openbox and on Wayland with GNOME 48 |
| The first window, from choosing a model to the first dictation | Yes | It opens, in a browser. Edge was not there to try | Yes, in Chromium, with both permission questions on Wayland |
| The small sign with the sound level and the result | Yes | Yes | Yes |
| The menu | Yes | Yes | A script opened and clicked it, no panel has shown it yet |
| Speech on the computer itself | Yes, all four models | Not tried | Yes, Whisper Turbo and Small, on the processor only |
| A real microphone | Its own one records | Not tried | Not tried |
| Building on the system itself | Yes | Not tried, built on a Mac | Yes, on Debian 13 for ARM |

Not tried at all: a wireless headset, the x64 version for Linux beyond building it, KDE Plasma, Sway and other Wayland desktops, graphics cards on Windows and Linux, several screens with different scaling on Linux.

If you use Windows or Linux, tell me in an issue what worked and what did not.

## Development

Shared Rust code lives in `src/`. `src/mac/`, `src/windows/` and `src/linux/` do the same jobs for each system. The app name lives in `Cargo.toml`.

```sh
cargo test
cargo run --features checks -- --check-menu
```

## Licence

MIT. Sayhold is not affiliated with Soniox. See [third-party notices](THIRD-PARTY.md).
