//! Turns a task description into a short, branch-safe name.

/// Longest slug we produce, in bytes. Keeps branch and directory names readable.
pub const MAX_LEN: usize = 48;

/// Lowercase ASCII letters and digits joined by `-`. Accents are folded and
/// everything else separates words. Never empty: falls back to `task`.
pub fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in text.chars().map(fold) {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                if out.len() + 1 >= MAX_LEN {
                    break;
                }
                out.push('-');
            }
            pending_dash = false;
            if out.len() >= MAX_LEN {
                break;
            }
            out.push(c.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    if out.is_empty() {
        "task".into()
    } else {
        out
    }
}

/// Folds common Latin accents to ASCII; other characters pass through.
fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
        'ç' | 'Ç' => 'c',
        'ñ' | 'Ñ' => 'n',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic() {
        assert_eq!(slugify("Add --max-attempts flag"), "add-max-attempts-flag");
    }

    #[test]
    fn folds_accents_and_drops_punctuation() {
        assert_eq!(
            slugify("adicionar a flag `--max-attempts`, já!"),
            "adicionar-a-flag-max-attempts-ja"
        );
    }

    #[test]
    fn empty_falls_back() {
        assert_eq!(slugify("  ?! "), "task");
    }

    #[test]
    fn is_bounded_and_never_ends_with_dash() {
        let s = slugify(&"word ".repeat(40));
        assert!(s.len() <= MAX_LEN, "{s}");
        assert!(!s.ends_with('-'));
    }
}
