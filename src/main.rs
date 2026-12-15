// SPDX-License-Identifier: GPL-3.0-or-later
//! csplit — split a file into sections determined by context lines.

#![forbid(unsafe_code)]

use sigmaos_csplit::{
    aquote, lquote, os_err, parse_patterns, validate_suffix, Csplit, CsplitFatal, CsplitOpts,
};
use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::ExitCode;

const HELP: &str = r#"Usage: csplit [OPTION]... FILE PATTERN...
Output pieces of FILE separated by PATTERN(s) to files 'xx00', 'xx01', ...,
and output byte counts of each piece to standard output.

Read standard input if FILE is -

Mandatory arguments to long options are mandatory for short options too.
  -b, --suffix-format=FORMAT  use sprintf FORMAT instead of %02d
  -f, --prefix=PREFIX        use PREFIX instead of 'xx'
  -k, --keep-files           do not remove output files on errors
      --suppress-matched     suppress the lines matching PATTERN
  -n, --digits=DIGITS        use specified number of digits instead of 2
  -s, --quiet, --silent      do not print counts of output file sizes
  -z, --elide-empty-files    suppress empty output files
      --help        display this help and exit
      --version     output version information and exit

Each PATTERN may be:
  INTEGER            copy up to but not including specified line number
  /REGEXP/[OFFSET]   copy up to but not including a matching line
  %REGEXP%[OFFSET]   skip to, but not including a matching line
  {INTEGER}          repeat the previous pattern specified number of times
  {*}                repeat the previous pattern as many times as possible

A line OFFSET is an integer optionally preceded by '+' or '-'

GNU coreutils online help: <https://www.gnu.org/software/coreutils/>
Full documentation <https://www.gnu.org/software/coreutils/csplit>
or available locally via: info '(coreutils) csplit invocation'
"#;

const VERSION: &str = "csplit (GNU coreutils) 9.4\n\
Copyright (C) 2023 Free Software Foundation, Inc.\n\
License GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\n\
This is free software: you are free to change and redistribute it.\n\
There is NO WARRANTY, to the extent permitted by law.\n\
\n\
Written by Stuart Kemp and David MacKenzie.\n";

