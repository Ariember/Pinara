use super::{CellStyle, TerminalCell, TerminalCursor, TerminalRow, TerminalScreen};

impl TerminalScreen {
    /// Rewrap logical lines of the primary buffer when the pane changes width. Terminal
    /// programs that draw the alternate screen repaint their own fixed-coordinate layout.
    pub(super) fn reflow(&mut self, cols: usize, rows: usize) {
        let blank = TerminalCell::default();
        let keep = self
            .grid
            .iter()
            .rposition(|r| r.wrapped || r.cells.iter().any(|c| *c != blank))
            .unwrap_or(0)
            .max(self.cursor.row)
            + 1;
        let old_cursor_line = self.scrollback.len() + self.cursor.row;
        let old_cursor_col = self.cursor.col + usize::from(self.pending_wrap);
        let mut source = std::mem::take(&mut self.scrollback);
        source.extend(self.grid.drain(..keep));

        let mut output = Vec::new();
        let mut current = TerminalRow::blank(cols, CellStyle::default());
        let mut col = 0;
        let mut cursor = TerminalCursor::default();
        for (line, row) in source.into_iter().enumerate() {
            let mut used = if row.wrapped {
                row.cells.len()
            } else {
                row.cells
                    .iter()
                    .rposition(|c| *c != blank)
                    .map_or(0, |i| i + 1)
            };
            if line == old_cursor_line {
                used = used.max(old_cursor_col);
            }
            for (old_col, cell) in row.cells[..used].iter().enumerate() {
                let width = usize::from(cell.width);
                if width == 0 {
                    if line == old_cursor_line
                        && old_col == old_cursor_col
                        && old_col > 0
                        && row.cells[old_col - 1].width != 2
                    {
                        cursor = TerminalCursor {
                            row: output.len(),
                            col,
                        };
                    }
                    continue;
                }
                if col + width > cols {
                    current.wrapped = true;
                    if col < cols {
                        // A wide glyph needs the next row. The unused column is not a space
                        // in the command and must disappear when the pane grows again.
                        current.cells[col] = TerminalCell::continuation(CellStyle::default());
                    }
                    output.push(current);
                    current = TerminalRow::blank(cols, CellStyle::default());
                    col = 0;
                }
                if line == old_cursor_line && (old_col..old_col + width).contains(&old_cursor_col) {
                    cursor = TerminalCursor {
                        row: output.len(),
                        col: col + old_cursor_col - old_col,
                    };
                }
                current.cells[col] = *cell;
                if width == 2 {
                    current.cells[col + 1] = TerminalCell::continuation(cell.style);
                }
                col += width;
            }
            if line == old_cursor_line && old_cursor_col == used {
                cursor = TerminalCursor {
                    row: output.len(),
                    col,
                };
            }
            if !row.wrapped {
                output.push(current);
                current = TerminalRow::blank(cols, CellStyle::default());
                col = 0;
            }
        }
        if col > 0 {
            output.push(current);
        }

        let start = output.len().saturating_sub(rows).min(cursor.row);
        self.grid = output.split_off(start);
        self.grid
            .resize_with(rows, || TerminalRow::blank(cols, CellStyle::default()));
        let discard = output.len().saturating_sub(self.max_scrollback);
        self.scrollback.extend(output.into_iter().skip(discard));
        self.pending_wrap = cursor.col == cols;
        self.cursor = TerminalCursor {
            row: cursor.row - start,
            col: cursor.col.min(cols - 1),
        };
    }
}
