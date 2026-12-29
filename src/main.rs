//! Hold a key and speak: to a coding agent, or into any text field. One small program beside the clock.
#![cfg_attr(all(windows, not(feature = "checks")), windows_subsystem = "windows")]

mod agent;
mod app;
mod audio;
#[cfg(feature = "checks")]
mod checks;
mod download;
#[cfg(not(target_os = "macos"))]
mod draw;
mod hud;
mod keys;
mod listen;
mod local;
mod menu;
mod paste;
#[cfg(not(target_os = "macos"))]
mod pill;
mod recording;
mod session;
mod settings;
mod soniox;
mod speak;
mod text;

/// Everything that depends on the system. A new one needs a folder with the same names in it as `mac`.
#[cfg_attr(target_os = "macos", path = "mac/mod.rs")]
#[cfg_attr(windows, path = "windows/mod.rs")]
#[cfg_attr(target_os = "linux", path = "linux/mod.rs")]
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod system;
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
compile_error!("Not on this system yet. src/mac shows what a new folder needs.");

fn main() {
    // The other provider needs a second C toolchain. Soniox speaks both.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["--local-transcribe"] => local::transcribe_child(),
        ["--local-speak", language] => local::speak_child(language),
        ["--get-local"] => {
            system::console();
            let result = download::all(|done, all| println!("{done} of {all} MB"));
            println!("{}", result.map_or_else(|error| error, |()| "Local speech is ready".into()));
        }
        #[cfg(feature = "checks")]
        [name, ref rest @ ..] if name.starts_with("--") => checks::run(name, rest),
        [name, ..] if name.starts_with("--") => eprintln!("Unknown option {name}"),
        _ => {
            // Without a terminal the reason for a crash would be lost.
            std::panic::set_hook(Box::new(|reason| settings::log(&format!("Crash: {reason}"))));
            system::run(app::App::launch);
        }
    }
}
