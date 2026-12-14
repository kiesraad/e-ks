use std::{
    borrow::Cow,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use markup_fmt::{Language, config::FormatOptions, format_text};

const TEMPLATE_DIR: &str = "src";

/// Formats the askama templates in place, or only reports them with `--check`.
fn main() -> Result<()> {
    let check = std::env::args().any(|arg| arg == "--check");

    let mut options = FormatOptions::default();
    options.layout.print_width = 140;
    options.language.closing_bracket_same_line = true;

    let mut templates = Vec::new();
    collect_templates(Path::new(TEMPLATE_DIR), &mut templates)?;
    templates.sort();

    let mut unformatted = 0;
    for path in &templates {
        let source =
            fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        // askama is close enough to Jinja; embedded scripts and styles are left as they are
        let formatted = format_text(&source, Language::Jinja, &options, |code, _| {
            Ok(Cow::from(code))
        })
        .with_context(|| format!("format {}", path.display()))?;
        let formatted = rejoin_tags(&formatted);

        if formatted == source {
            continue;
        }
        unformatted += 1;
        if check {
            println!("{}", path.display());
        } else {
            fs::write(path, formatted).with_context(|| format!("write {}", path.display()))?;
        }
    }

    if check && unformatted > 0 {
        bail!("{unformatted} templates are not formatted, run bin/format_templates");
    }

    Ok(())
}

/// Puts every `{{ .. }}` and `{% .. %}` back on one line: markup_fmt wraps the
/// ones that exceed the print width and has no option to turn that off.
fn rejoin_tags(text: &str) -> String {
    let mut joined = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(start) = [rest.find("{{"), rest.find("{%")]
        .into_iter()
        .flatten()
        .min()
    {
        let close = if rest[start..].starts_with("{{") {
            "}}"
        } else {
            "%}"
        };
        let Some(length) = rest[start..].find(close) else {
            break;
        };
        let end = start + length + close.len();

        joined.push_str(&rest[..start]);
        let lines: Vec<&str> = rest[start..end].lines().map(str::trim).collect();
        joined.push_str(&lines.join(" "));
        rest = &rest[end..];
    }
    joined.push_str(rest);

    joined
}

fn collect_templates(dir: &Path, templates: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_templates(&path, templates)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "html")
        {
            templates.push(path);
        }
    }

    Ok(())
}
