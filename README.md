# SigmaOS-csplit

`csplit` — split a file into pieces by context.

A faithful reimplementation of the GNU `csplit` interface:

- Line-count and BRE regexp patterns (`/re/`, `%re%` with `+N`/`-N`
  offsets), `{n}` / `{*}` repeat counts.
- `-f` prefix, `-b`/`--suffix-format` sprintf-style suffixes,
  `-n`/`--digits`, `-s`/`--quiet`, `-z`/`--elide-empty-files`,
  `-k`/`--keep-files`, `--suppress-matched`.
- GNU-identical diagnostics and exit statuses, including
  `input disappeared`, `match not found`, and
  `line number out of range` paths.
- Hand-written POSIX BRE engine with GNU extensions
  (`\| \+ \? \{m,n\} \( \) \1-\9 \w \W \s \S \b \B
  \< \> \` \'`).

Differential-tested byte-for-byte (stdout, stderr, exit code, and
produced files) against GNU csplit 9.4.

Part of the SigmaOS multi-repository component ecosystem.

## Build & Test

```sh
cargo build
cargo test
```

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
