// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for the SigmaOS `csplit` port (AAA pattern).
//!
//! Unit coverage of the BRE engine, pattern parsing, suffix formats,
//! and line splitting, plus binary-level differential tests asserting
//! byte-identical stdout/stderr/exit status and produced files vs GNU
//! `csplit`.

use pretty_assertions::assert_eq;
use sigmaos_csplit::{
    compile_bre, fmt_suffix, lquote, parse_patterns, split_lines, validate_suffix, Csplit,
    CsplitFatal, CsplitOpts,
};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn bre(pat: &str) -> sigmaos_csplit::Bre {
    compile_bre(pat.as_bytes()).unwrap()
}

fn is_match(pat: &str, text: &str) -> bool {
    bre(pat).is_match(text.as_bytes())
}

// ---------------------------------------------------------------------------
// BRE engine
// ---------------------------------------------------------------------------

#[test]
fn bre_literals_and_dot() {
    // Arrange & Act & Assert
    assert!(is_match("foo", "xfooy"));
    assert!(!is_match("foo", "bar"));
    assert!(is_match("f.o", "fxo"));
    assert!(!is_match("f.o", "fo"));
}

#[test]
fn bre_anchors() {
    // Arrange & Act & Assert
    assert!(is_match("^foo", "foobar"));
    assert!(!is_match("^foo", "xfoo"));
    assert!(is_match("foo$", "xfoo"));
    assert!(!is_match("foo$", "foox"));
    assert!(is_match("^foo$", "foo"));
}

#[test]
fn bre_classes_and_ranges() {
    // Arrange & Act & Assert
    assert!(is_match("[a-c]x", "bx"));
    assert!(!is_match("[a-c]x", "dx"));
    assert!(is_match("[^a-c]x", "dx"));
    assert!(is_match("[[:digit:]]", "5"));
    assert!(!is_match("[[:digit:]]", "x"));
}

#[test]
fn bre_repetitions() {
    // Arrange & Act & Assert
    assert!(is_match("a*", "b")); // empty match
    assert!(is_match("ab*c", "ac"));
    assert!(is_match("ab*c", "abbbc"));
    assert!(is_match("a\\+", "aaa"));
    assert!(!is_match("a\\+b", "b"));
    assert!(is_match("a\\?b", "b"));
    assert!(is_match("a\\{2\\}", "xaa"));
    assert!(!is_match("a\\{2\\}", "xa"));
    assert!(is_match("a\\{1,2\\}", "xaa"));
    assert!(is_match("a\\{,2\\}", "x")); // {0,2} matches empty
    assert!(is_match("a\\{2,\\}", "aaaa"));
}

#[test]
fn bre_groups_alternation_backrefs() {
    // Arrange & Act & Assert
    assert!(is_match("\\(foo\\|bar\\)", "xbarx"));
    assert!(is_match("\\(ab\\)\\1", "zabab"));
    assert!(!is_match("\\(ab\\)\\1", "zaba"));
}

#[test]
fn bre_gnu_operators() {
    // Arrange & Act & Assert
    assert!(is_match("\\<foo", "x foo"));
    assert!(is_match("foo\\>", "foo x"));
    assert!(is_match("\\w\\+", "abc"));
    assert!(!is_match("\\w+", "abc")); // '+' is literal in BRE
    assert!(is_match("\\w+", "ab+"));
    assert!(is_match("\\bfoo\\b", "a foo b"));
}

#[test]
fn bre_error_messages_match_gnu() {
    // Arrange & Act & Assert — re_compile_pattern strings
    assert_eq!(compile_bre(b"a\\)").unwrap_err(), "Unmatched ) or \\)");
    assert_eq!(compile_bre(b"\\(a").unwrap_err(), "Unmatched ( or \\(");
    assert_eq!(compile_bre(b"a\\{").unwrap_err(), "Unmatched \\{");
    assert_eq!(
        compile_bre(b"a\\{2,1\\}").unwrap_err(),
        "Invalid content of \\{\\}"
    );
    assert_eq!(
        compile_bre(b"a\\{40000\\}").unwrap_err(),
        "Regular expression too big"
    );
    assert_eq!(compile_bre(b"a\\1").unwrap_err(), "Invalid back reference");
    assert_eq!(
        compile_bre(b"[[:foo:]]").unwrap_err(),
        "Invalid character class name"
    );
    assert_eq!(compile_bre(b"a\\").unwrap_err(), "Trailing backslash");
    assert_eq!(compile_bre(b"[").unwrap_err(), "Invalid regular expression");
    // forward/self backrefs are invalid in GNU too
    assert_eq!(
        compile_bre(b"\\1\\(a\\)").unwrap_err(),
        "Invalid back reference"
    );
    // but a closed group is referenceable
    assert!(compile_bre(b"\\(a\\)\\1").is_ok());
}

