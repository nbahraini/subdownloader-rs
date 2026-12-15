//! Single binary, like the original: GUI by default, CLI when `-c` or any
//! CLI flag is given, `-g` forces the GUI (paths are pre-loaded).

// Hide the console window for GUI launches on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match sd_cli::parse_args(&argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("Error: {e}");
            return ExitCode::from(2);
        }
    };
    if args.gui || !sd_cli::wants_cli(&args) {
        match sd_gui::run_gui(args.videos.clone()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("GUI failed to start: {e}");
                ExitCode::from(1)
            }
        }
    } else {
        ExitCode::from(sd_cli::run(args) as u8)
    }
}
