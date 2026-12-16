use std::path::Path;
use std::process::{Command, Output};

fn write(path: &Path, passes: usize, n: usize) {
    let text: String = (0..n)
        .map(|i| {
            let status = if i < passes { "passed" } else { "failed" };
            format!(
                "{{\"event\":\"case\",\"name\":\"c\",\"status\":\"{status}\",\"attempts\":1,\
                 \"usage\":{{\"input_tokens\":10}},\"cost_usd\":0.1,\"duration_ms\":1000,\"turns\":3}}\n"
            )
        })
        .collect();
    std::fs::write(path, text).unwrap();
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_harn"))
        .arg("eval")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

#[test]
fn compare_exits_2_on_a_pass_drop_and_0_on_a_clean_pair() {
    let d = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        d.path().join("a.jsonl"),
        d.path().join("b.jsonl"),
        d.path().join("c.jsonl"),
    );
    write(&a, 5, 5);
    write(&b, 3, 5);
    write(&c, 5, 5);
    let (sa, sb, sc) = (
        a.to_str().unwrap(),
        b.to_str().unwrap(),
        c.to_str().unwrap(),
    );

    let out = run(d.path(), &["--compare", sa, sb]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains("worse"), "{stdout}");

    let out = run(d.path(), &["--compare", sa, sc]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let out = run(d.path(), &["--compare", sa, sb, "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["worse"], true);
    assert_eq!(v["cases"][0]["presence"], "both");
    assert_eq!(v["cases"][0]["metrics"]["pass_rate"]["verdict"], "worse");
    assert!(v["a"].is_string() && v["b"].is_string() && v["totals"].is_object());

    let out = run(d.path(), &["--compare", sa, "/no/such/file.jsonl"]);
    assert_eq!(out.status.code(), Some(1));
}
