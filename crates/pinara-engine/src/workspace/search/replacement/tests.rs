use super::*;

#[test]
fn bounded_expansion_agrees_with_regex_replacement_grammar() {
    let regex = Regex::new(r"(?P<name>中)(a)?(?P<é>😀)").unwrap();
    let captures = regex.captures("中😀").unwrap();
    let fragments = [
        "$",
        "$$",
        "$0",
        "$1x",
        "${1}x",
        "${name}",
        "${é}",
        "$é",
        "$2",
        "$missing",
        "${}",
        "${+1}",
        "${0001}",
        "${",
        "}",
        "中",
        "\n",
        "$9999999999999999999999999999999999999999",
    ];
    for left in fragments {
        for right in fragments {
            let template = format!("prefix{left}{right}tail");
            let mut expected = String::from("existing");
            captures.expand(&template, &mut expected);
            let mut actual = String::from("existing");
            expand_replacement_bounded(
                &captures,
                &template,
                &mut actual,
                expected.len(),
                &CancelToken::new(),
            )
            .unwrap();
            assert_eq!(actual, expected, "template {template:?}");
            if expected.len() > "existing".len() {
                let mut rejected = String::from("existing");
                assert!(
                    expand_replacement_bounded(
                        &captures,
                        &template,
                        &mut rejected,
                        expected.len() - 1,
                        &CancelToken::new()
                    )
                    .is_err()
                );
                assert_eq!(rejected, "existing");
            }
        }
    }
}

#[test]
fn amplification_and_cancellation_leave_output_unchanged() {
    let source = "a".repeat(2 * 1024 * 1024);
    let regex = Regex::new("(a+)").unwrap();
    let captures = regex.captures(&source).unwrap();
    let mut output = String::from("keep");
    let result = expand_replacement_bounded(
        &captures,
        &"${1}".repeat(1024),
        &mut output,
        MAX_REPLACEMENT_BYTES,
        &CancelToken::new(),
    );
    assert!(matches!(result, Err(PinaraError::InvalidState(_))));
    assert_eq!(output, "keep");
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        expand_replacement_bounded(&captures, "$1", &mut output, MAX_REPLACEMENT_BYTES, &cancel),
        Err(PinaraError::Cancelled(_))
    ));
    assert_eq!(output, "keep");
}

#[test]
fn existing_output_counts_towards_the_limit_even_for_empty_expansion() {
    let regex = Regex::new("a").unwrap();
    let captures = regex.captures("a").unwrap();
    let mut output = String::from("keep");
    assert!(
        expand_replacement_bounded(&captures, "$missing", &mut output, 3, &CancelToken::new())
            .is_err()
    );
    assert_eq!(output, "keep");
}