fn prog() -> String {
    env::args_os()
        .next()
        .and_then(|a| {
            Path::new(&a)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "csplit".into())
}

fn usage_fail(prog: &str) -> ExitCode {
    let _ = writeln!(io::stderr(), "Try '{} --help' for more information.", prog);
    ExitCode::from(1)
}

/// getopt_long emulation for csplit.
/// Options: f:b:kn:sqz plus long options; permutes operands.
/// Returns (opts, operands) or exits.
struct Parsed {
    opts: CsplitOpts,
    file: Vec<u8>,
    patterns: Vec<Vec<u8>>,
}

fn parse_args() -> Result<Parsed, ExitCode> {
    let prog = prog();
    let argv: Vec<OsString> = env::args_os().skip(1).collect();
    let argv: Vec<Vec<u8>> = argv.into_iter().map(OsStringExt::into_vec).collect();

    let mut opts = CsplitOpts::default();
    let mut operands: Vec<Vec<u8>> = Vec::new();
    let mut i = 0;
    let mut no_more_opts = false;

    // long options table: (name, has_arg, short_char or None for long-only)
    const LONGS: &[(&str, bool, Option<u8>)] = &[
        ("digits", true, Some(b'n')),
        ("quiet", false, Some(b'q')),
        ("silent", false, Some(b's')),
        ("keep-files", false, Some(b'k')),
        ("elide-empty-files", false, Some(b'z')),
        ("prefix", true, Some(b'f')),
        ("suffix-format", true, Some(b'b')),
        ("suppress-matched", false, None),
        ("help", false, Some(0)),
        ("version", false, Some(1)),
    ];

    macro_rules! opt_err {
        ($($t:tt)*) => {{
            let _ = writeln!(io::stderr(), "{}: {}", prog, format!($($t)*));
            return Err(usage_fail(&prog));
        }};
    }

    while i < argv.len() {
        let arg = &argv[i];
        if no_more_opts || arg.is_empty() || arg[0] != b'-' || arg.as_slice() == b"-" {
            operands.push(arg.clone());
            i += 1;
            continue;
        }
        if arg.as_slice() == b"--" {
            no_more_opts = true;
            i += 1;
            continue;
        }
        if arg.starts_with(b"--") {
            let body = &arg[2..];
            let (name, inline_val) = match body.iter().position(|&c| c == b'=') {
                Some(p) => (&body[..p], Some(body[p + 1..].to_vec())),
                None => (body, None),
            };
            let name_s = String::from_utf8_lossy(name).into_owned();
            // unique-prefix match
            let matches: Vec<_> = LONGS
                .iter()
                .filter(|(n, _, _)| n.as_bytes().starts_with(name))
                .collect();
            let (lname, has_arg, kind) = match matches.len() {
                0 => opt_err!("unrecognized option '--{}'", name_s),
                1 => matches[0],
                _ => {
                    let poss = matches
                        .iter()
                        .map(|(n, _, _)| format!("'--{}'", n))
                        .collect::<Vec<_>>()
                        .join(" ");
                    opt_err!(
                        "option '--{}' is ambiguous; possibilities: {}",
                        name_s,
                        poss
                    );
                }
            };
            let _ = lname;
            // fetch argument
            let mut val: Option<Vec<u8>> = inline_val;
            if *has_arg && val.is_none() {
                i += 1;
                if i >= argv.len() {
                    opt_err!("option '--{}' requires an argument", name_s);
                }
                val = Some(argv[i].clone());
            }
            if !*has_arg && val.is_some() {
                opt_err!("option '--{}' doesn't allow an argument", name_s);
            }
            match kind {
                Some(b'f') => opts.prefix = val.unwrap(),
                Some(b'b') => {
                    let v = val.unwrap();
                    if let Err(m) = validate_suffix(&v) {
                        let _ = writeln!(io::stderr(), "{}: {}", prog, m);
                        return Err(ExitCode::from(1));
                    }
                    opts.suffix = Some(v);
                }
                Some(b'n') => {
                    let v = val.unwrap();
                    match parse_digits(&v) {
                        Ok(d) => opts.digits = d,
                        Err(msg) => {
                            let _ = writeln!(io::stderr(), "{}: {}", prog, msg);
                            return Err(ExitCode::from(1));
                        }
                    }
                }
                Some(b'k') => opts.keep_files = true,
                Some(b'q') | Some(b's') => opts.suppress_count = true,
                Some(b'z') => opts.elide_empty = true,
                Some(0) => {
                    print!("{}", with_translation_line(HELP));
                    return Err(ExitCode::SUCCESS);
                }
                Some(1) => {
                    print!("{}", VERSION);
                    return Err(ExitCode::SUCCESS);
                }
                None => opts.suppress_matched = true,
                _ => unreachable!(),
            }
            i += 1;
            continue;
        }
        // short option cluster: f:b:kn:sqz
        let cluster = &arg[1..];
        let mut j = 0;
        while j < cluster.len() {
            let c = cluster[j];
            match c {
                b'f' | b'b' | b'n' => {
                    // argument: rest of cluster or next argv
                    let v = if j + 1 < cluster.len() {
                        cluster[j + 1..].to_vec()
                    } else {
                        i += 1;
                        if i >= argv.len() {
                            opt_err!("option requires an argument -- '{}'", c as char);
                        }
                        argv[i].clone()
                    };
                    match c {
                        b'f' => opts.prefix = v,
                        b'b' => {
                            if let Err(m) = validate_suffix(&v) {
                                let _ = writeln!(io::stderr(), "{}: {}", prog, m);
                                return Err(ExitCode::from(1));
                            }
                            opts.suffix = Some(v);
                        }
                        _ => match parse_digits(&v) {
                            Ok(d) => opts.digits = d,
                            Err(msg) => {
                                let _ = writeln!(io::stderr(), "{}: {}", prog, msg);
                                return Err(ExitCode::from(1));
                            }
                        },
                    }
                    j = cluster.len();
                }
                b'k' => {
                    opts.keep_files = true;
                    j += 1;
                }
                b'q' | b's' => {
                    opts.suppress_count = true;
                    j += 1;
                }
                b'z' => {
                    opts.elide_empty = true;
                    j += 1;
                }
                _ => opt_err!("invalid option -- '{}'", c as char),
            }
        }
        i += 1;
    }

    if operands.len() < 2 {
        if operands.is_empty() {
            let _ = writeln!(io::stderr(), "{}: missing operand", prog);
        } else {
            let _ = writeln!(
                io::stderr(),
                "{}: missing operand after {}",
                prog,
                lquote(&operands[operands.len() - 1])
            );
        }
        return Err(usage_fail(&prog));
    }

    Ok(Parsed {
        opts,
        file: operands.remove(0),
        patterns: operands,
    })
}

/// xdectoimax(arg, 0, INT_MAX, "", "invalid number", 0).
fn parse_digits(arg: &[u8]) -> Result<usize, String> {
    // strtoimax-like parse: leading ws, sign, digits, full consumption
    let mut i = 0;
    while i < arg.len() && arg[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut neg = false;
    if i < arg.len() && (arg[i] == b'+' || arg[i] == b'-') {
        neg = arg[i] == b'-';
        i += 1;
    }
    let mut v: i128 = 0;
    let mut digits = 0;
    while i < arg.len() && arg[i].is_ascii_digit() {
        v = v * 10 + i128::from(arg[i] - b'0');
        if v > i128::from(i64::MAX) {
            v = i128::from(i64::MAX) + 1;
        }
        digits += 1;
        i += 1;
    }
    let quoted = format!("‘{}’", String::from_utf8_lossy(arg));
    if digits == 0 || i != arg.len() {
        return Err(format!("invalid number: {}", quoted));
    }
    if neg {
        v = -v;
    }
    if v < 0 {
        return Err(format!(
            "invalid number: {}: Numerical result out of range",
            quoted
        ));
    }
    if v > i128::from(i32::MAX) {
        return Err(format!(
            "invalid number: {}: Value too large for defined data type",
            quoted
        ));
    }
    Ok(v as usize)
}

/// Whether the resolved LC_MESSAGES locale name starts with "en_", which
/// suppresses the translation-bugs line in GNU --help output
/// (coreutils emit_ancillary_info). LC_ALL > LC_MESSAGES > LANG; an
/// "en_*" locale that is not installed resolves to "C" instead.
fn lc_messages_is_en() -> bool {
    let candidate = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| "C".to_string());
    candidate.starts_with("en_") && locale_installed(&candidate)
}

fn locale_installed(name: &str) -> bool {
    use std::sync::OnceLock;
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        std::process::Command::new("locale")
            .arg("-a")
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    });
    let want = split_locale(name);
    list.iter()
        .map(|e| split_locale(e.trim()))
        .any(|(l, c)| l == want.0 && c == want.1)
}

