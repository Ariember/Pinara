use super::*;
use std::time::Duration;

fn table(text: &str, delimiter: char) -> Table {
    parse(
        text.chars(),
        delimiter,
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(10),
    )
}

#[test]
fn csv_retains_unicode_empty_fields_and_quoted_delimiters() {
    let result = table(
        "\u{feff}时间,值,备注,\r\n0,\"1,2\",\"他说\"\"好\"\" 🚀\",\r\n",
        ',',
    );
    assert_eq!(result.stopped, None);
    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.rows[0].fields, ["时间", "值", "备注", ""]);
    assert_eq!(result.rows[1].fields, ["0", "1,2", "他说\"好\" 🚀", ""]);
    assert_eq!(result.rows[1].source_line, 1);
}

#[test]
fn multiline_records_jump_to_their_first_physical_line() {
    let result = table("头,值\r\n\"甲\r\n乙\n丙\",3\r\n尾,4", ',');
    assert_eq!(result.stopped, None);
    assert_eq!(result.rows[1].fields, ["甲\r\n乙\n丙", "3"]);
    assert_eq!(
        result
            .rows
            .iter()
            .map(|row| row.source_line)
            .collect::<Vec<_>>(),
        [0, 1, 4]
    );
}

#[test]
fn tsv_preserves_commas_tabs_and_text_formulas() {
    let result = table("\t\"a\tb,c\"\t=1+2\n\t\t", '\t');
    assert_eq!(result.rows[0].fields, ["", "a\tb,c", "=1+2"]);
    assert_eq!(result.rows[1].fields, ["", "", ""]);
    assert_eq!(result.stopped, None);
}

#[test]
fn empty_input_and_trailing_record_terminators_do_not_add_records() {
    assert!(table("", ',').rows.is_empty());
    assert_eq!(table("\n", ',').rows[0].fields, [""]);
    assert_eq!(table(",", ',').rows[0].fields, ["", ""]);
    assert_eq!(table("\"\"", ',').rows[0].fields, [""]);
    assert_eq!(table("a\n\n", ',').rows.len(), 2);
}

#[test]
fn malformed_record_is_omitted_and_prior_rows_are_preserved() {
    for bad in ["\"unfinished", "bare\"quote", "\"closed\"x", "a\rb", "a\r"] {
        let result = table(&format!("good,1\r\n{bad}"), ',');
        assert_eq!(result.rows.len(), 1, "{bad:?}");
        assert_eq!(result.rows[0].fields, ["good", "1"]);
        assert_eq!(result.stopped, Some((Stop::Invalid, 1)), "{bad:?}");
    }
}

#[test]
fn columns_and_fields_stop_before_an_incomplete_record() {
    assert_eq!(
        table(&"x,".repeat(MAX_COLUMNS), ',').stopped,
        Some((Stop::Limit, 0))
    );
    let result = table(
        &format!("ok\n{}", "🚀".repeat(MAX_FIELD_BYTES / 4 + 1)),
        ',',
    );
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.stopped, Some((Stop::Limit, 1)));
    let exact = table(&vec!["x"; MAX_COLUMNS].join(","), ',');
    assert_eq!(exact.stopped, None);
    assert_eq!(exact.rows[0].fields.len(), MAX_COLUMNS);
}

#[test]
fn input_row_and_cell_budgets_bound_allocations() {
    let rows = table(&"x\n".repeat(MAX_ROWS + 1), ',');
    assert_eq!(rows.rows.len(), MAX_ROWS);
    assert_eq!(rows.stopped, Some((Stop::Limit, MAX_ROWS as u32)));
    let record = format!("{}\n", vec!["x"; MAX_COLUMNS].join(","));
    let cells = table(&record.repeat(MAX_CELLS / MAX_COLUMNS + 2), ',');
    assert!(cells.rows.iter().map(|r| r.fields.len()).sum::<usize>() <= MAX_CELLS);
    assert!(matches!(cells.stopped, Some((Stop::Limit, _))));
    let record = format!("{}\n", "x".repeat(MAX_FIELD_BYTES));
    let bytes = table(&record.repeat(MAX_BYTES / record.len() + 2), ',');
    assert_eq!(bytes.rows.len(), MAX_BYTES / record.len());
    assert!(matches!(bytes.stopped, Some((Stop::Limit, _))));
}

#[test]
fn cancellation_and_timeout_do_not_report_success() {
    let cancelled = parse(
        "x".chars(),
        ',',
        &AtomicBool::new(true),
        Instant::now() + Duration::from_secs(1),
    );
    assert_eq!(cancelled.stopped, Some((Stop::Cancelled, 0)));
    let timed_out = parse("x".chars(), ',', &AtomicBool::new(false), Instant::now());
    assert_eq!(timed_out.stopped, Some((Stop::Timeout, 0)));
}

#[test]
fn trailing_empty_field_respects_the_cell_budget() {
    let mut text = "x,x,x,x,x\n".repeat(MAX_CELLS / 5 - 1);
    text.push_str("x,x,x,x,x,");
    let result = table(&text, ',');
    assert_eq!(result.rows.len(), MAX_CELLS / 5 - 1);
    assert!(matches!(result.stopped, Some((Stop::Limit, _))));
}
