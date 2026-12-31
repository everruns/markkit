use std::io::Write;
use std::process::Command;

fn markkit_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mk"))
}

#[test]
fn help_flag_works() {
    let output = markkit_bin()
        .arg("--help")
        .output()
        .expect("failed to run markkit");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Extract clean markdown"));
}

#[test]
fn extract_help_works() {
    let output = markkit_bin()
        .args(["extract", "--help"])
        .output()
        .expect("failed to run markkit");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--stdin"));
}

#[test]
fn extract_from_stdin_flag() {
    let mut child = markkit_bin()
        .args(["extract", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn markkit");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"<h1>Hello World</h1><p>Some text here.</p>")
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Hello World"), "output: {stdout}");
    assert!(stdout.contains("Some text here"), "output: {stdout}");
}

#[test]
fn extract_from_stdin_dash() {
    let mut child = markkit_bin()
        .args(["extract", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn markkit");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"<h1>Dash Test</h1>")
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Dash Test"), "output: {stdout}");
}

#[test]
fn extract_from_file() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.html");
    std::fs::write(&file_path, "<h1>File Test</h1><p>Paragraph.</p>").unwrap();

    let output = markkit_bin()
        .args(["extract", "--file", file_path.to_str().unwrap()])
        .output()
        .expect("failed to run markkit");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("File Test"), "output: {stdout}");
    assert!(stdout.contains("Paragraph"), "output: {stdout}");
}

#[test]
fn extract_text_and_markdown_files() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        (
            "notes.txt",
            "line one\nline two\n",
            "line one  \nline two\n",
        ),
        (
            "doc.md",
            "Title\n=====\n\n* a\n\n<script>x()</script>\n",
            "# Title\n\n- a\n",
        ),
        (
            "data.csv",
            "a;b\n1;2\n",
            "| a | b |\n| --- | --- |\n| 1 | 2 |\n",
        ),
    ];
    for (name, input, expected) in cases {
        let file_path = dir.path().join(name);
        std::fs::write(&file_path, input).unwrap();
        let output = markkit_bin()
            .args(["extract", "--file", file_path.to_str().unwrap()])
            .output()
            .expect("failed to run markkit");
        assert!(
            output.status.success(),
            "{name} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected, "{name}");
    }
}

#[test]
fn extract_json_output() {
    let mut child = markkit_bin()
        .args(["extract", "--stdin", "--json"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn markkit");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"<h1>JSON Test</h1>")
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("invalid JSON output");
    assert_eq!(parsed["source"], "<stdin>");
    assert!(parsed["markdown"].as_str().unwrap().contains("JSON Test"));
}

#[test]
fn pdf_layout_requires_json_and_is_returned_for_pdf() {
    let invalid = markkit_bin()
        .args(["extract", "--stdin", "--layout"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("--json"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("layout.pdf");
    // A repairable PDF with one page and no text, no external fixture needed.
    std::fs::write(&path, b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF").unwrap();
    let output = markkit_bin()
        .args([
            "extract",
            "--file",
            path.to_str().unwrap(),
            "--json",
            "--layout",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["layout"]["pages"][0]["width"], 300.0);
    assert_eq!(value["layout"]["pages"][0]["height"], 400.0);
    assert!(
        value["layout"]["pages"][0]["spans"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn pdf_pages_split_pages_and_layout_mode_flags() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pages.pdf");
    // Two textless pages of different sizes.
    std::fs::write(&path, b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] >> endobj\n4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 500 600] >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF").unwrap();
    let run = |extra: &[&str]| {
        let mut args = vec!["extract", "--file", path.to_str().unwrap()];
        args.extend_from_slice(extra);
        markkit_bin().args(&args).output().unwrap()
    };
    let output = run(&[
        "--json",
        "--split-pages",
        "--pages",
        "2",
        "--pdf-layout-mode",
        "raw",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["pages"].as_array().unwrap().len(), 1);
    assert_eq!(value["pages"][0]["page"], 2);
    assert_eq!(value["pages"][0]["width"], 500.0);
    assert_eq!(value["pages"][0]["has_text"], false);
    // Invalid selections and modes are usage errors; --split-pages needs --json.
    for bad in [
        &["--pages", "0"][..],
        &["--pages", "3"],
        &["--pdf-layout-mode", "grid"],
        &["--split-pages"],
    ] {
        assert!(!run(bad).status.success(), "{bad:?}");
    }
}

#[test]
fn extract_with_include_selector() {
    let mut child = markkit_bin()
        .args(["extract", "--stdin", "-i", "article"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn markkit");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"<div>Ignore this</div><article><p>Keep this</p></article>")
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Keep this"), "output: {stdout}");
}

#[test]
fn extract_with_exclude_selector() {
    let mut child = markkit_bin()
        .args(["extract", "--stdin", "-e", "nav"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn markkit");

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"<nav>Menu</nav><p>Content</p>")
        .unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Content"), "output: {stdout}");
    assert!(
        !stdout.contains("Menu"),
        "nav should be excluded, output: {stdout}"
    );
}

#[test]
fn missing_source_errors() {
    let output = markkit_bin()
        .args(["extract"])
        .output()
        .expect("failed to run markkit");

    assert!(!output.status.success());
}

#[test]
fn limit_flags_enforced() {
    let mut child = markkit_bin()
        .args(["extract", "--stdin", "--max-output-size", "5"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn markkit");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"<p>hello world, this is long</p>")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("max_output_size"), "stderr: {stderr}");
}

#[test]
fn extract_with_rules_file() {
    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("page.html");
    std::fs::write(
        &page,
        r#"<div class="note">Careful</div><div class="ad">Buy</div>"#,
    )
    .unwrap();
    let rules = dir.path().join("rules.json");
    std::fs::write(
        &rules,
        r#"[{"selector": ".note", "action": "block_quote", "title": "Note"},
            {"selector": ".ad", "action": "skip"}]"#,
    )
    .unwrap();

    let output = markkit_bin()
        .args(["extract", "--file", page.to_str().unwrap()])
        .args(["--rules", rules.to_str().unwrap()])
        .output()
        .expect("failed to run markkit");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "> **Note**\n>\n> Careful"
    );
}

#[test]
fn extract_with_bad_rules_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    let rules = dir.path().join("rules.json");
    std::fs::write(&rules, r#"[{"selector": "p", "action": "exec"}]"#).unwrap();
    let output = markkit_bin()
        .args(["extract", "--stdin", "--rules", rules.to_str().unwrap()])
        .output()
        .expect("failed to run markkit");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid rules file"));
}

#[test]
fn ocr_backend_flags_validate_names_and_require_ocr() {
    for args in [
        vec!["extract", "--stdin", "--ocr-backend", "ocrs"],
        vec!["extract", "--stdin", "--ocr", "--ocr-backend", "unknown"],
        vec!["extract", "--stdin", "--ocr-detection-model", "model.onnx"],
    ] {
        let output = markkit_bin().args(args).output().unwrap();
        assert!(!output.status.success());
        assert_eq!(output.status.code(), Some(2));
    }
}

#[test]
fn encrypted_pdf_password_flag() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../markkit/tests/fixtures/pdf-encrypted/aes-256-user.pdf"
    );
    let locked = markkit_bin()
        .args(["extract", "--file", file])
        .output()
        .expect("failed to run markkit");
    assert!(!locked.status.success());
    let stderr = String::from_utf8_lossy(&locked.stderr);
    assert!(stderr.contains("PDF password"), "stderr: {stderr}");

    let opened = markkit_bin()
        .args(["extract", "--file", file, "--pdf-password", "secret"])
        .output()
        .expect("failed to run markkit");
    assert!(
        opened.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&opened.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&opened.stdout).trim(),
        "Encrypted hello"
    );
}

#[test]
fn pdf_rtl_flag() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../markkit/tests/fixtures/pdf-rtl/visual-he.pdf"
    );
    let run = |extra: &[&str]| {
        markkit_bin()
            .args(["extract", "--file", file])
            .args(extra)
            .output()
            .expect("failed to run markkit")
    };
    let auto = run(&[]);
    assert!(auto.status.success());
    assert_eq!(String::from_utf8_lossy(&auto.stdout).trim(), "שלום עולם");
    let kept = run(&["--pdf-rtl", "preserve"]);
    assert_eq!(String::from_utf8_lossy(&kept.stdout).trim(), "םלוע םולש");
    let bad = run(&["--pdf-rtl", "sideways"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("visual-rtl"));
}

// The command ships as `mk` and as `markkit`: same program, usage follows argv[0],
// `--version` keeps the product name (the Homebrew formula test matches it).
#[test]
fn mk_and_markkit_binaries_are_the_same_cli() {
    for (exe, name) in [
        (env!("CARGO_BIN_EXE_mk"), "mk"),
        (env!("CARGO_BIN_EXE_markkit"), "markkit"),
    ] {
        let help = Command::new(exe).arg("--help").output().unwrap();
        assert!(help.status.success(), "{name} --help failed");
        let stdout = String::from_utf8_lossy(&help.stdout);
        assert!(
            stdout.contains("Extract clean markdown"),
            "{name}: {stdout}"
        );
        assert!(
            stdout.contains(&format!("Usage: {name} ")),
            "{name} usage line: {stdout}"
        );

        let version = Command::new(exe).arg("--version").output().unwrap();
        assert!(version.status.success());
        assert_eq!(
            String::from_utf8_lossy(&version.stdout).trim(),
            format!("markkit {}", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn mk_rejects_unknown_subcommand() {
    let output = markkit_bin().arg("frobnicate").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn chunks_print_json_lines_and_json_array() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.md");
    std::fs::write(&path, "# One\n\nalpha beta\n\n# Two\n\ngamma delta\n").unwrap();
    let path = path.to_str().unwrap();

    let out = markkit_bin()
        .args(["extract", "--file", path, "--chunks", "16"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["text"], "# One\n\nalpha beta");
    assert_eq!(lines[1]["headings"][0], "Two");
    assert_eq!(lines[0]["id"].as_str().unwrap().len(), 16);

    let out = markkit_bin()
        .args(["extract", "--file", path, "--chunks", "16", "--json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["chunks"].as_array().unwrap().len(), 2);
    assert!(v["markdown"].as_str().unwrap().contains("gamma"));
}

#[test]
fn chunks_reject_out_of_range_budget() {
    for bad in ["0", "8193", "-1", "many"] {
        let out = markkit_bin()
            .args(["extract", "--file", "x.md", "--chunks", bad])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "--chunks {bad}");
    }
}

#[test]
fn html_renderer_flag() {
    let run = |args: &[&str], html: &str| {
        let mut child = markkit_bin()
            .args(["extract", "--stdin"])
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(html.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let page = "<!doctype html><title>T</title><h1>Hi</h1><p>a &amp; b</p>";
    let tree = run(&[], page);
    for mode in ["tree", "auto", "streaming"] {
        let out = run(&["--html-renderer", mode], page);
        assert!(out.status.success(), "{mode}");
        assert_eq!(out.stdout, tree.stdout, "{mode}");
    }
    // Outside the streaming subset: `auto` falls back, `streaming` errors.
    let odd = "<b>1<marquee>2</marquee>3";
    assert_eq!(
        run(&["--html-renderer", "auto"], odd).stdout,
        run(&[], odd).stdout
    );
    let strict = run(&["--html-renderer", "streaming"], odd);
    assert!(!strict.status.success());
    assert!(String::from_utf8_lossy(&strict.stderr).contains("streaming HTML renderer"));
    assert!(!run(&["--html-renderer", "fast"], odd).status.success());
}
