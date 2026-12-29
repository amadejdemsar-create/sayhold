# Sayhold

Talk to a coding agent in [T3 Code](https://github.com/pingdotgg/t3code) and hear its answer while your hands and eyes are elsewhere. Choose the session you want to talk to from the Mac menu bar or Windows tray.

Dictation comes with it. Hold a key, speak and let go, and your words are pasted into the field where you started.

| System | Status |
| --- | --- |
| macOS 13+, Apple silicon | I use its private predecessor daily. This version passed its tests on an M1 Max. It uses 19 MB of memory at rest. |
| Intel Mac | Builds. Nobody has run it yet. |
| Windows 10/11 x64 | **Experimental.** Nobody has used it on a real Windows computer yet. Dictation, pasting and the menu passed checks in Wine. Local speech, echo cancellation and building it on Windows itself are untested. |
| Linux | No support yet. |

If you only want dictation, take [Handy](https://github.com/cjpais/Handy). It’s more mature and ready to install.

## Install

Sayhold is available as source only. Install [Rust](https://rustup.rs) first.

### Mac

You need the Xcode command line tools.

```sh
git clone https://github.com/amadejdemsar-create/sayhold
cd sayhold
./install.sh
```

Open `~/Applications/Sayhold.app`. macOS asks for Microphone access to hear you and Accessibility access to detect the held key and press Cmd+V.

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

## Set up speech

Soniox is a paid cloud service for speech that needs no big download, while local speech is free and works offline. On a MacBook Pro M1 Max, a four second sentence appears 0.3 to 0.5 seconds after you release the key with Soniox and 0.8 seconds with Whisper on the Mac itself.

**Soniox.** Get your [API key](https://console.soniox.com) and enter it through **Settings…** in the menu. Your speech and the text of the replies it reads aloud go to Soniox. You pay Soniox directly. In hands-free mode, Sayhold detects speech locally and sends audio only when someone speaks.

**On your computer.** Choose **Get local speech** in the menu. Sayhold reuses T3 Code’s models if available. Otherwise it downloads up to 1.3 GB once and verifies the checksums. Whisper large-v3-turbo transcribes your speech and Supertonic reads replies. Your audio stays on your computer. In hands-free mode, your words still go to your agent, as anything you type to it does.

If you set up both, local speech takes over when Soniox fails.

Hands-free needs a small speech detector that comes with local speech. Otherwise Sayhold downloads it the first time you turn on hands-free (4 MB on a Mac, 20 MB on Windows).

Sayhold has no account, telemetry or server of its own. It only reads T3 Code’s database. Hands-free messages go through `t3 thread send`.

## Use Sayhold

| What you do | What happens |
| --- | --- |
| Hold Fn on Mac or Ctrl+Win on Windows. **Key to hold** in the menu has other keys. | Speak, then release to paste. Sayhold never sends a dictation as a message. |
| Press Escape. | Cancels dictation. |
| Choose a T3 Code session in the menu. | You hear its finished replies, skipping code and tables. |
| Turn on hands-free and speak. | When you stop speaking, Sayhold sends your words to the chosen session. |
| Speak during a reply or say “stop”. | The voice stops. |
| Say “stop listening”. | Hands-free ends. It also ends after ten minutes without a sentence, on sleep or on lock. |
| Open **Recent dictations**. | Find a recording and transcribe it again. |

Hold Ctrl+Option on Mac or Ctrl+Alt+Shift on Windows and press **S** to stop speaking, **M** to toggle spoken replies or **D** to start or finish dictation.

## Where your words go

Sayhold saves each dictation as you speak in `~/.sayhold/recordings` for 7 days. You can recover it even after a cancellation or crash.

If another window takes focus, Sayhold returns to the original window before pasting. It says “Pasted” only after an app reads the clipboard, then restores your previous clipboard contents. Otherwise your text stays on the clipboard.

## Settings

Choose **Settings…** to open `~/.sayhold/settings.txt`. Set your languages, frequently misheard names, API key, voice and any combination of modifier keys for dictation.

## Development

Shared Rust code lives in `src/`. `src/mac/` and `src/windows/` use matching filenames. Linux needs a `src/linux/` implementation of the modules in `src/mac/`. The app name lives in `Cargo.toml`.

```sh
cargo test
cargo run --features checks -- --check
```

## Compatibility and licence

Sayhold is unofficial and unaffiliated with T3 Code or Soniox. It was checked with T3 Code 0.1.x in December 2026. T3 Code database changes can interrupt spoken replies until Sayhold is updated.

MIT licence. See [third-party notices](THIRD-PARTY.md).
