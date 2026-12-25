//! A ratatui backend that knows where the cursor is.
//!
//! Ratatui asks the terminal for the cursor (`ESC[6n`) on a clear, on a resize and
//! for each new inline window. The answer comes through stdin, which the key reader
//! thread reads too: crossterm then waits 2 s and fails with "The cursor position
//! could not be read within a normal duration".

use std::io;

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use unicode_width::UnicodeWidthStr;

/// The terminal of the TUI.
pub type TuiTerminal = ratatui::Terminal<CursorTrackingBackend<CrosstermBackend<io::Stdout>>>;

/// Wraps a backend and answers the cursor query from the tracked position.
pub struct CursorTrackingBackend<B: Backend> {
    inner: B,
    position: Option<Position>,
}

impl<B: Backend> CursorTrackingBackend<B> {
    /// `position`: where the cursor is. `None` asks the terminal at the first query,
    /// so the key reader must not run yet.
    pub fn new(inner: B, position: Option<Position>) -> Self {
        Self { inner, position }
    }
}

impl<B: Backend> Backend for CursorTrackingBackend<B> {
    type Error = B::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut last = None;
        self.inner
            .draw(content.inspect(|&(x, y, cell)| last = Some((x, y, cell))))?;
        if let Some((x, y, cell)) = last {
            let width = cell.symbol().width() as u16;
            self.position = Some(Position::new(x.saturating_add(width), y));
        }
        Ok(())
    }

    /// In raw mode a line feed keeps the column. The last row scrolls: the query
    /// keeps the row inside the window.
    fn append_lines(&mut self, count: u16) -> Result<(), Self::Error> {
        self.inner.append_lines(count)?;
        let last_row = self.inner.size()?.height.saturating_sub(1);
        if let Some(position) = self.position.as_mut() {
            position.y = position.y.saturating_add(count).min(last_row);
        }
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.show_cursor()
    }

    /// Moves the cursor to the tracked position too: a window resize or another
    /// program (the editor) can move it, and then the answer would be wrong.
    // A terminal that rewraps its lines on a resize shifts the native window
    // by those rows; the fix is a query with an answer that the key reader routes here.
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        let Some(tracked) = self.position else {
            let position = self.inner.get_cursor_position()?;
            self.position = Some(position);
            return Ok(position);
        };
        let size = self.inner.size()?;
        let position = Position::new(
            tracked.x.min(size.width.saturating_sub(1)),
            tracked.y.min(size.height.saturating_sub(1)),
        );
        self.set_cursor_position(position)?;
        Ok(position)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        let position = position.into();
        self.inner.set_cursor_position(position)?;
        self.position = Some(position);
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Backend::flush(&mut self.inner)
    }
}

/// Crossterm commands go through the backend as raw bytes. A command that moves the
/// cursor must not: use `set_cursor_position`.
impl<B: Backend + io::Write> io::Write for CursorTrackingBackend<B> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::{Terminal, TerminalOptions, Viewport};

    /// A terminal that answers the first `answers` cursor queries. Later ones fail
    /// like crossterm does when the key reader took the answer.
    struct BusyTerminal {
        screen: TestBackend,
        answers: usize,
    }

    impl BusyTerminal {
        fn new(answers: usize) -> Self {
            Self {
                screen: TestBackend::new(20, 10),
                answers,
            }
        }
    }

    impl Backend for BusyTerminal {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.screen.draw(content).map_err(io::Error::other)
        }

        fn append_lines(&mut self, count: u16) -> io::Result<()> {
            self.screen.append_lines(count).map_err(io::Error::other)
        }

        fn hide_cursor(&mut self) -> io::Result<()> {
            self.screen.hide_cursor().map_err(io::Error::other)
        }

        fn show_cursor(&mut self) -> io::Result<()> {
            self.screen.show_cursor().map_err(io::Error::other)
        }

        fn get_cursor_position(&mut self) -> io::Result<Position> {
            if self.answers == 0 {
                return Err(io::Error::other(
                    "The cursor position could not be read within a normal duration",
                ));
            }
            self.answers -= 1;
            self.screen.get_cursor_position().map_err(io::Error::other)
        }

        fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
            self.screen
                .set_cursor_position(position)
                .map_err(io::Error::other)
        }

        fn clear(&mut self) -> io::Result<()> {
            self.screen.clear().map_err(io::Error::other)
        }

        fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
            self.screen
                .clear_region(clear_type)
                .map_err(io::Error::other)
        }

        fn size(&self) -> io::Result<Size> {
            self.screen.size().map_err(io::Error::other)
        }

        fn window_size(&mut self) -> io::Result<WindowSize> {
            self.screen.window_size().map_err(io::Error::other)
        }

        fn flush(&mut self) -> io::Result<()> {
            Backend::flush(&mut self.screen).map_err(io::Error::other)
        }
    }

    fn terminal(
        backend: CursorTrackingBackend<BusyTerminal>,
        viewport: Viewport,
    ) -> Terminal<CursorTrackingBackend<BusyTerminal>> {
        Terminal::with_options(backend, TerminalOptions { viewport }).unwrap()
    }

    #[test]
    fn a_clear_and_a_resize_do_not_ask_the_terminal_again() {
        // The start of an inline window asks one time, before the key reader runs.
        let backend = CursorTrackingBackend::new(BusyTerminal::new(1), None);
        let mut terminal = terminal(backend, Viewport::Inline(4));
        terminal.clear().unwrap();
        for (width, height) in [(20, 6), (12, 10), (30, 16)] {
            terminal.backend_mut().inner.screen.resize(width, height);
            terminal
                .draw(|frame| frame.set_cursor_position((1, frame.area().y)))
                .unwrap();
        }
        terminal.clear().unwrap();
    }

    #[test]
    fn a_known_position_needs_no_answer_at_all() {
        let home = Some(Position::ORIGIN);
        for viewport in [Viewport::Inline(10), Viewport::Fullscreen] {
            let backend = CursorTrackingBackend::new(BusyTerminal::new(0), home);
            terminal(backend, viewport).clear().unwrap();
        }
    }

    #[test]
    fn the_tracked_position_follows_the_output() {
        let mut backend = CursorTrackingBackend::new(BusyTerminal::new(0), None);
        backend.set_cursor_position((3, 2)).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), (3, 2).into());
        // A new line keeps the column, and the last row scrolls.
        backend.append_lines(4).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), (3, 6).into());
        backend.append_lines(50).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), (3, 9).into());
        // The cursor stops behind the last drawn cell; a wide one takes two columns.
        let (narrow, wide) = (Cell::new("a"), Cell::new("界"));
        let cells = [(4, 1, &narrow), (5, 1, &wide)];
        backend.draw(cells.into_iter()).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), (7, 1).into());
        // The end of a row is no column 20.
        backend.draw([(19, 1, &narrow)].into_iter()).unwrap();
        assert_eq!(backend.get_cursor_position().unwrap(), (19, 1).into());
        // A smaller window keeps the cursor inside, and the terminal is told.
        backend.inner.screen.resize(10, 1);
        assert_eq!(backend.get_cursor_position().unwrap(), (9, 0).into());
        assert_eq!(backend.inner.screen.cursor_position(), (9, 0).into());
    }
}
