use pretty_assertions::assert_eq;
use sigmaos_csplit::{split_by_pattern, split_equal};

#[test]
fn splits_at_pattern() {
    let lines: Vec<String> = vec![
        "a".into(),
        "# start".into(),
        "b".into(),
        "# next".into(),
        "c".into(),
    ];
    let pieces = split_by_pattern(&lines, "/#/");
    assert_eq!(pieces.len(), 2);
    assert_eq!(
        pieces[0],
        vec!["a".to_string(), "# start".to_string(), "b".to_string()]
    );
}

#[test]
fn splits_equal() {
    let lines: Vec<String> = (1..=10).map(|i| i.to_string()).collect();
    assert_eq!(split_equal(&lines, 2).len(), 2);
}
