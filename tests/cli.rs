use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_TEMP_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let sequence = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rustycat-tests-{}-{sequence}", std::process::id()));
        fs::create_dir(&path).expect("create test directory");
        Self(path)
    }

    fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).expect("write test file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rcat() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rcat"))
}

#[test]
fn markdown_preview_formats_content_without_color_when_requested() {
    let temp = TempDir::new();
    let path = temp.file(
        "preview.md",
        b"# Heading\n\nA **bold** word.\n\n```\nlet x = 1;\n```\n",
    );
    let output = rcat()
        .args(["--preview", "--color=never", "--paging=never"])
        .arg(path)
        .output()
        .expect("run preview");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("UTF-8 preview");
    assert!(text.contains("Heading"));
    assert!(text.contains("A bold word."));
    assert!(text.contains("let x = 1;"));
    assert!(!text.contains("# Heading"));
    assert!(!text.contains("```"));
    assert!(!text.contains('\x1b'));
}

#[test]
fn plain_mode_preserves_file_bytes() {
    let temp = TempDir::new();

    for (name, contents) in [
        ("no-newline.txt", b"no final newline".as_slice()),
        ("crlf.txt", b"first\r\nsecond\r\n".as_slice()),
        ("binary.bin", &[0xff, 0xfe, 0x00, 0x80]),
    ] {
        let path = temp.file(name, contents);
        let output = rcat()
            .args(["--plain", path.to_str().expect("UTF-8 test path")])
            .output()
            .expect("run rcat");

        assert!(output.status.success(), "rcat failed for {name}");
        assert_eq!(output.stdout, contents, "rcat changed {name}");
    }
}

#[test]
fn plain_mode_preserves_stdin_bytes() {
    let contents = [0xff, 0xfe, b'a', b'\r', b'\n'];
    let mut child = rcat()
        .arg("--plain")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start rcat");

    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(&contents)
        .expect("write stdin");

    let output = child.wait_with_output().expect("wait for rcat");
    assert!(output.status.success());
    assert_eq!(output.stdout, contents);
}

#[test]
fn numbering_continues_across_files() {
    let temp = TempDir::new();
    let first = temp.file("first.txt", b"one\ntwo\n");
    let second = temp.file("second.txt", b"three\nfour");

    let output = rcat()
        .args([
            "--plain",
            "--number",
            first.to_str().expect("UTF-8 test path"),
            second.to_str().expect("UTF-8 test path"),
        ])
        .output()
        .expect("run rcat");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("text output");
    assert!(stdout.contains("     1\tone\n     2\ttwo\n"));
    assert!(stdout.contains("     3\tthree\n     4\tfour"));
}

#[test]
fn missing_file_sets_failure_status() {
    let temp = TempDir::new();
    let missing = temp.0.join("missing.txt");

    let output = rcat()
        .args(["--plain", missing.to_str().expect("UTF-8 test path")])
        .output()
        .expect("run rcat");

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing.txt"));
}

#[test]
fn dash_reads_stdin_between_files() {
    let temp = TempDir::new();
    let first = temp.file("first.txt", b"from file\n");
    let second = temp.file("second.txt", b"last file\n");
    let mut child = rcat()
        .args([
            "--plain",
            first.to_str().expect("UTF-8 test path"),
            "-",
            second.to_str().expect("UTF-8 test path"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start rcat");

    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"from stdin\n")
        .expect("write stdin");

    let output = child.wait_with_output().expect("wait for rcat");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("text output");
    assert!(stdout.contains("==> standard input <==\nfrom stdin\n"));
    assert!(stdout.find("from file").unwrap() < stdout.find("from stdin").unwrap());
    assert!(stdout.find("from stdin").unwrap() < stdout.find("last file").unwrap());
}

#[test]
fn color_option_controls_piped_output() {
    let temp = TempDir::new();
    let source = temp.file("example.rs", b"fn main() {}\n");

    let colored = rcat()
        .args([
            "--color",
            "always",
            source.to_str().expect("UTF-8 test path"),
        ])
        .output()
        .expect("run colored rcat");
    assert!(colored.status.success());
    assert!(colored.stdout.windows(2).any(|bytes| bytes == b"\x1b["));

    let plain = rcat()
        .args([
            "--color",
            "never",
            source.to_str().expect("UTF-8 test path"),
        ])
        .output()
        .expect("run plain rcat");
    assert!(plain.status.success());
    assert_eq!(plain.stdout, b"fn main() {}\n");
}

#[test]
fn automatic_paging_is_disabled_for_piped_output() {
    let temp = TempDir::new();
    let source = temp.file("example.txt", b"direct output\n");

    let output = rcat()
        .args(["--plain", source.to_str().expect("UTF-8 test path")])
        .env("PATH", "")
        .output()
        .expect("run rcat");

    assert!(output.status.success());
    assert_eq!(output.stdout, b"direct output\n");
}

#[test]
fn forced_paging_reports_a_missing_pager() {
    let temp = TempDir::new();
    let source = temp.file("example.txt", b"content\n");

    let output = rcat()
        .args([
            "--paging",
            "always",
            source.to_str().expect("UTF-8 test path"),
        ])
        .env("PATH", "")
        .output()
        .expect("run rcat");

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to start pager"));
}

#[cfg(unix)]
#[test]
fn markdown_preview_tells_pager_to_decode_utf8() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new();
    let source = temp.file(
        "table.md",
        b"| Flag | Description |\n|---|---|\n| -n | Number lines |\n",
    );
    let pager = temp.file(
        "less",
        b"#!/bin/sh\n[ \"$LESSCHARSET\" = utf-8 ] || exit 1\n/bin/cat\n",
    );
    fs::set_permissions(&pager, fs::Permissions::from_mode(0o755)).unwrap();
    let output = rcat()
        .args(["--preview", "--paging=always", "--color=never"])
        .arg(source)
        .env("PATH", &temp.0)
        .env("LC_ALL", "C")
        .env("LESSCHARSET", "ascii")
        .output()
        .expect("run preview with non-UTF-8 pager environment");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains('│'));
    assert!(text.contains("Number lines"));
}

