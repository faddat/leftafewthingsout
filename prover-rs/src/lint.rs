//! Native Rust Lean 4 static linter (zero Python/bash dependencies).
//!
//! Performs fast pre-compilation validation of Lean 4 proof files:
//! - Strips line comments (`--`), nested block comments (`/- ... -/`), string literals,
//!   character literals, and guillemet identifiers while preserving line numbers.
//! - Rejects forbidden constructs: `sorry`, `admit`, `axiom`, `native_decide`, `#eval`,
//!   `unsafe`, and `implemented_by`.
//! - Verifies balanced imports/theorems (at least one top-of-file `import`, no misplaced
//!   `import` after declarations, at least one `theorem`/`lemma`) and balanced delimiters
//!   (`()`, `[]`, `{}`, and `namespace`/`section`/`mutual` vs `end`).

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintKind {
    EmptySource,
    ForbiddenToken,
    MissingImport,
    MisplacedImport,
    MissingTheorem,
    UnbalancedDelimiter,
}

impl LintKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptySource => "empty_source",
            Self::ForbiddenToken => "forbidden_token",
            Self::MissingImport => "missing_import",
            Self::MisplacedImport => "misplaced_import",
            Self::MissingTheorem => "missing_theorem",
            Self::UnbalancedDelimiter => "unbalanced_delimiter",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintIssue {
    pub kind: LintKind,
    pub line: usize,
    pub message: String,
}

