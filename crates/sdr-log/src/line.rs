//! One line of the log file, in the form of the standard output: time,
//! level, target, message, fields. It has no spans and no colors.

use std::fmt::{self, Write};

use tracing::{Event, Level};
use tracing_log::NormalizeEvent;
use tracing_subscriber::fmt::FormatFields;
use tracing_subscriber::fmt::format::{DefaultFields, Writer};
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};

/// The longest line, with its end. It bounds the memory of the queue.
pub(crate) const MAX_LINE_BYTES: usize = 8 * 1024;

/// Stands at the end of a line that was longer.
const CUT: &str = " [cut]";

/// Room for a usual line.
const USUAL_LINE_BYTES: usize = 256;

pub(crate) fn of_event(event: &Event<'_>) -> String {
    // A line of the `log` crate has its level and target in its fields.
    let normalized = event.normalized_metadata();
    let metadata = normalized.as_ref().unwrap_or_else(|| event.metadata());
    let mut line = Line::start(*metadata.level(), metadata.target());
    // An error is a line that is full, or a value that cannot be formatted.
    // Both leave the line as far as it came.
    let _ = DefaultFields::new().format_fields(Writer::new(&mut line), event);
    line.finish()
}

/// The line that stands where `lost` lines are missing.
pub(crate) fn of_loss(lost: u64) -> String {
    let mut line = Line::start(Level::WARN, env!("CARGO_CRATE_NAME"));
    let _ = write!(
        line,
        "lines are missing here, the disk was too slow lost={lost}"
    );
    line.finish()
}

/// A line in the making. It takes no more than its limit, however long the
/// values are, and one event stays one line, whatever text from elsewhere is
/// in it.
struct Line {
    text: String,
    is_cut: bool,
}

impl Line {
    fn start(level: Level, target: &str) -> Self {
        let mut line = Self {
            text: String::with_capacity(USUAL_LINE_BYTES),
            is_cut: false,
        };
        let _ = SystemTime.format_time(&mut Writer::new(&mut line));
        let _ = write!(line, " {level:>5} {target}: ");
        line
    }

    fn push(&mut self, text: &str) -> fmt::Result {
        // One byte is for the end of the line.
        let room = MAX_LINE_BYTES - 1 - self.text.len();
        if self.is_cut || text.len() > room {
            self.is_cut = true;
            self.text.push_str(&text[..text.floor_char_boundary(room)]);
            return Err(fmt::Error);
        }
        self.text.push_str(text);
        Ok(())
    }

    fn finish(self) -> String {
        let mut text = self.text;
        if self.is_cut {
            text.truncate(text.floor_char_boundary(MAX_LINE_BYTES - CUT.len() - 1));
            text.push_str(CUT);
        }
        text.push('\n');
        text
    }
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for part in text.split_inclusive(char::is_control) {
            let plain = part.trim_end_matches(char::is_control);
            self.push(plain)?;
            for control in part[plain.len()..].chars().flat_map(char::escape_default) {
                self.write_char(control)?;
            }
        }
        Ok(())
    }

    fn write_char(&mut self, c: char) -> fmt::Result {
        if c.is_control() {
            return c.escape_default().try_for_each(|c| self.write_char(c));
        }
        self.push(c.encode_utf8(&mut [0; 4]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line of these values, without what stands before them.
    fn line(values: &[&str]) -> String {
        let mut line = Line {
            text: String::new(),
            is_cut: false,
        };
        // Some values go on after an error.
        for value in values {
            let _ = line.write_str(value);
        }
        assert!(line.text.capacity() <= 2 * MAX_LINE_BYTES);
        line.finish()
    }

    #[test]
    fn a_line_break_in_a_value_does_not_start_a_line() {
        assert_eq!(line(&["a\nb\u{1b}[31m ü"]), "a\\nb\\u{1b}[31m ü\n");
        assert_eq!(line(&["\n\n", "a\r\n"]), "\\n\\na\\r\\n\n");
        let mut one = Line::start(Level::INFO, "t");
        one.write_char('\n').expect("room");
        assert!(one.finish().ends_with("t: \\n\n"));
    }

    #[test]
    fn a_long_line_is_cut_between_two_characters() {
        for text in ["x", "ü", "€"] {
            let line = line(&[&text.repeat(MAX_LINE_BYTES), "more"]);
            assert!(line.len() <= MAX_LINE_BYTES, "{}", line.len());
            assert!(line.len() > MAX_LINE_BYTES - text.len());
            assert!(line.ends_with(" [cut]\n"));
        }
        let fits = "x".repeat(MAX_LINE_BYTES - 1);
        assert_eq!(line(&[&fits]), format!("{fits}\n"));
    }

    /// Else a value of any size would be in memory as a whole first.
    #[test]
    fn a_value_is_not_formatted_beyond_the_limit() {
        struct Endless(std::cell::Cell<usize>);
        impl fmt::Display for Endless {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                for _ in 0..100 * MAX_LINE_BYTES {
                    self.0.set(self.0.get() + 1);
                    f.write_str("x")?;
                }
                Ok(())
            }
        }
        let value = Endless(std::cell::Cell::default());
        let mut line = Line::start(Level::INFO, "t");
        assert!(write!(line, "{value}").is_err());
        assert!(value.0.get() <= MAX_LINE_BYTES);
        assert!(line.finish().len() <= MAX_LINE_BYTES);
    }

    #[test]
    fn the_line_of_a_loss_has_the_form_of_the_others() {
        let line = of_loss(17);
        let (time, rest) = line.split_once(' ').expect("a time");
        assert!(time.ends_with('Z'), "{line}");
        let text = " WARN sdr_log: lines are missing here, the disk was too slow lost=17\n";
        assert_eq!(rest, text);
    }
}
