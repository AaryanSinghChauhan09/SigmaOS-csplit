//! csplit — split a file into pieces by context.
#![forbid(unsafe_code)]

/// Split lines at each occurrence of pattern (literal or /regex/).
/// Returns pieces; each piece is lines before each match (match starts new piece? GNU: match line goes to next piece).
pub fn split_by_pattern(lines: &[String], pattern: &str) -> Vec<Vec<String>> {
    let needle = pattern.trim_matches('/');
    let mut pieces = Vec::new();
    let mut cur = Vec::new();
    for line in lines {
        if line.contains(needle) {
            if !cur.is_empty() {
                pieces.push(std::mem::take(&mut cur));
            }
            cur.push(line.clone());
        } else {
            cur.push(line.clone());
        }
    }
    if !cur.is_empty() {
        pieces.push(cur);
    }
    pieces
}

/// Split into n roughly equal pieces by lines.
pub fn split_equal(lines: &[String], n: usize) -> Vec<Vec<String>> {
    if n == 0 || lines.is_empty() {
        return vec![lines.to_vec()];
    }
    let per = lines.len().div_ceil(n);
    lines.chunks(per).map(|c| c.to_vec()).collect()
}
