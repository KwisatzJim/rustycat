//! rustycat (rcat) — a colorized `cat`, inspired by ccat
//! https://github.com/owenthereal/ccat
//!
//! Reads one or more files (or stdin) and prints them to the terminal with
//! syntax highlighting, detected automatically from the file extension
//! (or forced with --language).

use clap::{Parser, ValueEnum};
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use syntect::util::as_24_bit_terminal_escaped;

mod viewer;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ColorChoice {
    Auto,
    Always,
    Never,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum PagingChoice {
    Auto,
    Always,
    Never,
}

enum Output {
    Stdout(io::BufWriter<io::Stdout>),
    Pager { stdin: ChildStdin, closed: bool },
}

impl Output {
    fn start(
        choice: PagingChoice,
        automatic_paging_available: bool,
        markdown_preview: bool,
    ) -> io::Result<(Self, Option<Child>)> {
        let should_page = match choice {
            PagingChoice::Auto => automatic_paging_available,
            PagingChoice::Always => true,
            PagingChoice::Never => false,
        };

        if should_page {
            let mut command = Command::new("less");
            command.args(["-R", "-F", "-X"]).stdin(Stdio::piped());
            if markdown_preview {
                // Rendered Markdown contains UTF-8 table borders and bullets.
                command.env("LESSCHARSET", "utf-8");
            }
            match command.spawn() {
                Ok(mut child) => {
                    if let Some(stdin) = child.stdin.take() {
                        return Ok((
                            Self::Pager {
                                stdin,
                                closed: false,
                            },
                            Some(child),
                        ));
                    }
                    stop_pager(&mut child);
                    return Err(io::Error::other("pager stdin was unavailable"));
                }
                Err(_) if matches!(choice, PagingChoice::Auto) => {}
                Err(error) => return Err(error),
            }
        }

        Ok((Self::Stdout(io::BufWriter::new(io::stdout())), None))
    }

    fn is_pager(&self) -> bool {
        matches!(self, Self::Pager { .. })
    }

    fn pager_closed(&self) -> bool {
        matches!(self, Self::Pager { closed: true, .. })
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stdout(stdout) => stdout.write(buf),
            Self::Pager { stdin, closed } => observe_pager_pipe(stdin.write(buf), closed),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stdout(stdout) => stdout.flush(),
            Self::Pager { stdin, closed } => observe_pager_pipe(stdin.flush(), closed),
        }
    }
}

fn observe_pager_pipe<T>(result: io::Result<T>, closed: &mut bool) -> io::Result<T> {
    if result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::BrokenPipe)
    {
        *closed = true;
    }
    result
}

fn stop_pager(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Default)]
struct RenderStatus(AtomicBool);

