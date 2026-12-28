//! Some ASCII exporters put free text after a nonstandard 0/COMMENT, 1 record.
use std::path::Path;

pub(super) fn without_comments(path: &Path) -> Option<Vec<u8>> {
    let source = std::fs::read_to_string(path).ok()?;
    let mut lines = source.lines().peekable();
    let mut output = String::new();
    let mut found = false;
    while let Some(code) = lines.next() {
        if code.trim().is_empty() {
            continue;
        }
        let group = code.trim().parse::<i16>().ok()?;
        let value = lines.next()?;
        if group == 0 && value.trim() == "COMMENT" {
            if lines.next()?.trim() != "1" {
                return None;
            }
            lines.next()?;
            found = true;
            while lines.peek()?.trim() != "0" {
                lines.next()?;
            }
        } else {
            output.push_str(code);
            output.push('\n');
            output.push_str(value);
            output.push('\n');
        }
    }
    found.then(|| output.into_bytes())
}
