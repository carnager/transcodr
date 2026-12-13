#![allow(clippy::type_complexity)]
mod analyze;
mod api;
mod caps;
mod encode;
mod model;
mod ocr;
mod plan;
mod preview;
mod probe;
mod proc;
mod store;
mod ui;

use std::path::PathBuf;

fn main() -> gtk::glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--serve") {
        let mut listen = "0.0.0.0:8195".to_string();
        let mut token = std::env::var("TRANSCODR_TOKEN").unwrap_or_default();
        let mut watch_dir: Option<PathBuf> = None;
        let mut default_output_dir: Option<PathBuf> = None;
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--listen" if i + 1 < args.len() => {
                    listen = args[i + 1].clone();
                    i += 2;
                }
                "--token" if i + 1 < args.len() => {
                    token = args[i + 1].clone();
                    i += 2;
                }
                "--watch" if i + 1 < args.len() => {
                    watch_dir = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                }
                "--output" if i + 1 < args.len() => {
                    default_output_dir = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                }
                _ => i += 1,
            }
        }
        let opts = api::ServeOptions { listen, token, watch_dir, default_output_dir };
        return match api::serve(opts) {
            Ok(()) => gtk::glib::ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("transcodr --serve error: {e:#}");
                gtk::glib::ExitCode::FAILURE
            }
        };
    }
    ui::run()
}
