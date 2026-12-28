use mic_panel::{config, usb};
#[path = "../radio/mod.rs"]
mod radio;
fn main() -> config::Result<()> {
    radio::run(&config::Paths::load()?)
}
