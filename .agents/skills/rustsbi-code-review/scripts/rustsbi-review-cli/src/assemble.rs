//! Add review metadata to the Markdown report.

use crate::util::die;

fn load_meta(path: &str) -> std::collections::HashMap<String, String> {
    let mut meta = std::collections::HashMap::new();
    let text = std::fs::read_to_string(path).unwrap_or_default();
    for line in text.lines() {
        let line = line.trim();
        if let Some((k, v)) = line.split_once('=') {
            meta.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    meta
}

pub fn assemble_main(argv: &[String]) -> i32 {
    if argv.len() != 3 {
        die("usage: assemble <meta-file> <review.md> <output-file>");
    }
    let (meta_path, frag_path, out_path) = (&argv[0], &argv[1], &argv[2]);
    if std::path::Path::new(out_path).exists() {
        die(&format!("error: refusing to overwrite {}", out_path));
    }

    let meta = load_meta(meta_path);
    let report = std::fs::read_to_string(frag_path)
        .unwrap_or_else(|e| die(&format!("error: read {}: {}", frag_path, e)));
    let mut lines = vec!["---".to_string()];
    for key in ["date", "mode", "base", "files", "head", "branch", "title"] {
        if let Some(v) = meta.get(key) {
            if !v.is_empty() {
                lines.push(format!("{}: {}", key, v));
            }
        }
    }
    lines.push("---".to_string());
    let mut output = lines.join("\n");
    output.push_str("\n\n");
    output.push_str(&report);
    if !output.ends_with('\n') {
        output.push('\n');
    }
    std::fs::write(out_path, output)
        .unwrap_or_else(|e| die(&format!("error: write {}: {}", out_path, e)));
    println!("{}: review written", out_path);
    0
}
