//! Shrinks a failing check's output to what the agent needs to fix it:
//! the error lines with a little context, not the whole log.

/// Upper bound on the compressed text, in bytes.
pub const MAX_BYTES: usize = 6 * 1024;
/// Lines kept after each error line (the `-->`, code snippet, hint…).
const CONTEXT_AFTER: usize = 12;
/// Tail kept when no line looks like an error.
const FALLBACK_TAIL: usize = 30;

const MARKERS: &[&str] = &[
    "error",
    "Error",
    "ERROR",
    "warning:",
    "FAILED",
    "panicked",
    "failed",
    "assertion",
];

pub fn compress(output: &str) -> String {
    let clean = strip_ansi(output);
    let lines: Vec<&str> = clean.lines().collect();
    let mut keep = vec![false; lines.len()];
    let mut any = false;
    for (i, line) in lines.iter().enumerate() {
        if is_noise(line) || !MARKERS.iter().any(|m| line.contains(m)) {
            continue;
        }
        any = true;
        for (j, l) in lines.iter().enumerate().skip(i).take(CONTEXT_AFTER + 1) {
            if j > i && l.trim().is_empty() {
                break;
            }
            keep[j] = true;
        }
    }
    let picked: Vec<&str> = if any {
        lines
            .iter()
            .zip(&keep)
            .filter(|(_, k)| **k)
            .map(|(l, _)| *l)
            .collect()
    } else {
        lines[lines.len().saturating_sub(FALLBACK_TAIL)..].to_vec()
    };

    let mut out = String::new();
    let mut last = "";
    for line in picked {
        if line == last {
            continue;
        }
        if out.len() + line.len() + 1 > MAX_BYTES {
            out.push_str("[... more output cut by harn ...]\n");
            break;
        }
        out.push_str(line);
        out.push('\n');
        last = line;
    }
    out
}

/// Progress lines that mention "error" without being one.
fn is_noise(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("Compiling ")
        || t.starts_with("Checking ")
        || t.starts_with("Running ")
        || t.starts_with("Finished ")
        || t.starts_with("Downloaded ")
        || t.contains("test result: ok")
        || t.ends_with("... ok")
}

pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARGO: &str = "   Compiling harn v0.0.1 (/x)
error[E0425]: cannot find value `y` in this scope
 --> src/main.rs:3:5
  |
3 |     y
  |     ^ not found in this scope

For more information about this error, try `rustc --explain E0425`.
error: could not compile `harn` (bin \"harn\") due to 1 previous error
";

    #[test]
    fn keeps_error_and_location_drops_progress() {
        let c = compress(CARGO);
        assert!(c.contains("error[E0425]"));
        assert!(c.contains("--> src/main.rs:3:5"));
        assert!(!c.contains("Compiling"));
    }

    #[test]
    fn keeps_failed_test_panic() {
        let log = "running 2 tests\ntest a ... ok\ntest b ... FAILED\n\nfailures:\n\n---- b stdout ----\nthread 'b' panicked at src/lib.rs:9:5:\nassertion `left == right` failed\n  left: 1\n right: 2\n";
        let c = compress(log);
        assert!(c.contains("test b ... FAILED"));
        assert!(c.contains("panicked at src/lib.rs:9:5"));
        assert!(!c.contains("test a ... ok"));
    }

    #[test]
    fn falls_back_to_tail_and_is_bounded() {
        let log: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let c = compress(&log);
        assert!(c.starts_with("line 170\n"));
        let huge: String = (0..5000).map(|i| format!("error: {i}\n")).collect();
        assert!(compress(&huge).len() <= MAX_BYTES + 64);
    }

    #[test]
    fn strips_ansi() {
        assert_eq!(
            strip_ansi("\u{1b}[1m\u{1b}[31merror\u{1b}[0m: x"),
            "error: x"
        );
    }
}