#[test]
fn bre_leading_star_is_literal() {
    // Arrange — GNU treats '*' with no preceding expression as literal
    assert!(is_match("*", "a*b"));
    assert!(!is_match("*", "ab"));
    assert!(is_match("^*", "*x")); // anchor + literal '*'
}

#[test]
fn bre_empty_pattern_matches() {
    // Arrange & Act & Assert — "//" matches the first line
    assert!(is_match("", "anything"));
}

// ---------------------------------------------------------------------------
// Pattern parsing
// ---------------------------------------------------------------------------

fn pats(args: &[&str]) -> Result<sigmaos_csplit::Patterns, String> {
    let v: Vec<Vec<u8>> = args.iter().map(|s| s.as_bytes().to_vec()).collect();
    parse_patterns(&v, "csplit")
}

#[test]
fn parses_integer_patterns() {
    // Arrange & Act
    let p = pats(&["5", "10"]).unwrap();
    // Assert
    assert_eq!(p.controls.len(), 2);
    assert_eq!(p.controls[0].lines_required, 5);
    assert!(!p.controls[0].regexpr);
    assert!(p.warnings.is_empty());
}

#[test]
fn integer_edge_forms() {
    // Arrange & Act & Assert — xstrtoumax accepts ws, '+', leading zeros
    for a in ["+5", " 5", "05"] {
        let p = pats(&[a]).unwrap();
        assert_eq!(p.controls[0].lines_required, 5, "arg {a:?}");
    }
}

#[test]
fn pattern_errors() {
    // Arrange & Act & Assert
    assert!(pats(&["abc"]).unwrap_err().contains("invalid pattern"));
    assert!(pats(&["0"]).unwrap_err().contains("greater than zero"));
    assert!(pats(&["5", "3"])
        .unwrap_err()
        .contains("smaller than preceding"));
    assert!(pats(&["{2}"]).unwrap_err().contains("invalid pattern"));
    assert!(pats(&["99999999999999999999999"])
        .unwrap_err()
        .contains("invalid pattern"));
}

#[test]
fn same_line_number_warns_not_fails() {
    // Arrange & Act
    let p = pats(&["5", "5"]).unwrap();
    // Assert
    assert_eq!(p.warnings.len(), 1);
    assert!(p.warnings[0].contains("same as preceding"));
}

#[test]
fn regexp_patterns_and_offsets() {
    // Arrange & Act
    let p = pats(&["/foo/", "%bar%+2", "/baz/-1"]).unwrap();
    // Assert
    assert!(p.controls[0].regexpr && !p.controls[0].ignore);
    assert_eq!(p.controls[0].offset, 0);
    assert!(p.controls[1].ignore);
    assert_eq!(p.controls[1].offset, 2);
    assert_eq!(p.controls[2].offset, -1);
}

#[test]
fn regexp_arg_errors() {
    // Arrange & Act & Assert
    assert!(pats(&["/abc"]).unwrap_err().contains("closing delimiter"));
    assert!(pats(&["/a/+x"]).unwrap_err().contains("integer expected"));
    // GNU compiles empty ranges (RE_NO_EMPTY_RANGES off): valid, matches '\\'
    assert!(pats(&["/[z-a\\]/"]).is_ok());
    assert!(pats(&["/[z-a]/"]).is_ok());
    // strrchr: last delimiter wins, so /a/b/ has pattern "a/b"
    let p = pats(&["/a/b/"]).unwrap();
    assert!(p.controls[0].regexpr);
}