impl RenderStatus {
    fn fail(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn report(&self, message: impl std::fmt::Display) {
        self.fail();
        eprintln!("rcat: {message}");
    }

    fn report_output_error(&self, out: &Output, message: impl std::fmt::Display) {
        if !out.pager_closed() {
            self.report(message);
        }
    }

    fn exit_code(&self) -> ExitCode {
        if self.0.load(Ordering::Acquire) {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }
}

/// A colorized `cat`, written in Rust.
#[derive(Parser, Debug)]
#[command(name = "rcat", version, about, long_about = None)]
struct Args {
    /// Files to display. If omitted, reads from stdin.
    files: Vec<PathBuf>,

    /// Number all output lines
    #[arg(short = 'n', long)]
    number: bool,

    /// Render input as a Markdown preview
    #[arg(long, conflicts_with_all = ["plain", "number", "language"])]
    preview: bool,

    /// Open one Markdown file with Tab to toggle source and preview
    #[arg(long, conflicts_with_all = ["plain", "number", "language", "list_themes", "list_languages"])]
    interactive: bool,

    /// Force a specific language/syntax (e.g. "rust", "python", "yaml")
    #[arg(short = 'l', long)]
    language: Option<String>,

    /// Color theme to use
    #[arg(short = 't', long, default_value = "base16-ocean.dark")]
    theme: String,

    /// List available color themes and exit
    #[arg(long)]
    list_themes: bool,

    /// List supported languages and exit
    #[arg(long)]
    list_languages: bool,

    /// Disable colorized output, behave like plain `cat`
    #[arg(short = 'p', long, conflicts_with_all = ["force_color", "color"])]
    plain: bool,

    /// Always colorize, even when output is not a terminal (e.g. piped)
    #[arg(short = 'f', long = "force-color", conflicts_with = "color")]
    force_color: bool,

    /// When to use color: auto, always, or never
    #[arg(long, value_enum)]
    color: Option<ColorChoice>,

    /// When to use a pager: auto, always, or never
    #[arg(long, value_enum, default_value_t = PagingChoice::Auto)]
    paging: PagingChoice,
}

fn main() -> ExitCode {
    let args = Args::parse();

    let interactive_terminal =
        io::stdin().is_terminal() && io::stdout().is_terminal() && paging_terminal_is_usable();
    if args.interactive || automatic_markdown_viewer(&args, interactive_terminal) {
        let result = (|| {
            if args.files.len() != 1
                || !args.files[0].extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
                })
            {
                return Err(io::Error::other("--interactive requires one Markdown file"));
            }
            if !interactive_terminal {
                return Err(io::Error::other(
                    "--interactive requires an interactive terminal",
                ));
            }
            let markdown = std::fs::read_to_string(&args.files[0])?;
            let color = args.force_color
                || match args.color.unwrap_or(ColorChoice::Auto) {
                    ColorChoice::Always => true,
                    ColorChoice::Never => false,
                    ColorChoice::Auto => !no_color_requested(),
                };
            viewer::show(&markdown, args.preview, color)
        })();
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("rcat: {error}");
                ExitCode::FAILURE
            }
        };
    }

    let ss = SyntaxSet::load_defaults_newlines();
    let ts = ThemeSet::load_defaults();

    if args.list_themes {
        let mut names: Vec<&String> = ts.themes.keys().collect();
        names.sort();
        for name in names {
            println!("{name}");
        }
        return ExitCode::SUCCESS;
    }

    if args.list_languages {
        let mut names: Vec<String> = ss.syntaxes().iter().map(|s| s.name.clone()).collect();
        names.sort();
        names.dedup();
        for name in names {
            println!("{name}");
        }
        return ExitCode::SUCCESS;
    }

    let stdout_is_terminal = io::stdout().is_terminal();
    let terminal_supports_paging = stdout_is_terminal && paging_terminal_is_usable();
    let (mut out, pager) = match Output::start(args.paging, terminal_supports_paging, args.preview)
    {
        Ok(output) => output,
        Err(error) => {
            eprintln!("rcat: failed to start pager: {error}");
            return ExitCode::FAILURE;
        }
    };

    let Some(mut pager) = pager else {
        let status = RenderStatus::default();
        render_output(&args, &ss, &ts, stdout_is_terminal, &mut out, &status);
        return status.exit_code();
    };

    let finish_context = if args.preview && args.files.is_empty() {
        "failed to preview stdin"
    } else {
        "failed to finish output"
    };
    let status = Arc::new(RenderStatus::default());
    let worker_status = Arc::clone(&status);
    if let Err(error) = thread::Builder::new()
        .name("rcat-render".into())
        .spawn(move || {
            // Publish any processing failure before closing the pipe and letting the pager see EOF.
            if panic::catch_unwind(AssertUnwindSafe(|| {
                render_output(
                    &args,
                    &ss,
                    &ts,
                    stdout_is_terminal,
                    &mut out,
                    &worker_status,
                );
            }))
            .is_err()
            {
                worker_status.fail();
            }
        })
    {
        stop_pager(&mut pager);
        status.report(format_args!("failed to start pager output: {error}"));
        return status.exit_code();
    }

    // The renderer can be blocked reading stdin or a named pipe when the pager exits.
    // Waiting on the pager independently leaves that read behind when this process exits.
    match pager.wait() {
        Ok(exit) if !exit.success() => status.report(format_args!(
            "{finish_context}: pager exited with status {exit}"
        )),
        Err(error) => {
            stop_pager(&mut pager);
            status.report(format_args!("{finish_context}: {error}"));
        }
        Ok(_) => {}
    }
    status.exit_code()
}