impl LintIssue {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind.as_str(),
            "line": self.line,
            "message": self.message,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintReport {
    pub ok: bool,
    pub imports: Vec<String>,
    pub theorems: Vec<String>,
    pub issues: Vec<LintIssue>,
}

impl LintReport {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.ok,
            "imports": self.imports,
            "theorems": self.theorems,
            "issues": self.issues.iter().map(LintIssue::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn summary(&self) -> String {
        if self.ok {
            return format!(
                "ok ({} imports, {} theorems)",
                self.imports.len(),
                self.theorems.len()
            );
        }
        self.issues
            .iter()
            .map(|i| format!("line {}: [{}] {}", i.line, i.kind.as_str(), i.message))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

const FORBIDDEN_IDENTIFIERS: &[&str] = &[
    "sorry",
    "admit",
    "axiom",
    "native_decide",
    "unsafe",
    "implemented_by",
];

fn is_lean_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '\'' | '!' | '?')
}

/// Strip Lean 4 comments, string literals, character literals, and guillemet-quoted
/// identifiers, replacing stripped characters with spaces while preserving `\n` so
/// line numbers remain exact.
fn strip_comments_and_literals(source: &str) -> (String, Option<(usize, &'static str)>) {
    let chars: Vec<char> = source.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut line = 1usize;
    let mut block_depth = 0usize;
    let mut block_start_line = 1usize;
    let mut prev_code_char: Option<char> = None;

    while i < len {
        let ch = chars[i];
        let next = chars.get(i + 1).copied();

        if block_depth > 0 {
            if ch == '/' && next == Some('-') {
                block_depth += 1;
                out.push_str("  ");
                i += 2;
                continue;
            }
            if ch == '-' && next == Some('/') {
                block_depth -= 1;
                out.push_str("  ");
                i += 2;
                continue;
            }
            if ch == '\n' {
                line += 1;
                out.push('\n');
            } else {
                out.push(' ');
            }
            i += 1;
            continue;
        }

        // Start of nested block comment `/- ... -/` (including docstrings `/-- ... -/`).
        if ch == '/' && next == Some('-') {
            block_depth = 1;
            block_start_line = line;
            out.push_str("  ");
            i += 2;
            continue;
        }

        // Line comment `-- ...` until newline.
        if ch == '-' && next == Some('-') {
            out.push_str("  ");
            i += 2;
            while i < len && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }

        // String literal `"..."` with backslash escapes.
        if ch == '"' {
            let start_line = line;
            out.push(' ');
            i += 1;
            let mut closed = false;
            while i < len {
                let c = chars[i];
                if c == '\\' && i + 1 < len {
                    out.push(' ');
                    if chars[i + 1] == '\n' {
                        line += 1;
                        out.push('\n');
                    } else {
                        out.push(' ');
                    }
                    i += 2;
                    continue;
                }
                if c == '"' {
                    out.push(' ');
                    i += 1;
                    closed = true;
                    break;
                }
                if c == '\n' {
                    line += 1;
                    out.push('\n');
                } else {
                    out.push(' ');
                }
                i += 1;
            }
            prev_code_char = Some(' ');
            if !closed {
                return (out, Some((start_line, "unterminated string literal")));
            }
            continue;
        }

        // Guillemet-escaped identifier `«...»`.
        if ch == '«' {
            let start_line = line;
            out.push(' ');
            i += 1;
            let mut closed = false;
            while i < len {
                let c = chars[i];
                if c == '»' {
                    out.push(' ');
                    i += 1;
                    closed = true;
                    break;
                }
                if c == '\n' {
                    line += 1;
                    out.push('\n');
                } else {
                    out.push(' ');
                }
                i += 1;
            }
            prev_code_char = Some('a');
            if !closed {
                return (out, Some((start_line, "unterminated guillemet identifier")));
            }
            continue;
        }

        // Character literal `'a'` or `'\n'` when not an identifier prime like `h'`.
        if ch == '\'' && !prev_code_char.is_some_and(is_lean_ident_char) {
            if next == Some('\\') && i + 3 < len && chars[i + 3] == '\'' {
                out.push_str("    ");
                i += 4;
                prev_code_char = Some(' ');
                continue;
            }
            if let Some(mid) = next {
                if mid != '\'' && mid != '\n' && chars.get(i + 2) == Some(&'\'') {
                    out.push_str("   ");
                    i += 3;
                    prev_code_char = Some(' ');
                    continue;
                }
            }
        }

        if ch == '\n' {
            line += 1;
        }
        out.push(ch);
        prev_code_char = Some(ch);
        i += 1;
    }

    if block_depth > 0 {
        return (out, Some((block_start_line, "unterminated block comment")));
    }

    (out, None)
}

fn check_forbidden_tokens(stripped: &str, issues: &mut Vec<LintIssue>) {
    for (idx, line_text) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        let chars: Vec<char> = line_text.chars().collect();
        let len = chars.len();
        let mut i = 0;

        while i < len {
            if chars[i] == '#' {
                let mut j = i + 1;
                while j < len && chars[j].is_ascii_whitespace() {
                    j += 1;
                }
                let start = j;
                while j < len && is_lean_ident_char(chars[j]) {
                    j += 1;
                }
                if start < j {
                    let cmd: String = chars[start..j].iter().collect();
                    if cmd == "eval" {
                        issues.push(LintIssue {
                            kind: LintKind::ForbiddenToken,
                            line: line_no,
                            message: "forbidden compile-time command `#eval`".to_owned(),
                        });
                    }
                    i = j;
                    continue;
                }
                i += 1;
                continue;
            }

            if is_lean_ident_char(chars[i]) {
                let start = i;
                while i < len && is_lean_ident_char(chars[i]) {
                    i += 1;
                }
                let token: String = chars[start..i].iter().collect();
                if FORBIDDEN_IDENTIFIERS.contains(&token.as_str()) {
                    issues.push(LintIssue {
                        kind: LintKind::ForbiddenToken,
                        line: line_no,
                        message: format!("forbidden Lean construct `{token}`"),
                    });
                }
                continue;
            }

            i += 1;
        }
    }
}

fn check_delimiters(stripped: &str, issues: &mut Vec<LintIssue>) {
    let mut stack: Vec<(char, usize)> = Vec::new();
    for (idx, line_text) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        for ch in line_text.chars() {
            match ch {
                '(' | '[' | '{' => stack.push((ch, line_no)),
                ')' | ']' | '}' => {
                    let expected = match ch {
                        ')' => '(',
                        ']' => '[',
                        '}' => '{',
                        _ => continue,
                    };
                    match stack.pop() {
                        Some((open, _)) if open == expected => {}
                        Some((open, open_line)) => {
                            issues.push(LintIssue {
                                kind: LintKind::UnbalancedDelimiter,
                                line: line_no,
                                message: format!(
                                    "mismatched delimiter `{ch}` (expected closing for `{open}` opened on line {open_line})"
                                ),
                            });
                        }
                        None => {
                            issues.push(LintIssue {
                                kind: LintKind::UnbalancedDelimiter,
                                line: line_no,
                                message: format!("unmatched closing delimiter `{ch}`"),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    for (open, open_line) in stack {
        issues.push(LintIssue {
            kind: LintKind::UnbalancedDelimiter,
            line: open_line,
            message: format!("unclosed delimiter `{open}`"),
        });
    }
}

fn strip_leading_attributes(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(rest) = trimmed.strip_prefix("@[") {
            if let Some(end) = rest.find(']') {
                s = &rest[end + 1..];
                continue;
            }
        }
        return trimmed;
    }
}

fn extract_decl_name(rest: &str) -> Option<String> {
    let name: String = rest
        .trim_start()
        .chars()
        .take_while(|c| is_lean_ident_char(*c) || *c == '.')
        .collect();
    let cleaned = name.trim_matches('.');
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_owned())
    }
}

fn check_structure(
    stripped: &str,
    imports: &mut Vec<String>,
    theorems: &mut Vec<String>,
    issues: &mut Vec<LintIssue>,
) {
    let mut seen_non_import = false;
    let mut scope_depth: usize = 0;

    for (idx, raw_line) in stripped.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Top-level imports must precede all other Lean commands/declarations.
        if let Some(after_import) = trimmed.strip_prefix("import") {
            let boundary_ok =
                after_import.is_empty() || after_import.starts_with(char::is_whitespace);
            if boundary_ok {
                if seen_non_import {
                    issues.push(LintIssue {
                        kind: LintKind::MisplacedImport,
                        line: line_no,
                        message: "`import` statement must appear before any non-import declaration"
                            .to_owned(),
                    });
                }
                let mods: Vec<String> = after_import
                    .split_whitespace()
                    .filter(|tok| !tok.is_empty())
                    .map(str::to_owned)
                    .collect();
                if mods.is_empty() {
                    issues.push(LintIssue {
                        kind: LintKind::MissingImport,
                        line: line_no,
                        message: "`import` statement missing module name".to_owned(),
                    });
                } else {
                    imports.extend(mods);
                }
                continue;
            }
        }

        seen_non_import = true;

        // Track block scope openers (`namespace`, `section`, `mutual`) vs `end`.
        let first_word = trimmed.split_whitespace().next().unwrap_or("");
        match first_word {
            "namespace" | "section" | "mutual" => {
                scope_depth += 1;
            }
            "end" => {
                if scope_depth == 0 {
                    issues.push(LintIssue {
                        kind: LintKind::UnbalancedDelimiter,
                        line: line_no,
                        message: "`end` without matching `namespace`, `section`, or `mutual`"
                            .to_owned(),
                    });
                } else {
                    scope_depth -= 1;
                }
            }
            _ => {}
        }

        // Extract `theorem` / `lemma` declarations (stripping attributes and visibility modifiers).
        let mut cursor = strip_leading_attributes(trimmed);
        loop {
            let mut advanced = false;
            for modifier in [
                "private ",
                "protected ",
                "noncomputable ",
                "local ",
                "scoped ",
            ] {
                if let Some(rest) = cursor.strip_prefix(modifier) {
                    cursor = strip_leading_attributes(rest);
                    advanced = true;
                    break;
                }
            }
            if !advanced {
                break;
            }
        }

        for kw in ["theorem", "lemma"] {
            if let Some(after_kw) = cursor.strip_prefix(kw) {
                if after_kw.starts_with(char::is_whitespace) {
                    if let Some(name) = extract_decl_name(after_kw) {
                        theorems.push(name);
                    }
                    break;
                }
            }
        }
    }

    if imports.is_empty() {
        issues.push(LintIssue {
            kind: LintKind::MissingImport,
            line: 1,
            message: "Lean proof must include at least one `import` statement".to_owned(),
        });
    }

    if theorems.is_empty() {
        issues.push(LintIssue {
            kind: LintKind::MissingTheorem,
            line: 1,
            message: "Lean proof must declare at least one `theorem` or `lemma`".to_owned(),
        });
    }
}

/// Statically lint a Lean 4 source string with zero external processes.
pub fn lint_lean(source: &str) -> LintReport {
    let mut issues = Vec::new();
    let mut imports = Vec::new();
    let mut theorems = Vec::new();

    if source.trim().is_empty() {
        issues.push(LintIssue {
            kind: LintKind::EmptySource,
            line: 1,
            message: "Lean source is empty".to_owned(),
        });
        return LintReport {
            ok: false,
            imports,
            theorems,
            issues,
        };
    }

    let (stripped, lexical_err) = strip_comments_and_literals(source);
    if let Some((line, msg)) = lexical_err {
        issues.push(LintIssue {
            kind: LintKind::UnbalancedDelimiter,
            line,
            message: msg.to_owned(),
        });
    }

    check_forbidden_tokens(&stripped, &mut issues);
    check_delimiters(&stripped, &mut issues);
    check_structure(&stripped, &mut imports, &mut theorems, &mut issues);

    let ok = issues.is_empty();
    LintReport {
        ok,
        imports,
        theorems,
        issues,
    }
}

/// Read and statically lint a Lean 4 file from disk.
pub fn lint_file(path: &Path) -> Result<LintReport> {
    let src = fs::read_to_string(path)
        .with_context(|| format!("reading Lean file {}", path.display()))?;
    Ok(lint_lean(&src))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_clean_proof_with_comments_strings_and_primes() {
        let src = r#"
-- We must never use sorry, admit, axiom, native_decide, #eval, unsafe, or implemented_by
import Mathlib.Data.Nat.Basic
import OMAStatements.S_demo

/- Nested comment:
   /- sorry admit axiom native_decide #eval unsafe implemented_by -/
   still commented out
-/
namespace Demo

private theorem helper' (n : Nat) : n = n := by
  let _msg := "sorry admit #eval unsafe"
  let _paren := '('
  rfl

theorem OMA.solution : ∀ n : Nat, n + 0 = n := by
  intro n
  exact Nat.add_zero n

end Demo
"#;
        let report = lint_lean(src);
        assert!(report.ok, "expected clean lint, got: {}", report.summary());
        assert_eq!(
            report.imports,
            vec!["Mathlib.Data.Nat.Basic", "OMAStatements.S_demo"]
        );
        assert_eq!(report.theorems, vec!["helper'", "OMA.solution"]);
    }

    #[test]
    fn rejects_all_forbidden_constructs_with_line_numbers() {
        let cases = [
            ("sorry", "import Mathlib\ntheorem t : True := by\n  sorry\n", 3),
            ("admit", "import Mathlib\ntheorem t : True := by\n  admit\n", 3),
            ("axiom", "import Mathlib\naxiom bad : False\ntheorem t : True := trivial\n", 2),
            (
                "native_decide",
                "import Mathlib\ntheorem t : 1 = 1 := by\n  native_decide\n",
                3,
            ),
            ("#eval", "import Mathlib\n#eval 1 + 1\ntheorem t : True := trivial\n", 2),
            (
                "unsafe",
                "import Mathlib\nunsafe def foo : Nat := 0\ntheorem t : True := trivial\n",
                2,
            ),
            (
                "implemented_by",
                "import Mathlib\n@[implemented_by foo]\ndef bar : Nat := 0\ntheorem t : True := trivial\n",
                2,
            ),
        ];

        for (label, src, expected_line) in cases {
            let report = lint_lean(src);
            assert!(!report.ok, "expected `{label}` to fail lint");
            assert!(
                report
                    .issues
                    .iter()
                    .any(|i| i.kind == LintKind::ForbiddenToken && i.line == expected_line),
                "expected ForbiddenToken at line {expected_line} for `{label}`, got: {:?}",
                report.issues
            );
        }
    }

    #[test]
    fn does_not_false_positive_on_substrings_of_identifiers() {
        let src = r#"
import Mathlib

lemma no_sorry_here (admitted : Bool) (unsafe_flag : Bool) : True := by
  have := admitted
  have := unsafe_flag
  trivial
"#;
        let report = lint_lean(src);
        assert!(report.ok, "unexpected lint issues: {}", report.summary());
        assert_eq!(report.theorems, vec!["no_sorry_here"]);
    }

    #[test]
    fn detects_missing_and_misplaced_imports_and_missing_theorems() {
        let no_import = "theorem foo : True := trivial\n";
        let r1 = lint_lean(no_import);
        assert!(!r1.ok);
        assert!(r1.issues.iter().any(|i| i.kind == LintKind::MissingImport));

        let misplaced = "import Mathlib\ntheorem foo : True := trivial\nimport Init\n";
        let r2 = lint_lean(misplaced);
        assert!(!r2.ok);
        assert!(r2
            .issues
            .iter()
            .any(|i| i.kind == LintKind::MisplacedImport && i.line == 3));

        let no_thm = "import Mathlib\ndef x : Nat := 1\n";
        let r3 = lint_lean(no_thm);
        assert!(!r3.ok);
        assert!(r3.issues.iter().any(|i| i.kind == LintKind::MissingTheorem));

        let empty = "   \n\t\n";
        let r4 = lint_lean(empty);
        assert!(!r4.ok);
        assert!(r4.issues.iter().any(|i| i.kind == LintKind::EmptySource));
    }

    #[test]
    fn detects_unbalanced_delimiters_and_stray_end() {
        let unclosed_paren = "import Mathlib\ntheorem foo (n : Nat : n = n := rfl\n";
        let r1 = lint_lean(unclosed_paren);
        assert!(!r1.ok);
        assert!(r1
            .issues
            .iter()
            .any(|i| i.kind == LintKind::UnbalancedDelimiter));

        let stray_end = "import Mathlib\ntheorem foo : True := trivial\nend Foo\n";
        let r2 = lint_lean(stray_end);
        assert!(!r2.ok);
        assert!(r2
            .issues
            .iter()
            .any(|i| i.kind == LintKind::UnbalancedDelimiter && i.line == 3));

        let unterminated_comment = "import Mathlib\n/- oops\ntheorem foo : True := trivial\n";
        let r3 = lint_lean(unterminated_comment);
        assert!(!r3.ok);
        assert!(r3
            .issues
            .iter()
            .any(|i| i.kind == LintKind::UnbalancedDelimiter && i.line == 2));
    }

    #[test]
    fn offline_sample_proof_fixture_passes_lint_cleanly() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("prover-rs has parent dir")
            .join("tests/fixtures/sample_proof.lean");
        let src = fs::read_to_string(&fixture).expect("read tests/fixtures/sample_proof.lean");
        let report = lint_lean(&src);
        assert!(
            report.ok,
            "expected sample_proof.lean fixture to pass lint cleanly, got: {}",
            report.summary()
        );
        assert_eq!(report.imports, vec!["Mathlib"]);
        assert_eq!(report.theorems, vec!["fixture_add_comm"]);
        assert!(report.issues.is_empty());

        let file_report = lint_file(&fixture).expect("lint_file on sample_proof.lean");
        assert_eq!(file_report, report);
    }
}
