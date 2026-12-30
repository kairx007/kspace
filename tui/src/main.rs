use std::io;

use kspace_core::sample;
use kspace_tui::{App, run};

fn main() -> io::Result<()> {
    // Sample data stands in until real scans are connected.
    let app = App::new(sample::folder());
    ratatui::run(|terminal| run(terminal, app))
}
