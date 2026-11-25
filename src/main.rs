#![allow(clippy::type_complexity)]
mod analyze;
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

fn main() -> gtk::glib::ExitCode {
    ui::run()
}