#[test]
fn repeat_counts() {
    // Arrange & Act
    let p = pats(&["5", "{2}", "/x/", "{*}"]).unwrap();
    // Assert
    assert_eq!(p.controls[0].repeat, 2);
    assert!(!p.controls[0].repeat_forever);
    assert!(p.controls[1].repeat_forever);
}

#[test]
fn repeat_count_errors() {
    // Arrange & Act & Assert
    assert!(pats(&["5", "{"]).unwrap_err().contains("'}' is required"));
    assert!(pats(&["5", "{x}"])
        .unwrap_err()
        .contains("integer required"));
    assert!(pats(&["5", "{*x}"])
        .unwrap_err()
        .contains("integer required"));
    // the truncated quote reproduces GNU's ‘{x’} quirk
    let e = pats(&["5", "{x}"]).unwrap_err();
    assert!(e.contains("‘{x’}"), "got: {e}");
}

// ---------------------------------------------------------------------------
// Suffix format
// ---------------------------------------------------------------------------

#[test]
fn suffix_validation() {
    // Arrange & Act & Assert
    assert!(validate_suffix(b".%d").is_ok());
    assert!(validate_suffix(b"%05d").is_ok());
    assert!(validate_suffix(b"%#x").is_ok());
    assert!(validate_suffix(b"a%%b%dc").is_ok());
    assert!(validate_suffix(b"abc")
        .unwrap_err()
        .contains("missing % conversion"));
    assert!(validate_suffix(b"%d%d").unwrap_err().contains("too many"));
    assert!(validate_suffix(b"%q")
        .unwrap_err()
        .contains("invalid conversion"));
    assert!(validate_suffix(b"%'o")
        .unwrap_err()
        .contains("invalid flags"));
    assert!(validate_suffix(b"%#d")
        .unwrap_err()
        .contains("invalid flags"));
    assert!(validate_suffix(b"% d")
        .unwrap_err()
        .contains("invalid conversion"));
}

#[test]
fn suffix_formatting() {
    // Arrange & Act & Assert — C sprintf semantics
    assert_eq!(fmt_suffix(b"%02d", 3), b"03");
    assert_eq!(fmt_suffix(b"%d", 12), b"12");
    assert_eq!(fmt_suffix(b".%d.", 7), b".7.");
    assert_eq!(fmt_suffix(b"%#x", 1), b"0x1");
    assert_eq!(fmt_suffix(b"%#x", 0), b"0");
    assert_eq!(fmt_suffix(b"%#o", 8), b"010");
    assert_eq!(fmt_suffix(b"%5.2d|", 0), b"   00|");
    assert_eq!(fmt_suffix(b"%-8d|", 0), b"0       |");
    assert_eq!(fmt_suffix(b"%08d", 42), b"00000042");
    assert_eq!(fmt_suffix(b"a%%b%dc", 5), b"a%b5c");
    assert_eq!(fmt_suffix(b"pre%04dpost", 1), b"pre0001post");
}

#[test]
fn lquote_escapes_like_gnu() {
    // Arrange & Act & Assert
    assert_eq!(lquote(b"abc"), "‘abc’");
    assert_eq!(lquote(b"a\\b"), "‘a\\\\b’");
    assert_eq!(lquote(b"a\tb"), "‘a\\tb’");
    assert_eq!(lquote(&[0x01]), "‘\\001’");
    assert_eq!(lquote(b"a b"), "‘a b’");
}

// ---------------------------------------------------------------------------
// Line splitting + engine smoke tests
// ---------------------------------------------------------------------------

#[test]
fn split_lines_includes_newlines() {
    // Arrange & Act & Assert
    assert_eq!(split_lines(b"a\nb\n"), vec![(0, 2), (2, 2)]);
    assert_eq!(split_lines(b"a\nb"), vec![(0, 2), (2, 1)]);
    assert_eq!(split_lines(b""), vec![]);
    assert_eq!(split_lines(b"\n"), vec![(0, 1)]);
}

