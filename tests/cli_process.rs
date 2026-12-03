use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(name: &str, contents: &[u8]) -> Self {
        let path = unique_temp_path(name);
        fs::write(&path, contents).expect("temp file should be written");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn unique_temp_path(suffix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock should be after unix epoch")
        .as_nanos();
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "pvf_cli_{}_{}_{}_{suffix}",
        process::id(),
        nanos,
        counter
    ));
    path
}

fn run_pvf(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pvf"))
        .args(args)
        .output()
        .expect("pvf binary should execute")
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
    let missing = unique_temp_path("missing.pdf");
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
    let pdf = TempFile::new("valid.pdf", &minimal_pdf_bytes());
    let missing_config = unique_temp_path("missing_config.toml");

    let output = run_pvf(&[
        "--config",
        missing_config.to_str().expect("temp path should be utf-8"),
        pdf.path().to_str().expect("temp path should be utf-8"),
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
    let pdf = TempFile::new("valid.pdf", &minimal_pdf_bytes());
    let bad_config = TempFile::new("invalid.toml", b"[view\ninitial_page = ???\n");

    let output = run_pvf(&[
        "--config",
        bad_config
            .path()
            .to_str()
            .expect("temp path should be utf-8"),
        pdf.path().to_str().expect("temp path should be utf-8"),
    ]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to parse config") && stderr.contains("invalid.toml"),
        "expected TOML parse diagnostic on stderr, got:\n{stderr}"
    );
}