fn render_output(
    args: &Args,
    ss: &SyntaxSet,
    ts: &ThemeSet,
    stdout_is_terminal: bool,
    out: &mut Output,
    status: &RenderStatus,
) {
    let color_choice = if args.plain {
        ColorChoice::Never
    } else if args.force_color {
        ColorChoice::Always
    } else {
        args.color.unwrap_or(ColorChoice::Auto)
    };
    let colorize = match color_choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => {
            (stdout_is_terminal || out.is_pager()) && !no_color_requested() && !terminal_is_dumb()
        }
    };

    let theme: Option<&Theme> = if colorize {
        match ts.themes.get(&args.theme) {
            Some(t) => Some(t),
            None => {
                eprintln!(
                    "rcat: unknown theme '{}', falling back to 'base16-ocean.dark'. Use --list-themes to see options.",
                    args.theme
                );
                ts.themes.get("base16-ocean.dark")
            }
        }
    } else {
        None
    };

    let mut line_number = 0;

    if args.files.is_empty() {
        let stdin = io::stdin();
        let mut input = stdin.lock();

        if args.preview {
            if let Err(error) =
                print_markdown_preview(&mut input, colorize, out).and_then(|()| out.flush())
            {
                status.report_output_error(out, format_args!("failed to preview stdin: {error}"));
            }
            return;
        }

        let result = if let Some(theme) = theme {
            let syntax = resolve_syntax(ss, None, args.language.as_deref());
            print_highlighted_content(
                &mut input,
                syntax,
                theme,
                ss,
                args.number,
                &mut line_number,
                out,
            )
        } else {
            print_plain_content(&mut input, args.number, &mut line_number, out)
        };
        if let Err(error) = result {
            status.report_output_error(out, format_args!("failed to process stdin: {error}"));
        } else if let Err(error) = out.flush() {
            status.report_output_error(out, format_args!("failed to finish output: {error}"));
        }
        return;
    }

    let multiple = args.files.len() > 1;
    for (i, path) in args.files.iter().enumerate() {
        let stdin = io::stdin();
        let is_stdin = path == Path::new("-");
        let mut input: Box<dyn BufRead> = if is_stdin {
            Box::new(stdin.lock())
        } else {
            match File::open(path) {
                Ok(file) => Box::new(BufReader::new(file)),
                Err(error) => {
                    status.report(format_args!("{}: {error}", path.display()));
                    continue;
                }
            }
        };

        if multiple {
            let label = if is_stdin {
                "standard input".to_string()
            } else {
                path.display().to_string()
            };
            let result = if colorize {
                writeln!(out, "\x1b[1;32m==> {label} <==\x1b[0m")
            } else {
                writeln!(out, "==> {label} <==")
            };
            if let Err(error) = result {
                status.report_output_error(out, format_args!("failed to write output: {error}"));
                return;
            }
        }

        let result = if args.preview {
            print_markdown_preview(&mut input, colorize, out)
        } else if let Some(theme) = theme {
            let syntax_path = (!is_stdin).then_some(path.as_path());
            let syntax = resolve_syntax(ss, syntax_path, args.language.as_deref());
            print_highlighted_content(
                &mut input,
                syntax,
                theme,
                ss,
                args.number,
                &mut line_number,
                out,
            )
        } else {
            print_plain_content(&mut input, args.number, &mut line_number, out)
        };
        if let Err(error) = result {
            status.report_output_error(out, format_args!("failed to write output: {error}"));
            return;
        }

        if multiple && i + 1 != args.files.len() {
            if let Err(error) = writeln!(out) {
                status.report_output_error(out, format_args!("failed to write output: {error}"));
                return;
            }
        }
    }

    if let Err(error) = out.flush() {
        status.report_output_error(out, format_args!("failed to finish output: {error}"));
    }
}

fn automatic_markdown_viewer(args: &Args, interactive_terminal: bool) -> bool {
    interactive_terminal
        && !matches!(args.paging, PagingChoice::Never)
        && !args.plain
        && !args.number
        && args.language.is_none()
        && !args.list_themes
        && !args.list_languages
        && args.files.len() == 1
        && args.files[0].extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
        })
}

