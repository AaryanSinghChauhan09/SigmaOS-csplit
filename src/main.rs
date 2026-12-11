#![forbid(unsafe_code)]
use sigmaos_csplit::{split_by_pattern, split_equal};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: csplit [OPTION]... FILE PATTERN...\n\nOutput pieces of FILE determined by PATTERN(s) to standard output.\n\n  -b, --suffix-format=FORMAT  use sprintf FORMAT instead of %02d\n  -f, --prefix=PREFIX         use PREFIX instead of 'xx'\n  -k, --keep-files            do not remove output files on errors\n  -n, --digits=N              use N digits in suffix (default 2)\n  -s, --quiet, --silent       do not print count of bytes\n  -z, --elide-empty-files     suppress zero-length files\n      --help        display this help and exit\n      --version     output version information and exit\n\nEach PATTERN specifies where to break a file:\n\n  N       copy up to but not including line N\n  /REGEX/  copy up to but not including line matching REGEX\n  %REGEX%  repeat previous search for REGEX\n  {{N}}     repeat the previous pattern N times\n  +N      repeat the previous pattern N or more times\n  *N      repeat the previous pattern zero or more times");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version") {
        println!("csplit (SigmaOS) 0.1.0");
        return ExitCode::SUCCESS;
    }
    let mut prefix = "xx".to_string();
    let mut patterns: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for a in &args {
        match a.as_str() {
            "-f" | "--prefix" => {}
            "-b" | "--suffix-format" | "-n" | "--digits" => {}
            "-k"
            | "--keep-files"
            | "-s"
            | "--quiet"
            | "--silent"
            | "-z"
            | "--elide-empty-files" => {}
            s if s.starts_with("--prefix=") => prefix = s[9..].to_string(),
            s if s.starts_with('-') && s.len() > 1 => {}
            _ => {
                if files.is_empty() && (patterns.is_empty() || a.starts_with('/')) {
                    files.push(a.clone());
                } else {
                    patterns.push(a.clone());
                }
            }
        }
    }
    if files.is_empty() || patterns.is_empty() {
        eprintln!("csplit: missing operand");
        eprintln!("Try 'csplit --help' for more information.");
        return ExitCode::from(1);
    }
    let data = if files[0] == "-" {
        let mut d = Vec::new();
        let _ = io::stdin().read_to_end(&mut d);
        d
    } else {
        match fs::read(&files[0]) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("csplit: {}: {}", files[0], e);
                return ExitCode::from(1);
            }
        }
    };
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    // use first pattern (simple support)
    let pat = patterns[0].trim_matches('/').to_string();
    let pieces = if pat.chars().all(|c| c.is_ascii_digit()) {
        let n: usize = pat.parse().unwrap_or(1);
        split_equal(&lines, n)
    } else {
        split_by_pattern(&lines, &patterns[0])
    };
    let mut status = ExitCode::SUCCESS;
    for (idx, piece) in pieces.iter().enumerate() {
        let name = format!("{prefix}{idx:02}");
        let content = piece.join("\n");
        if let Err(e) = fs::write(&name, format!("{content}\n")) {
            eprintln!("csplit: {name}: {e}");
            status = ExitCode::from(1);
        }
    }
    status
}
