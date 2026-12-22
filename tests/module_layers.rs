//! Which module may use which. A module may use only the ones listed before it,
//! so there are no cycles and a change stays below the line it was made on.
//! Test code is exempt: it may build an app and draw it from anywhere.

use std::path::{Path, PathBuf};

/// Every top-level module, lowest first.
const LAYERS: &[&str] = &[
    "util",
    "version",
    "text_input",
    "tab_look",
    "agent_status",
    "terminal",
    "theme",
    "models",
    "services",
    "state",
    "version_check",
    "event",
    "modal",
    "app",
    "ui",
    "cli",
    "main",
];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("readable").flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The code with comments and everything from the first test module on removed.
fn shipped_code(text: &str) -> String {
    let mut code = String::new();
    let mut test_only = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        // rustfmt puts nothing but the closing brace back at column 0.
        if test_only && line.starts_with('}') {
            test_only = false;
            continue;
        }
        if line.starts_with("mod tests {") || line.starts_with("pub(crate) mod test_support {") {
            test_only = true;
        }
        if !test_only && !trimmed.starts_with("//") {
            code.push_str(line);
            code.push('\n');
        }
    }
    code
}

/// The top-level modules named in `crate::a::…` and `crate::{a::…, b::…}`.
fn used_modules(code: &str) -> Vec<String> {
    let name = |s: &str| -> String {
        s.trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    let mut used = Vec::new();
    for (at, _) in code.match_indices("crate::") {
        let rest = &code[at + "crate::".len()..];
        let Some(group) = rest.strip_prefix('{') else {
            used.push(name(rest));
            continue;
        };
        let mut depth = 0;
        let mut start = 0;
        for (i, c) in group.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 0 => {
                    used.push(name(&group[start..i]));
                    break;
                }
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    used.push(name(&group[start..i]));
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    used.retain(|module| !module.is_empty());
    used
}

#[test]
fn modules_use_only_the_ones_below_them() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    assert!(files.len() > 20, "the sources were found");

    let rank = |module: &str| LAYERS.iter().position(|m| *m == module);
    let mut broken = Vec::new();
    for file in files {
        let relative = file.strip_prefix(&src).expect("under src");
        let module = relative
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().replace(".rs", ""))
            .expect("a file name");
        let own = rank(&module).unwrap_or_else(|| {
            panic!("`{module}` has no place in LAYERS: put it above what it uses")
        });
        let code = shipped_code(&std::fs::read_to_string(&file).expect("readable"));
        // `super` as far as the crate's root would hide a module from the
        // check below.
        let depth = relative.components().count() - usize::from(relative.ends_with("mod.rs"));
        if code.contains(&"super::".repeat(depth)) {
            broken.push(format!(
                "{} climbs to the root: say crate::",
                relative.display()
            ));
        }
        for used in used_modules(&code) {
            if rank(&used).is_some_and(|other| other > own) {
                broken.push(format!("{} uses crate::{used}", relative.display()));
            }
        }
    }
    broken.sort();
    broken.dedup();
    assert!(broken.is_empty(), "wrong direction:\n{}", broken.join("\n"));
}

#[test]
fn the_check_sees_every_way_to_name_a_module() {
    let code = shipped_code(
        "use crate::{ui::draw, models::{A, B}, util};\n\
         // crate::comment\n\
         fn f() { crate::cli::run() }\n\
         #[cfg(test)]\n\
         mod tests {\n    use crate::app::App;\n}\n\
         use crate::event;\n",
    );
    assert_eq!(
        used_modules(&code),
        ["ui", "models", "util", "cli", "event"]
    );
}
