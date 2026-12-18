//! Tunables: numbers in the firmware source that are meant to be changed by
//! hand. A line marked `// studio: caption | min..max | unit` in
//! `Core/Inc/tunables.h` (C builds) or `embassy/src/tunables.rs` (Rust) is shown
//! on «Правка кода». Only the number on that line is rewritten; the rest of the
//! file, its suffix (`1000u`) and its line endings stay as they were.

use super::FwKind;
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Tunable {
    pub name: String,
    pub caption: String,
    pub min: i64,
    pub max: i64,
    pub unit: String,
    pub value: i64,
    /// 1-based line in the file, for "open in editor".
    pub line: usize,
}

/// The source file with tunables for a build variant, relative to the project.
pub fn file(kind: FwKind) -> &'static str {
    match kind {
        FwKind::Embassy => "embassy/src/tunables.rs",
        FwKind::Rtos | FwKind::Superloop => "Core/Inc/tunables.h",
    }
}

/// (name, start and end byte of the number in `code`) for one source line.
fn locate(code: &str) -> Option<(String, usize, usize)> {
    let t = code.trim_start();
    let lead = code.len() - t.len();
    let (name, rest_at) = if let Some(r) = t.strip_prefix("#define") {
        let r2 = r.trim_start();
        let name: String = r2.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        let after = r2.get(name.len()..)?;
        (name, lead + "#define".len() + (r.len() - r2.len()) + (r2.len() - after.len()))
    } else if t.starts_with("pub const") || t.starts_with("const") {
        let colon = t.find(':')?;
        let eq = t.find('=')?;
        let name = t[..colon].split_whitespace().last()?.to_string();
        (name, lead + eq + 1)
    } else {
        return None;
    };
    if name.is_empty() {
        return None;
    }
    let rest = &code[rest_at..];
    let skip = rest.len() - rest.trim_start().len();
    let start = rest_at + skip;
    let digits = code[start..].bytes().take_while(|b| b.is_ascii_digit() || *b == b'_').count();
    (digits > 0 && code.as_bytes()[start].is_ascii_digit()).then_some((name, start, start + digits))
}

fn meta(comment: &str) -> Option<(String, i64, i64, String)> {
    let mut parts = comment.split('|').map(str::trim);
    let caption = parts.next()?.to_string();
    let (a, b) = parts.next()?.split_once("..")?;
    let unit = parts.next().unwrap_or("").to_string();
    Some((caption, a.trim().replace('_', "").parse().ok()?, b.trim().replace('_', "").parse().ok()?, unit))
}

pub fn parse(text: &str) -> Vec<Tunable> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        let Some((code, comment)) = line.split_once("// studio:") else { continue };
        let (Some((name, a, b)), Some((caption, min, max, unit))) = (locate(code), meta(comment)) else { continue };
        let Ok(value) = code[a..b].replace('_', "").parse() else { continue };
        out.push(Tunable { name, caption, min, max, unit, value, line: i + 1 });
    }
    out
}

/// `text` with the number of tunable `name` replaced by `value`.
pub fn set(text: &str, name: &str, value: i64) -> Result<String, String> {
    let mut out = String::with_capacity(text.len() + 8);
    let mut found = None;
    for line in text.split_inclusive('\n') {
        if found.is_none() {
            if let Some((code, comment)) = line.split_once("// studio:") {
                if let (Some((n, a, b)), Some((_, min, max, _))) = (locate(code), meta(comment)) {
                    if n == name {
                        if value < min || value > max {
                            return Err(format!("{name}: {value} вне диапазона {min}..{max}"));
                        }
                        out.push_str(&line[..a]);
                        out.push_str(&value.to_string());
                        out.push_str(&line[b..]);
                        found = Some(());
                        continue;
                    }
                }
            }
        }
        out.push_str(line);
    }
    found.map(|_| out).ok_or_else(|| format!("{name} не найден в файле параметров"))
}

pub fn load(project: &Path, kind: FwKind) -> Result<Vec<Tunable>, String> {
    let path = project.join(file(kind));
    let text = std::fs::read_to_string(&path).map_err(|_| format!("нет файла {} — в этой прошивке параметров для студии пока нет", file(kind)))?;
    Ok(parse(&text))
}

pub fn write(project: &Path, kind: FwKind, name: &str, value: i64) -> Result<(), String> {
    let path = project.join(file(kind));
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let new = set(&text, name, value)?;
    if new != text {
        std::fs::write(&path, new).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// Values as committed (`git show HEAD:file`), to show what changed and to undo.
pub fn committed(project: &Path, kind: FwKind) -> HashMap<String, i64> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(project)
        .args(["show", &format!("HEAD:{}", file(kind))])
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => parse(&String::from_utf8_lossy(&o.stdout)).into_iter().map(|t| (t.name, t.value)).collect(),
        _ => HashMap::new(),
    }
}

/// Median of the gaps between edges, in ms.
pub fn median_gap(edges_ms: &[f64]) -> Option<f64> {
    let mut gaps: Vec<f64> = edges_ms.windows(2).map(|w| w[1] - w[0]).collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_by(f64::total_cmp);
    Some(gaps[gaps.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: &str = "/* x */\r\n#define LED_TOGGLE_MS 1000u  // studio: Светодиод PC13: переключать каждые | 50..5000 | мс\r\n#define OTHER 7\r\n";
    const RS: &str = "//! doc\npub const LED_TOGGLE_MS: u64 = 1_000; // studio: Светодиод | 50..5000 | мс\n";

    #[test]
    fn parses_c_and_rust() {
        let c = parse(C);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].name.as_str(), c[0].value, c[0].min, c[0].max, c[0].unit.as_str(), c[0].line), ("LED_TOGGLE_MS", 1000, 50, 5000, "мс", 2));
        assert_eq!(c[0].caption, "Светодиод PC13: переключать каждые");
        let r = parse(RS);
        assert_eq!((r[0].name.as_str(), r[0].value), ("LED_TOGGLE_MS", 1000));
    }

    #[test]
    fn set_keeps_suffix_comment_and_crlf() {
        let s = set(C, "LED_TOGGLE_MS", 500).unwrap();
        assert!(s.contains("#define LED_TOGGLE_MS 500u  // studio:"));
        assert_eq!(s.matches("\r\n").count(), C.matches("\r\n").count());
        assert!(s.contains("#define OTHER 7\r\n"));
        let r = set(RS, "LED_TOGGLE_MS", 500).unwrap();
        assert!(r.contains("pub const LED_TOGGLE_MS: u64 = 500; // studio:"));
    }

    #[test]
    fn set_refuses_out_of_range_and_unknown() {
        assert!(set(C, "LED_TOGGLE_MS", 10).is_err());
        assert!(set(C, "NOPE", 500).is_err());
    }

    #[test]
    fn median() {
        assert_eq!(median_gap(&[0.0, 500.0, 1001.0, 1499.0]), Some(500.0));
        assert_eq!(median_gap(&[3.0]), None);
    }
}
