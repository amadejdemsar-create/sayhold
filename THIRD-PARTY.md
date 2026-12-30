# Third-party software and models

Nothing below is part of this repository. Cargo fetches the libraries when you build. **Get** in the first window fetches a speech model and its library, in the versions and with the checksums that stand in `src/download.rs`.

## Local speech

| What | Made by | Licence |
| --- | --- | --- |
| [transcribe.cpp](https://www.npmjs.com/package/@transcribe-cpp/darwin-arm64-metal) 0.4.1, with ggml and miniz | its authors | MIT, licence files in the download |
| [Parakeet Ultra](https://huggingface.co/handy-computer/parakeet-ultra-gguf) | [Moondream](https://huggingface.co/moondream/parakeet-ultra), from NVIDIA's Parakeet, converted by handy-computer | CC BY 4.0 |
| [Canary 1B v2](https://huggingface.co/handy-computer/canary-1b-v2-gguf) | [NVIDIA](https://huggingface.co/nvidia/canary-1b-v2), converted by handy-computer | CC BY 4.0 |
| [Whisper Small](https://huggingface.co/handy-computer/whisper-small-gguf) | OpenAI, converted by handy-computer | Apache 2.0 |
| [Whisper large-v3-turbo](https://huggingface.co/handy-computer/whisper-large-v3-turbo-gguf) | OpenAI, converted by handy-computer | MIT |

## Rust libraries

`Cargo.lock` lists every one with its version. All are under MIT, Apache 2.0, ISC, BSD 3-Clause, Zlib, Unlicense, Unicode 3.0 or CDLA Permissive 2.0 (the list of root certificates).

Whoever passes on a finished program must add the notices of these libraries. `cargo install cargo-about` can collect them.

## Services

[Soniox](https://soniox.com) is used only with a key of yours and under its terms.

## Linux

Sayhold opens `libpulse-simple` (LGPL 2.1 or later) of your system while it runs, and starts `pactl`, `fc-match`, `wl-copy` and `xdg-open` when they are there. None of them is part of the program.
