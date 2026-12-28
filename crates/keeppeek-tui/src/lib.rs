//! Foreground-only, read-only terminal dashboard presentation.

mod mode;
mod model;
mod render;
mod terminal;
mod text;

pub use mode::{DashboardMode, Presentation};
pub use model::{Latest, MAX_ROWS, Measurement, Observation, Snapshot, StreamRow};
pub use render::Navigation;
pub use terminal::{CancelSignal, present, restore_before_exit};
pub use text::for_terminal;

use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;

/// Headless renderer backed by `TestBackend` for benchmarks and tests.
pub struct TestRenderer {
    terminal: Terminal<TestBackend>,
    navigation: Navigation,
}

impl TestRenderer {
    /// Creates a headless test terminal with the requested cell dimensions.
    #[must_use]
    pub fn new(width: u16, height: u16) -> Self {
        let Ok(terminal) = Terminal::new(TestBackend::new(width, height));
        Self {
            terminal,
            navigation: Navigation::default(),
        }
    }

    /// Draws one frame with the current snapshot and sample age.
    pub fn draw(&mut self, snapshot: Option<&Snapshot>, elapsed: Duration) {
        let Ok(_) = self.terminal.draw(|frame| {
            render::draw(frame, snapshot, &mut self.navigation, elapsed, None);
        });
    }

    /// Returns the currently rendered screen buffer as one string per row.
    pub fn lines(&self) -> Vec<String> {
        let buffer = self.terminal.backend().buffer();
        let area = buffer.area;
        (0..area.height)
            .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }
}
