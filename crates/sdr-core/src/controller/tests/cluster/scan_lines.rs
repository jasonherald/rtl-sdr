//! Reads the lines of `diag::scan` in the tests of both kinds of scan.
use sdr_types::diag;
use sdr_types::log_capture::{LogLine, capture};

/// The filter that the documentation names.
pub(super) const DIAGNOSTIC: &str = "info,diag=debug";

/// The scanner's lines while `run` runs.
pub(super) fn logged(run: impl FnOnce()) -> Vec<LogLine> {
    let ((), mut lines) = capture(DIAGNOSTIC, run);
    lines.retain(|line| line.target == diag::SCAN);
    lines
}

/// The message of each line, with the values of `names` that it has.
pub(super) fn told(lines: &[LogLine], names: &[&str]) -> Vec<String> {
    let text = |line: &LogLine| {
        let values = names.iter().filter_map(|name| line.field(name));
        let words: Vec<_> = std::iter::once(&*line.message).chain(values).collect();
        words.join(" ")
    };
    lines.iter().map(text).collect()
}

pub(super) fn only(lines: Vec<LogLine>, message: &str) -> Vec<LogLine> {
    let of_kind = |line: &LogLine| line.message == message;
    lines.into_iter().filter(of_kind).collect()
}

/// Whole lines. Levels vary with the noise, so only their names are kept.
pub(super) fn whole(lines: &[LogLine]) -> Vec<String> {
    let text = |line: &LogLine| {
        let mut words = vec![line.message.clone()];
        for (name, value) in &line.fields {
            let level = name.ends_with("_db");
            assert!(!level || value.parse::<f64>().unwrap().is_finite());
            words.push(if level {
                format!("{name}=#")
            } else {
                format!("{name}={value}")
            });
        }
        words.join(" ")
    };
    lines.iter().map(text).collect()
}

pub(super) fn number(line: &LogLine, name: &str) -> f64 {
    line.field(name).unwrap().parse().unwrap()
}

/// The length of a line as the app writes it to a file without colors.
pub(super) fn bytes(line: &LogLine) -> usize {
    const HEAD: &str = "2027-01-01T21:06:20.123456Z DEBUG diag::scan: ";
    const LINE_END: usize = 1;
    let of_field = |(name, value): &(&str, String)| {
        let bare = value.parse::<f64>().is_ok() || value.parse::<bool>().is_ok();
        let quotes = if bare { 0 } else { 2 };
        " =".len() + name.len() + value.len() + quotes
    };
    let fields: usize = line.fields.iter().map(of_field).sum();
    HEAD.len() + line.message.len() + fields + LINE_END
}
