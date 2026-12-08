use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

use tempfile::tempdir;

fn run_pvf(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pvf"))
        .args(args)
        .output()
        .expect("pvf binary should execute")
}

fn run_pvf_with_stdin(args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pvf"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("pvf binary should spawn");
    if let Some(mut stdin) = child.stdin.take()
        && let Err(err) = stdin.write_all(stdin_bytes)
    {
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::BrokenPipe,
            "unexpected error writing stdin bytes: {err}"
        );
    }
    child
        .wait_with_output()
        .expect("pvf binary should complete")
}

fn minimal_pdf_bytes() -> Vec<u8> {
    let stream = "BT /F1 14 Tf 36 260 Td (hello) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".to_string(),
        format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ),
    ];

    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0_usize];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref_start = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    bytes.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_start
        )
        .as_bytes(),
    );
    bytes
}

#[test]
fn help_and_version_flags_succeed() {
    let help = run_pvf(&["--help"]);
    assert!(help.status.success(), "expected --help to succeed");
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_stdout.contains("Usage:") && help_stdout.contains("<FILE>"),
        "expected usage text in --help output, got:\n{help_stdout}"
    );

    for flag in ["--version", "-v"] {
        let version = run_pvf(&[flag]);
        assert!(version.status.success(), "expected {flag} to succeed");
        let stdout = String::from_utf8_lossy(&version.stdout);
        assert!(
            stdout.contains(env!("CARGO_PKG_VERSION")),
            "expected version {} in {flag} output, got:\n{stdout}",
            env!("CARGO_PKG_VERSION")
        );
    }
}

#[test]
fn missing_pdf_argument_exits_with_usage_error() {
    let output = run_pvf(&[]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Usage:") && stderr.contains("<FILE>"),
        "expected usage error on stderr, got:\n{stderr}"
    );
}

#[test]
fn nonexistent_pdf_path_exits_nonzero() {
    let dir = tempdir().expect("test directory should be created");
    let missing = dir.path().join("missing.pdf");
    let missing_str = missing.to_str().expect("temp path should be utf-8");
    let output = run_pvf(&["--no-config", missing_str]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not found") || stderr.contains("No such file"),
        "expected missing file error on stderr, got:\n{stderr}"
    );
}

#[test]
fn conflicting_config_and_no_config_flags_are_rejected() {
    let output = run_pvf(&["--config", "pvf.toml", "--no-config", "sample.pdf"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--config") && stderr.contains("--no-config"),
        "expected conflict error mentioning both flags, got:\n{stderr}"
    );
}

#[test]
fn missing_config_file_is_rejected_cleanly() {
    let dir = tempdir().expect("test directory should be created");
    let pdf = dir.path().join("valid.pdf");
    fs::write(&pdf, minimal_pdf_bytes()).expect("test PDF should be written");
    let missing_config = dir.path().join("missing_config.toml");

    let output = run_pvf(&[
        "--config",
        missing_config.to_str().expect("temp path should be utf-8"),
        pdf.to_str().expect("temp path should be utf-8"),
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config path does not exist") && stderr.contains("missing_config.toml"),
        "expected missing-config error diagnostic, got:\n{stderr}"
    );
}

#[test]
fn invalid_toml_config_file_is_rejected_cleanly() {
    let dir = tempdir().expect("test directory should be created");
    let pdf = dir.path().join("valid.pdf");
    fs::write(&pdf, minimal_pdf_bytes()).expect("test PDF should be written");
    let bad_config = dir.path().join("invalid.toml");
    fs::write(&bad_config, b"[view\ninitial_page = ???\n").expect("test config should be written");

    let output = run_pvf(&[
        "--config",
        bad_config.to_str().expect("temp path should be utf-8"),
        pdf.to_str().expect("temp path should be utf-8"),
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to parse config") && stderr.contains("invalid.toml"),
        "expected TOML parse diagnostic on stderr, got:\n{stderr}"
    );
}

#[test]
fn watch_flag_with_stdin_is_rejected() {
    let output = run_pvf_with_stdin(&["--no-config", "--watch", "-"], &minimal_pdf_bytes());
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--watch") && stderr.contains("stdin"),
        "expected watch/stdin diagnostic on stderr, got:\n{stderr}"
    );
}

#[test]
fn empty_stdin_exits_nonzero_with_diagnostic() {
    let output = run_pvf_with_stdin(&["--no-config", "-"], &[]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stdin is empty"),
        "expected empty stdin diagnostic on stderr, got:\n{stderr}"
    );
}

#[test]
fn invalid_pdf_on_stdin_exits_nonzero_with_diagnostic() {
    let output = run_pvf_with_stdin(&["--no-config", "-"], b"not a pdf");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not a valid PDF header"),
        "expected invalid PDF header diagnostic on stderr, got:\n{stderr}"
    );
}

#[test]
fn missing_config_with_stdin_is_rejected_cleanly() {
    let dir = tempdir().expect("test directory should be created");
    let missing_config = dir.path().join("missing_config.toml");
    let output = run_pvf_with_stdin(
        &[
            "--config",
            missing_config.to_str().expect("temp path should be utf-8"),
            "-",
        ],
        &minimal_pdf_bytes(),
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("config path does not exist") && stderr.contains("missing_config.toml"),
        "expected missing-config diagnostic on stderr, got:\n{stderr}"
    );
}

#[cfg(feature = "dev-tools")]
#[test]
fn tui_dump_reads_piped_pdf_from_stdin_and_renders_status() {
    let output = run_pvf_with_stdin(
        &[
            "tui-dump",
            "--pdf",
            "-",
            "--keys",
            ":reload<enter>",
            "--each-step",
        ],
        &minimal_pdf_bytes(),
    );
    assert!(
        output.status.success(),
        "expected tui-dump --pdf - to succeed, stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("p.1/1 | zoom 1.00x | <stdin>"),
        "expected <stdin> status line in stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("image=true"),
        "expected rendered image flag in stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("notice: cannot reload a document read from stdin"),
        "expected stdin reload warning in stdout:\n{stdout}"
    );
}