#[cfg(unix)]
#[test]
fn forced_paging_sends_output_through_less() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new();
    let source = temp.file("example.txt", b"paged output\n");
    let pager = temp.file("less", b"#!/bin/sh\n/bin/cat\n");
    let mut permissions = fs::metadata(&pager).expect("pager metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&pager, permissions).expect("make pager executable");

    let output = rcat()
        .args([
            "--plain",
            "--paging",
            "always",
            source.to_str().expect("UTF-8 test path"),
        ])
        .env("PATH", &temp.0)
        .output()
        .expect("run rcat");

    assert!(output.status.success());
    assert_eq!(output.stdout, b"paged output\n");
}

#[cfg(unix)]
fn stub_pager(temp: &TempDir, script: &[u8]) -> Command {
    use std::os::unix::fs::PermissionsExt;

    let pager = temp.file("less", script);
    fs::set_permissions(pager, fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = rcat();
    command.arg("--paging=always").env("PATH", &temp.0);
    command
}

#[cfg(unix)]
fn output_with_idle_input(command: &mut Command) -> std::process::Output {
    use std::time::{Duration, Instant};

    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start rcat");
    // Keep the write end open until after rcat exits, even while waiting on its process.
    let input = child.stdin.take().expect("piped input");
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().expect("poll rcat").is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("rcat kept waiting on input after its pager exited");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(input);
    child.wait_with_output().expect("read rcat output")
}

#[cfg(unix)]
#[test]
fn successful_pager_exit_does_not_wait_for_idle_input() {
    let temp = TempDir::new();
    for args in [
        ["--plain"].as_slice(),
        ["--color=always", "-"].as_slice(),
        ["--preview", "--color=never"].as_slice(),
    ] {
        let mut command = stub_pager(&temp, b"#!/bin/sh\nexit 0\n");
        let output = output_with_idle_input(command.args(args));
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    }
}

#[cfg(unix)]
#[test]
fn failed_pager_exit_is_reported_with_idle_input() {
    let temp = TempDir::new();
    let mut command = stub_pager(&temp, b"#!/bin/sh\nexit 23\n");
    let output = output_with_idle_input(command.arg("--plain"));
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pager exited with status") && stderr.contains("23"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn pager_exit_preserves_an_earlier_missing_file_error() {
    let temp = TempDir::new();
    // Wait for the next input's heading. The preceding file open has already failed at that point.
    let mut command = stub_pager(&temp, b"#!/bin/sh\nIFS= read -r header || exit 6\nexit 0\n");
    let output = output_with_idle_input(
        command
            .arg("--plain")
            .arg(temp.0.join("missing.txt"))
            .arg("-"),
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing.txt"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("pager exited with status"));
}

#[cfg(unix)]
#[test]
fn successful_pager_does_not_mask_input_errors() {
    let temp = TempDir::new();
    let mut command = stub_pager(&temp, b"#!/bin/sh\n/bin/cat\n");
    let mut child = command
        .arg("--color=always")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start rcat");
    child.stdin.take().unwrap().write_all(b"\xff\n").unwrap();
    let output = child.wait_with_output().expect("read rcat output");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to process stdin"));
}

#[cfg(unix)]
#[test]
fn closed_pager_pipe_does_not_continue_to_later_files() {
    let temp = TempDir::new();
    let source = temp.file("large.txt", &vec![b'x'; 2 * 1024 * 1024]);
    let mut command = stub_pager(
        &temp,
        b"#!/bin/sh\nIFS= read -r header || exit 6\nexec 0<&-\n/bin/sleep 1\n",
    );
    let output = output_with_idle_input(
        command
            .arg("--plain")
            .arg(source)
            .arg(temp.0.join("must-not-open.txt")),
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}
