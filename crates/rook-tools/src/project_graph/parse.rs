use std::path::{Component, Path, PathBuf};

use super::{Edge, FILE_KINDS, File, Reference, Symbol};

pub(super) fn collect(
    node: usize,
    file: &mut File,
    files: &std::collections::BTreeMap<PathBuf, usize>,
    limit: usize,
) -> Vec<Edge> {
    let ext = file.path.extension().and_then(|part| part.to_str()).unwrap_or_default();
    let mut links = Vec::new();
    for (path, line) in std::mem::take(&mut file.includes) {
        if links.len() < limit.min(192)
            && let Some(&target) = files.get(&path)
            && target != node
            && !links.iter().any(|e: &Edge| e.to == target)
        {
            links.push(Edge { from: node, to: target, kind: "include", line });
        }
    }
    if matches!(ext, "c" | "h") {
        return links;
    }
    for chunk in &file.chunks {
        for (offset, raw) in chunk.text.lines().enumerate() {
            let line = raw.trim();
            let number = chunk.first + offset;
            if file.symbols.len() < 96
                && let Some(name) = declaration(ext, line)
            {
                file.symbols.push(Symbol { name, line: number });
            }
            if links.len() < limit.min(192)
                && let Some(reference) = reference(ext, &file.path, line, number)
                && let Some(&target) = reference.candidates.iter().find_map(|path| files.get(path))
                && target != node
                && !links.iter().any(|edge: &Edge| edge.to == target)
            {
                links.push(Edge { from: node, to: target, kind: reference.kind, line: reference.line });
            }
        }
    }
    links
}

fn declaration(ext: &str, line: &str) -> Option<String> {
    let line = match ext {
        "md" | "mdx" => {
            let name = line.strip_prefix('#')?.trim_start_matches('#').strip_prefix(' ')?;
            return (!name.is_empty()).then(|| name.chars().take(96).collect());
        }
        "rs" => {
            let line = line.strip_prefix("pub ").unwrap_or(line);
            let line = if line.starts_with("pub(") { line.split_once(") ")?.1 } else { line };
            let line = line.strip_prefix("unsafe ").unwrap_or(line);
            line.strip_prefix("async ").unwrap_or(line)
        }
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => {
            let line = line.strip_prefix("export ").unwrap_or(line);
            let line = line.strip_prefix("default ").unwrap_or(line);
            let line = line.strip_prefix("declare ").unwrap_or(line);
            line.strip_prefix("async ").unwrap_or(line)
        }
        "py" | "pyi" => line.strip_prefix("async ").unwrap_or(line),
        _ => line,
    };
    let keywords: &[&str] = match ext {
        "rs" => &["fn", "struct", "enum", "trait", "mod", "type", "const", "static"],
        "py" | "pyi" => &["def", "class"],
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => &["function", "class", "interface", "type", "const"],
        "go" => &["func", "type", "const"],
        "java" | "kt" | "cs" => &["class", "interface", "enum", "record"],
        _ => &[],
    };
    let line = line.strip_prefix("public ").unwrap_or(line);
    let (kind, name) = line.split_once(' ')?;
    if !keywords.contains(&kind) {
        return None;
    }
    let name: String =
        name.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').take(96).collect();
    (!name.is_empty()).then_some(name)
}

fn reference(ext: &str, path: &Path, line: &str, number: usize) -> Option<Reference> {
    let parent = path.parent()?;
    let (kind, candidates) = match ext {
        "rs" => rust_reference(path, line)?,
        "py" | "pyi" => ("import", python_reference(parent, line)?),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => {
            let quoted = if line.starts_with("import ") || line.starts_with("export ") {
                line.split_once(" from ")
                    .map_or(line.strip_prefix("import ").unwrap_or_default(), |(_, rest)| rest)
            } else {
                line.split_once("require(")?.1
            };
            let quoted = quoted.trim();
            let delimiter = quoted.chars().next().filter(|ch| matches!(ch, '\'' | '"'))?;
            let specifier = quoted.strip_prefix(delimiter)?.split_once(delimiter)?.0;
            if !specifier.starts_with("./") && !specifier.starts_with("../") {
                return None;
            }
            (
                "import",
                module_files(parent.join(specifier), &["ts", "tsx", "js", "jsx", "mjs", "cjs"], "index"),
            )
        }
        "md" | "mdx" => {
            let link = line.split_once("](")?.1.split_once(')')?.0;
            let file = link.split('#').next()?.trim().trim_matches(['<', '>']);
            if file.is_empty() || file.contains([':', '?']) || file.starts_with('/') {
                return None;
            }
            ("link", vec![parent.join(file)])
        }
        _ => return None,
    };
    let candidates: Vec<_> = candidates.into_iter().filter_map(normalized).collect();
    (!candidates.is_empty()).then_some(Reference { kind, candidates, line: number })
}