fn split_locale(name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((l, c)) => (l.to_string(), normalize_codeset(c)),
        None => (name.to_string(), String::new()),
    }
}

fn normalize_codeset(codeset: &str) -> String {
    codeset
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Insert the translation-bugs line after the online-help footer when
/// the locale calls for it, mirroring coreutils emit_ancillary_info().
fn with_translation_line(help: &str) -> String {
    if lc_messages_is_en() {
        return help.to_string();
    }
    const ANCHOR: &str = "GNU coreutils online help: <https://www.gnu.org/software/coreutils/>\n";
    help.replacen(
        ANCHOR,
        &format!("{ANCHOR}Report any translation bugs to <https://translationproject.org/team/>\n"),
        1,
    )
}

fn main() -> ExitCode {
    let prog = prog();
    let parsed = match parse_args() {
        Ok(p) => p,
        Err(code) => return code,
    };

    // read input: "-" → stdin, else open file
    let data: Vec<u8> = if parsed.file == b"-" {
        let mut buf = Vec::new();
        if let Err(e) = io::stdin().lock().read_to_end(&mut buf) {
            let _ = writeln!(io::stderr(), "{}: read error: {}", prog, os_err(&e));
            return ExitCode::from(1);
        }
        buf
    } else {
        match std::fs::File::open(std::ffi::OsStr::from_bytes(&parsed.file)) {
            Ok(mut f) => {
                let mut buf = Vec::new();
                match f.read_to_end(&mut buf) {
                    Ok(_) => buf,
                    Err(e) => {
                        let _ = writeln!(io::stderr(), "{}: read error: {}", prog, os_err(&e));
                        return ExitCode::from(1);
                    }
                }
            }
            Err(e) => {
                let _ = writeln!(
                    io::stderr(),
                    "{}: cannot open {} for reading: {}",
                    prog,
                    aquote(&parsed.file),
                    os_err(&e)
                );
                return ExitCode::from(1);
            }
        }
    };

    // parse patterns
    let patterns = match parse_patterns(&parsed.patterns, &prog) {
        Ok(p) => p,
        Err(msg) => {
            let _ = writeln!(io::stderr(), "{}", msg);
            return ExitCode::from(1);
        }
    };
    for w in &patterns.warnings {
        let _ = writeln!(io::stderr(), "{}", w);
    }

    // split
    let mut cs = Csplit::new(&data, &parsed.opts, &prog, Path::new("."));
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut err = io::stderr().lock();
    let result = cs.split_file(&patterns.controls, &parsed.patterns, &mut out, &mut err);
    let _ = out.flush();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(CsplitFatal::ExitZero) => ExitCode::SUCCESS,
        Err(CsplitFatal::Fatal(Some(msg))) => {
            let _ = writeln!(io::stderr(), "{}", msg);
            ExitCode::from(1)
        }
        Err(CsplitFatal::Fatal(None)) => ExitCode::from(1),
        Err(CsplitFatal::Disappeared) => {
            let _ = writeln!(io::stderr(), "{}: input disappeared", prog);
            ExitCode::from(1)
        }
    }
}
