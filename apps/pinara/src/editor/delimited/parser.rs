use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_ROWS: usize = 20_000;
const MAX_COLUMNS: usize = 64;
const MAX_FIELD_BYTES: usize = 4096;
const MAX_CELLS: usize = 100_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub source_line: u32,
    pub fields: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Limit,
    Invalid,
    Timeout,
    Cancelled,
}

#[derive(Debug, Default)]
pub(super) struct Table {
    pub rows: Vec<Row>,
    pub widths: Vec<usize>,
    pub stopped: Option<(Stop, u32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldState {
    Start,
    Plain,
    Quoted,
    Closed,
}

/// Retains complete records only. The caller supplies a cheap immutable text snapshot.
pub(super) fn parse(
    input: impl Iterator<Item = char>,
    delimiter: char,
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Table {
    let mut input = input.peekable();
    let mut table = Table::default();
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut state = FieldState::Start;
    let mut line = 0;
    let mut record_line = 0;
    let mut bytes = 0;
    let mut cells = 0;
    let mut record_started = false;
    let mut cr = false;
    if input.peek() == Some(&'\u{feff}') {
        input.next();
    }
    let stop = loop {
        if bytes % 1024 < 4 {
            if cancelled.load(Ordering::Relaxed) {
                break Some(Stop::Cancelled);
            }
            if Instant::now() >= deadline {
                break Some(Stop::Timeout);
            }
        }
        let Some(ch) = input.next() else {
            if cr || state == FieldState::Quoted {
                break Some(Stop::Invalid);
            }
            if record_started {
                if cells == MAX_CELLS {
                    break Some(Stop::Limit);
                }
                fields.push(field);
                push_row(&mut table, fields, record_line);
            }
            break None;
        };
        bytes += ch.len_utf8();
        if bytes > MAX_BYTES || table.rows.len() == MAX_ROWS || cells == MAX_CELLS {
            break Some(Stop::Limit);
        }
        record_started = true;
        if ch == '\n' {
            line += 1;
        }
        if cr && ch != '\n' {
            break Some(Stop::Invalid);
        }
        if state == FieldState::Quoted {
            if ch == '"' {
                state = FieldState::Closed;
            } else {
                field.push(ch);
            }
        } else if state == FieldState::Closed && ch == '"' {
            field.push('"');
            state = FieldState::Quoted;
        } else if ch == delimiter || ch == '\n' {
            fields.push(std::mem::take(&mut field));
            cells += 1;
            state = FieldState::Start;
            if ch == '\n' {
                push_row(&mut table, std::mem::take(&mut fields), record_line);
                record_line = line;
                record_started = false;
                cr = false;
            } else if fields.len() == MAX_COLUMNS {
                break Some(Stop::Limit);
            }
        } else if ch == '\r' {
            cr = true;
        } else if state == FieldState::Start && ch == '"' {
            state = FieldState::Quoted;
        } else if state == FieldState::Closed || ch == '"' {
            break Some(Stop::Invalid);
        } else {
            state = FieldState::Plain;
            field.push(ch);
        }
        if field.len() > MAX_FIELD_BYTES {
            break Some(Stop::Limit);
        }
    };
    table.stopped = stop.map(|reason| (reason, record_line));
    table
}

fn push_row(table: &mut Table, fields: Vec<String>, source_line: u32) {
    table.widths.resize(table.widths.len().max(fields.len()), 0);
    for (index, field) in fields.iter().enumerate() {
        // A bounded estimate keeps CJK readable without shaping every offscreen cell.
        let width = field
            .chars()
            .map(|ch| if ch.is_ascii() { 1 } else { 2 })
            .sum::<usize>();
        table.widths[index] = table.widths[index].max(width.min(48));
    }
    table.rows.push(Row {
        source_line,
        fields,
    });
}

#[cfg(test)]
#[path = "tests/parser.rs"]
mod tests;