fn rust_reference(path: &Path, line: &str) -> Option<(&'static str, Vec<PathBuf>)> {
    let line = line.strip_prefix("pub ").unwrap_or(line);
    let line = if line.starts_with("pub(") { line.split_once(") ")?.1 } else { line };
    let parent = path.parent()?;
    let stem = path.file_stem()?;
    let module = if matches!(stem.to_str(), Some("lib" | "main" | "mod")) {
        parent.to_path_buf()
    } else {
        parent.join(stem)
    };
    if let Some(name) =
        line.strip_prefix("mod ").and_then(|name| name.strip_suffix(';')).filter(|name| identifier(name))
    {
        return Some(("mod", module_files(module.join(name), &["rs"], "mod")));
    }
    let import = line.strip_prefix("use ")?;
    let (mut current, rest) = if let Some(rest) = import.strip_prefix("crate::") {
        let src = parent.ancestors().find(|ancestor| ancestor.file_name().is_some_and(|name| name == "src"));
        (src.unwrap_or(parent).to_path_buf(), rest)
    } else if let Some(rest) = import.strip_prefix("self::") {
        (module, rest)
    } else {
        let rest = import.strip_prefix("super::")?;
        (module.parent()?.to_path_buf(), rest)
    };
    let mut candidates = Vec::new();
    for part in rest.trim_end_matches(';').split("::").take(12) {
        let part = part.split_whitespace().next().unwrap_or_default();
        if !identifier(part) {
            break;
        }
        current.push(part);
        candidates.insert(0, module_files(current.clone(), &["rs"], "mod"));
    }
    Some(("use", candidates.into_iter().flatten().collect()))
}

fn python_reference(parent: &Path, line: &str) -> Option<Vec<PathBuf>> {
    let name = line
        .strip_prefix("from ")
        .or_else(|| line.strip_prefix("import "))?
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()?;
    let dots = name.bytes().take_while(|byte| *byte == b'.').count();
    let name = name.trim_start_matches('.');
    if !name.is_empty() && !name.split('.').all(identifier) {
        return None;
    }
    let module: PathBuf = name.split('.').filter(|part| !part.is_empty()).collect();
    let parents: Vec<_> = if dots > 0 {
        vec![parent.ancestors().nth(dots - 1)?]
    } else {
        parent.ancestors().take(10).collect()
    };
    Some(
        parents
            .into_iter()
            .flat_map(|base| module_files(base.join(&module), &["py", "pyi"], "__init__"))
            .collect(),
    )
}

fn module_files(base: PathBuf, extensions: &[&str], entry: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if base.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| FILE_KINDS.contains(&ext)) {
        paths.push(base.clone());
    }
    for extension in extensions {
        paths.push(base.with_extension(extension));
        paths.push(base.join(entry).with_extension(extension));
    }
    paths
}

fn normalized(path: PathBuf) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => clean.push(name),
            Component::CurDir => {}
            Component::ParentDir if clean.pop() => {}
            _ => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

fn identifier(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c == '_' || c.is_alphanumeric())
}

// Parse the bounded original before passage splitting can truncate lines.
// Walk iteratively and discard the syntax tree before indexing the next file.
pub(super) fn c_items(file: &mut File, text: &str) {
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&tree_sitter_c::LANGUAGE.into()).is_err() {
        return;
    }
    let Some(tree) = parser.parse(text, None) else {
        return;
    };
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "preproc_include"
            && file.includes.len() < 192
            && let Some(path) = node.child_by_field_name("path")
            && path.kind() == "string_literal"
            && let Some(name) = text[path.byte_range()].strip_prefix('"').and_then(|p| p.strip_suffix('"'))
            && name.len() <= 512
            && let Some(local) = normalized(file.path.parent().unwrap_or(Path::new("")).join(name))
        {
            file.includes.push((local, node.start_position().row + 1));
        }
        if file.symbols.len() < 96
            && matches!(
                node.kind(),
                "function_definition"
                    | "declaration"
                    | "type_definition"
                    | "preproc_def"
                    | "preproc_function_def"
                    | "struct_specifier"
                    | "union_specifier"
                    | "enum_specifier"
            )
        {
            let mut name =
                node.child_by_field_name("declarator").or_else(|| node.child_by_field_name("name"));
            while let Some(part) = name {
                if matches!(part.kind(), "identifier" | "type_identifier") {
                    let value = &text[part.byte_range()];
                    if value.len() <= 96 && identifier(value) {
                        file.symbols.push(Symbol { name: value.into(), line: part.start_position().row + 1 });
                    }
                    break;
                }
                name = part.child_by_field_name("declarator");
            }
        }
        if !matches!(node.kind(), "compound_statement" | "parameter_list" | "field_declaration_list")
            && cursor.goto_first_child()
        {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}