fn no_color_requested() -> bool {
    env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

/// Preview explicitly requested Markdown using the existing output/pager path.
fn print_markdown_preview(
    input: &mut impl BufRead,
    colorize: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut markdown = String::new();
    input.read_to_string(&mut markdown)?;
    let skin = if colorize {
        termimad::MadSkin::default()
    } else {
        termimad::MadSkin::no_style()
    };
    let width = termimad::terminal_size().0 as usize;
    write!(out, "{}", skin.text(&markdown, Some(width.max(20))))
}

fn terminal_is_dumb() -> bool {
    env::var_os("TERM").is_some_and(|value| value == "dumb")
}

fn paging_terminal_is_usable() -> bool {
    env::var_os("TERM").is_some_and(|value| !value.is_empty() && value != "dumb")
}

/// Print bytes without changing their contents, optionally adding line numbers.
fn print_plain_content(
    input: &mut impl BufRead,
    number_lines: bool,
    line_number: &mut usize,
    out: &mut impl Write,
) -> io::Result<()> {
    if !number_lines {
        io::copy(input, out)?;
        return Ok(());
    }

    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        *line_number += 1;
        write!(out, "{:>6}\t", *line_number)?;
        out.write_all(&line)?;
        line.clear();
    }
    Ok(())
}

/// Pick a syntax definition: forced language > file extension/name > plain text.
fn resolve_syntax<'a>(
    ss: &'a SyntaxSet,
    path: Option<&Path>,
    forced_language: Option<&str>,
) -> &'a SyntaxReference {
    if let Some(lang) = forced_language {
        if let Some(syntax) = ss
            .find_syntax_by_token(lang)
            .or_else(|| ss.find_syntax_by_name(lang))
        {
            return syntax;
        }
        eprintln!("rcat: unknown language '{lang}', falling back to auto-detection");
    }

    if let Some(syntax) = path.and_then(|path| ss.find_syntax_for_file(path).ok().flatten()) {
        return syntax;
    }

    ss.find_syntax_plain_text()
}

/// Read and highlight one line at a time so large inputs use bounded memory.
fn print_highlighted_content(
    input: &mut impl BufRead,
    syntax: &SyntaxReference,
    theme: &Theme,
    ss: &SyntaxSet,
    number_lines: bool,
    line_number: &mut usize,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut bytes = Vec::new();

    while input.read_until(b'\n', &mut bytes)? != 0 {
        let line = std::str::from_utf8(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line_with_nl = format!("{line}\n");
        let ranges: Vec<(Style, &str)> = highlighter
            .highlight_line(&line_with_nl, ss)
            .unwrap_or_default();

        if number_lines {
            *line_number += 1;
            write!(out, "\x1b[38;5;244m{:>6}\x1b[0m\t", *line_number)?;
        }

        let escaped = as_24_bit_terminal_escaped(&ranges[..], false);
        let trimmed = escaped.trim_end_matches('\n');
        writeln!(out, "{trimmed}\x1b[0m")?;
        bytes.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_viewer_respects_terminal_and_output_options() {
        for extension in ["md", "MD", "markdown"] {
            let args = Args::parse_from(["rcat", &format!("file.{extension}")]);
            assert!(automatic_markdown_viewer(&args, true));
            assert!(!automatic_markdown_viewer(&args, false));
        }
        for argv in [
            vec!["rcat", "--paging=never", "file.md"],
            vec!["rcat", "--plain", "file.md"],
            vec!["rcat", "--number", "file.md"],
            vec!["rcat", "--language=rust", "file.md"],
            vec!["rcat", "--list-themes", "file.md"],
            vec!["rcat", "--list-languages", "file.md"],
            vec!["rcat", "file.md", "other.md"],
            vec!["rcat", "file.rs"],
            vec!["rcat", "-"],
            vec!["rcat"],
        ] {
            assert!(!automatic_markdown_viewer(&Args::parse_from(argv), true));
        }
    }
}