#[test]
fn engine_line_count_split() {
    // Arrange
    let data = b"l1\nl2\nl3\nl4\nl5\n";
    let opts = CsplitOpts::default();
    let args: Vec<Vec<u8>> = vec![b"3".to_vec()];
    let controls = parse_patterns(&args, "csplit").unwrap().controls;
    let dir = std::env::temp_dir().join(format!("csplit-eng-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cs = Csplit::new(data, &opts, "csplit", &dir);
    let mut out = Vec::new();
    let mut err = Vec::new();
    // Act
    let r = cs.split_file(&controls, &args, &mut out, &mut err);
    // Assert
    assert!(matches!(r, Ok(())));
    assert_eq!(out, b"6\n9\n");
    assert_eq!(std::fs::read(dir.join("xx00")).unwrap(), b"l1\nl2\n");
    assert_eq!(std::fs::read(dir.join("xx01")).unwrap(), b"l3\nl4\nl5\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn engine_regexp_split_and_ignore() {
    // Arrange
    let data = b"a1\nb2\nc3\nd4\n";
    let opts = CsplitOpts::default();
    let args: Vec<Vec<u8>> = vec![b"/c/".to_vec(), b"%d%".to_vec()];
    let controls = parse_patterns(&args, "csplit").unwrap().controls;
    let dir = std::env::temp_dir().join(format!("csplit-eng2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cs = Csplit::new(data, &opts, "csplit", &dir);
    let mut out = Vec::new();
    let mut err = Vec::new();
    // Act
    let r = cs.split_file(&controls, &args, &mut out, &mut err);
    // Assert — /c/ cuts before line3; %d% skips to before line4
    assert!(matches!(r, Ok(())));
    assert_eq!(std::fs::read(dir.join("xx00")).unwrap(), b"a1\nb2\n");
    // %d% discards through the 'd4' match; remainder lands in xx01
    assert_eq!(std::fs::read(dir.join("xx01")).unwrap(), b"d4\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn engine_match_not_found_is_fatal() {
    // Arrange
    let data = b"a\nb\n";
    let opts = CsplitOpts::default();
    let args: Vec<Vec<u8>> = vec![b"/zzz/".to_vec()];
    let controls = parse_patterns(&args, "csplit").unwrap().controls;
    let dir = std::env::temp_dir().join(format!("csplit-eng3-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cs = Csplit::new(data, &opts, "csplit", &dir);
    let mut out = Vec::new();
    let mut err = Vec::new();
    // Act
    let r = cs.split_file(&controls, &args, &mut out, &mut err);
    // Assert — files cleaned up, count still printed
    assert!(matches!(r, Err(CsplitFatal::Fatal(None))));
    assert_eq!(out, b"4\n");
    assert!(err.windows(6).any(|w| w == b"match "));
    assert!(!dir.join("xx00").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Binary-level differential tests vs GNU csplit
// ---------------------------------------------------------------------------

fn csplit_shim_dir(gnu: bool) -> std::path::PathBuf {
    static OURS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    static GNU: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let slot = if gnu { &GNU } else { &OURS };
    slot.get_or_init(|| {
        let tag = if gnu { "gnu" } else { "sigmaos" };
        let dir =
            std::env::temp_dir().join(format!("sigmaos-csplit-{tag}-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("csplit");
        let _ = std::fs::remove_file(&link);
        let target = if gnu {
            "/usr/bin/csplit"
        } else {
            env!("CARGO_BIN_EXE_csplit")
        };
        std::os::unix::fs::symlink(target, &link).unwrap();
        dir
    })
    .clone()
}

struct RunResult {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    files: Vec<(String, Vec<u8>)>,
}

fn run_csplit(shim: &Path, args: &[&str], dir: &Path, input: &[u8]) -> RunResult {
    let mut child = Command::new("csplit")
        .args(args)
        .current_dir(dir)
        .env("PATH", format!("{}:/usr/bin:/bin", shim.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if name == "in.txt" {
                return None;
            }
            std::fs::read(e.path()).ok().map(|c| (name, c))
        })
        .collect();
    files.sort();
    RunResult {
        code: out.status.code(),
        stdout: out.stdout,
        stderr: out.stderr,
        files,
    }
}

fn assert_same(args: &[&str], gnu_dir: &Path, our_dir: &Path, input: &[u8]) {
    let gnu = run_csplit(&csplit_shim_dir(true), args, gnu_dir, input);
    let ours = run_csplit(&csplit_shim_dir(false), args, our_dir, input);
    assert_eq!(
        ours.code, gnu.code,
        "exit code differs for {args:?}: ours={:?} gnu={:?}",
        ours.code, gnu.code
    );
    assert_eq!(
        ours.stdout,
        gnu.stdout,
        "stdout differs for {args:?}\ngnu: {:?}\nours: {:?}",
        String::from_utf8_lossy(&gnu.stdout),
        String::from_utf8_lossy(&ours.stdout)
    );
    assert_eq!(
        ours.stderr,
        gnu.stderr,
        "stderr differs for {args:?}\ngnu: {:?}\nours: {:?}",
        String::from_utf8_lossy(&gnu.stderr),
        String::from_utf8_lossy(&ours.stderr)
    );
    assert_eq!(ours.files, gnu.files, "produced files differ for {args:?}");
}

#[test]
fn binary_matches_gnu_matrix() {
    let base = std::env::temp_dir().join(format!("sigmaos-csplit-test-{}", std::process::id()));
    let gnu_dir = base.join("g");
    let our_dir = base.join("s");
    std::fs::create_dir_all(&gnu_dir).unwrap();
    std::fs::create_dir_all(&our_dir).unwrap();

    let ten = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
    let mixed = "foo bar\nbaz qux\nhello\nworld foo\n123 abc\nEND\n";
    for d in [&gnu_dir, &our_dir] {
        std::fs::write(d.join("in.txt"), ten).unwrap();
        std::fs::write(d.join("mixed.txt"), mixed).unwrap();
        std::fs::write(d.join("empty.txt"), "").unwrap();
        std::fs::write(d.join("notrail.txt"), "a\nb\nc").unwrap();
        std::fs::write(d.join("one.txt"), "only\n").unwrap();
    }

    let cases: &[&[&str]] = &[
        &["in.txt", "4"],
        &["in.txt", "4", "8"],
        &["in.txt", "4", "4", "6"],
        &["in.txt", "/l5/"],
        &["in.txt", "/l5/+2"],
        &["in.txt", "/l5/-2"],
        &["in.txt", "%l5%"],
        &["in.txt", "%l5%+1"],
        &["in.txt", "%l5%-1"],
        &["in.txt", "%l5%+2", "3"],
        &["in.txt", "/l[0-9]/", "{2}"],
        &["in.txt", "/l[13579]$/", "{3}"],
        &["in.txt", "/zzz/"],
        &["in.txt", "100"],
        &["in.txt", "/l5/", "3"],
        &["in.txt", "4", "{2}"],
        &["in.txt", "/l5/", "{*}"],
        &["in.txt", "3", "{*}"],
        &["in.txt", "//"],
        &["in.txt", "/l5$/", "{*}"],
        &["in.txt", "/^l/", "{*}"],
        &["in.txt", "10"],
        &["in.txt", "10", "10"],
        &["in.txt", "9", "10"],
        &["mixed.txt", "/foo/"],
        &["mixed.txt", "/foo/+1"],
        &["mixed.txt", "%foo%"],
        &["mixed.txt", "/\\(foo\\|bar\\)/"],
        &["mixed.txt", "/[[:alpha:]][[:alpha:]][[:alpha:]]/"],
        &["mixed.txt", "/123/"],
        &["mixed.txt", "3", "5"],
        &["empty.txt", "5"],
        &["empty.txt", "/x/"],
        &["notrail.txt", "2"],
        &["notrail.txt", "/b/"],
        &["one.txt", "1"],
        &["one.txt", "2"],
        &["in.txt", "4", "--", "8"],
        &["-s", "in.txt", "4", "8"],
        &["-q", "in.txt", "4"],
        &["-z", "in.txt", "4", "4", "6"],
        &["-k", "in.txt", "/zzz/"],
        &["--suppress-matched", "in.txt", "/l[2468]/"],
        &["--suppress-matched", "in.txt", "4", "{2}"],
        &["--elide-empty-files", "in.txt", "4", "5", "6"],
        &["-n", "1", "in.txt", "4"],
        &["-n", "4", "in.txt", "4"],
        &["-n", "0", "in.txt", "4"],
        &["-f", "P", "in.txt", "4"],
        &["-b", ".%d", "in.txt", "4"],
        &["-b", "x%03d", "in.txt", "4"],
        &["-b", "pre%04dpost", "-f", "Q", "in.txt", "4"],
        &["--digits=3", "in.txt", "4"],
        &["--prefix=P", "--suffix-format=.%%d", "in.txt", "4"],
        &["--quiet", "in.txt", "4"],
        &["--silent", "in.txt", "4"],
        &["--keep-files", "in.txt", "/zzz/"],
        &["--s", "in.txt", "4"],        // ambiguous long option
        &["--dig", "2", "in.txt", "4"], // unique abbreviation
        &["-x", "in.txt", "4"],
        &["--bogus"],
        &["--suppress-matched=x", "in.txt", "/l5/"],
        &["in.txt"], // missing pattern
        &["nonexistent", "5"],
        &["in.txt", "abc"],
        &["in.txt", "0"],
        &["in.txt", "5", "3"],
        &["in.txt", "5", "5"],
        &["in.txt", "/abc"],
        &["in.txt", "5", "{"],
        &["in.txt", "5", "{x}"],
        &["in.txt", "5", "{*"],
        &["in.txt", "/a/{2"],
        &["in.txt", "{2}", "5"],
        &["in.txt", "/a\\)*/"],
        &["in.txt", "/[z-a]/"],
        &["in.txt", "/a\\{2,1\\}/"],
        &["in.txt", "/a\\{/"],
        &["in.txt", "/a\\{99999999999999999999\\}/"],
        &["in.txt", "/\\(a/"],
        &["in.txt", "/a\\1/"],
        &["in.txt", "/[[:foo:]]/"],
        &["in.txt", "/a**/"],
        &["in.txt", "/a\\|*/"],
        &["in.txt", "/^*/"],
        &["in.txt", "/a\\{,\\}/"],
        &["in.txt", "/a\\{2,x\\}/"],
        &["in.txt", "/a\\{40000\\}/"],
        &["in.txt", "/a\\{32768\\}/"],
        &["in.txt", "/\\1\\(a\\)/"],
        &["in.txt", "-5"],
        &["-n", "-1", "in.txt", "5"],
        &["-n", "abc", "in.txt", "5"],
        &["-n", "5x", "in.txt", "5"],
        &["-n", "2147483648", "in.txt", "5"],
        &["-b", "%q", "in.txt", "5"],
        &["-b", "abc", "in.txt", "5"],
        &["-b", "%d%d", "in.txt", "5"],
        &["-b", "%'d", "in.txt", "5"],
        &["-b", "%'o", "in.txt", "5"],
        &["-b", "%+d", "in.txt", "5"],
        &["-b", "% d", "in.txt", "5"],
        &["-f", "/nonexistent-dir/x", "in.txt", "5"],
        &["--help"],
        &["--version"],
        &["--hel"],
        &["in.txt", "/l5/", "/l5/"],
        &["in.txt", "%l1%", "/l9/"],
        &["in.txt", "/e/+1", "5"], // input disappeared path needs 5-line file? uses in.txt
        &["mixed.txt", "/foo/+1", "2"],
    ];
    for args in cases {
        // reset output dirs between cases
        for d in [&gnu_dir, &our_dir] {
            for e in std::fs::read_dir(d).unwrap() {
                let p = e.unwrap().path();
                if p.file_name().unwrap() != "in.txt"
                    && p.file_name().unwrap() != "mixed.txt"
                    && p.file_name().unwrap() != "empty.txt"
                    && p.file_name().unwrap() != "notrail.txt"
                    && p.file_name().unwrap() != "one.txt"
                {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        assert_same(args, &gnu_dir, &our_dir, b"");
    }

    // stdin cases
    for args in [&["-"][..], &[][..], &["--", "-"][..]] {
        assert_same(args, &gnu_dir, &our_dir, b"a1\nb2\nc3\nd4\n");
    }

    let _ = std::fs::remove_dir_all(&base);
}
