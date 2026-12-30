# Third-party software and models

Nothing below is part of this repository. Cargo fetches the libraries when you build. **Get local speech** fetches the speech model and its library, in the versions and with the checksums that stand in `src/download.rs`.

## Local speech

| What | Made by | Licence |
| --- | --- | --- |
| [transcribe.cpp](https://www.npmjs.com/package/@transcribe-cpp/darwin-arm64-metal) 0.4.1, with ggml and miniz | its authors | MIT, licence files in the download |
| [Whisper large-v3-turbo](https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf) | OpenAI, converted by handy-computer | MIT |

## Rust libraries

`Cargo.lock` lists every one with its version. All are under MIT, Apache 2.0, ISC, BSD 3-Clause, Zlib, Unlicense, Unicode 3.0 or CDLA Permissive 2.0 (the list of root certificates).

Whoever passes on a finished program must add the notices of these libraries. `cargo install cargo-about` can collect them.

## Services

[Soniox](https://soniox.com) is used only with a key of yours and under its terms.

## Linux

Sayhold opens `libpulse-simple` (LGPL 2.1 or later) of your system while it runs, and starts `pactl`, `fc-match`, `wl-copy` and `xdg-open` when they are there. None of them is part of the program.
