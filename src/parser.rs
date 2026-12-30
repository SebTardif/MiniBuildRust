use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A single build rule parsed from the Buildfile.
#[derive(Debug, Clone)]
pub struct Rule {
    pub name: String,
    pub commands: Vec<String>,
    pub deps: Vec<String>,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub env: HashMap<String, String>,
    pub description: String,
    pub phony: bool,
    /// 1-based line of the `rule` header. Used when reporting a duplicate name.
    header_line: usize,
}

impl Rule {
    fn new(name: String) -> Self {
        Self {
            name,
            commands: Vec::new(),
            deps: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            env: HashMap::new(),
            description: String::new(),
            phony: false,
            header_line: 0,
        }
    }
}

/// Top-level Buildfile representation.
#[derive(Debug, Clone)]
pub struct BuildFile {
    pub rules: HashMap<String, Rule>,
    pub global_env: HashMap<String, String>,
    pub default_target: Option<String>,
}

/// Parses the Buildfile DSL. Format:
///
/// ```text
/// # comment
/// include common.mb
/// env CC = gcc
/// env CFLAGS = -Wall -O2
///
/// default all
///
/// rule all
///   deps build test
///   description Build everything
///   phony true
///
/// rule compile
///   inputs src/main.c src/util.c
///   outputs build/main.o build/util.o
///   env EXTRA = -DDEBUG
///   run $CC $CFLAGS $EXTRA -c src/main.c -o build/main.o
///   run $CC $CFLAGS $EXTRA -c src/util.c -o build/util.o
/// ```
///
/// `include` is only supported via [`parse_file`]. Paths resolve relative
/// to the including file. The string [`parse`] entry point rejects `include`
/// so it never touches the filesystem.
///
/// The binary loads files via [`parse_file`]; this string entry point is
/// the API for tests and in-memory Buildfiles.
#[allow(dead_code)]
pub fn parse(input: &str) -> Result<BuildFile, String> {
    let mut rules: HashMap<String, Rule> = HashMap::new();
    let mut global_env: HashMap<String, String> = HashMap::new();
    let mut default_target: Option<String> = None;
    parse_into(
        input,
        Path::new("."),
        None,
        &mut rules,
        &mut global_env,
        &mut default_target,
    )?;
    finish_parse(rules, global_env, default_target)
}

/// Parse a Buildfile from disk so `include` paths resolve relative to it.
pub fn parse_file(path: &Path) -> Result<BuildFile, String> {
    let canonical =
        fs::canonicalize(path).map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
    let content = fs::read_to_string(&canonical)
        .map_err(|e| format!("cannot read '{}': {}", path.display(), e))?;
    let base = parent_dir(path);
    let mut ctx = IncludeCtx {
        stack: vec![IncludeFrame {
            display: path_display(path),
            canonical,
        }],
        loaded: HashSet::new(),
    };
    let mut rules: HashMap<String, Rule> = HashMap::new();
    let mut global_env: HashMap<String, String> = HashMap::new();
    let mut default_target: Option<String> = None;
    parse_into(
        &content,
        base,
        Some(&mut ctx),
        &mut rules,
        &mut global_env,
        &mut default_target,
    )?;
    finish_parse(rules, global_env, default_target)
}

struct IncludeFrame {
    display: String,
    canonical: PathBuf,
}

struct IncludeCtx {
    stack: Vec<IncludeFrame>,
    loaded: HashSet<PathBuf>,
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn path_display(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn finish_parse(
    rules: HashMap<String, Rule>,
    global_env: HashMap<String, String>,
    default_target: Option<String>,
) -> Result<BuildFile, String> {
    if rules.is_empty() {
        return Err("Buildfile contains no rules".to_string());
    }
    Ok(BuildFile {
        rules,
        global_env,
        default_target,
    })
}

fn parse_into(
    input: &str,
    base_dir: &Path,
    mut include: Option<&mut IncludeCtx>,
    rules: &mut HashMap<String, Rule>,
    global_env: &mut HashMap<String, String>,
    default_target: &mut Option<String>,
) -> Result<(), String> {
    let mut current_rule: Option<Rule> = None;

    for (line_no, raw_line) in input.lines().enumerate() {
        let line_num = line_no + 1;
        let line = raw_line.trim();

        // blank or comment
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // global directives (not indented)
        if !raw_line.starts_with(' ') && !raw_line.starts_with('\t') {
            // finalize previous rule
            if let Some(r) = current_rule.take() {
                insert_rule(rules, r)?;
            }

            if line == "rule" {
                return Err(format!("line {line_num}: rule has no name"));
            } else if let Some(rest) = line.strip_prefix("rule ") {
                let name = rest.trim().to_string();
                if name.is_empty() {
                    return Err(format!("line {line_num}: rule has no name"));
                }
                let mut rule = Rule::new(name);
                rule.header_line = line_num;
                current_rule = Some(rule);
            } else if let Some(rest) = line.strip_prefix("env ") {
                let (k, v) = parse_kv(rest, line_num)?;
                global_env.insert(k, v);
            } else if let Some(rest) = line.strip_prefix("default ") {
                *default_target = Some(rest.trim().to_string());
            } else if line == "include" {
                return Err(format!("line {line_num}: include has no path"));
            } else if let Some(rest) = line.strip_prefix("include ") {
                let spec = rest.trim();
                if spec.is_empty() {
                    return Err(format!("line {line_num}: include has no path"));
                }
                match include.as_mut() {
                    Some(ctx) => {
                        let from = ctx
                            .stack
                            .last()
                            .map(|f| f.display.clone())
                            .unwrap_or_else(|| "Buildfile".to_string());
                        include_file(spec, base_dir, ctx, rules, global_env, default_target)
                            .map_err(|e| wrap_include_error(line_num, spec, &from, e))?;
                    }
                    None => {
                        return Err(format!(
                            "line {line_num}: include requires a file path; use parse_file"
                        ));
                    }
                }
            } else {
                let token = line.split_whitespace().next().unwrap_or(line);
                const TOP: &[&str] = &["env", "default", "rule", "include"];
                return Err(crate::suggest::with_hint(
                    &format!("line {line_num}: unexpected top-level directive: {line}"),
                    token,
                    TOP,
                ));
            }
        } else {
            // indented line — belongs to current rule
            let rule = current_rule
                .as_mut()
                .ok_or_else(|| format!("line {line_num}: indented line outside of a rule block"))?;

            if let Some(rest) = line.strip_prefix("deps ") {
                extend_unique(&mut rule.deps, split_list(rest));
            } else if let Some(rest) = line.strip_prefix("inputs ") {
                extend_unique(&mut rule.inputs, split_list(rest));
            } else if let Some(rest) = line.strip_prefix("outputs ") {
                extend_unique(&mut rule.outputs, split_list(rest));
            } else if let Some(rest) = line.strip_prefix("env ") {
                let (k, v) = parse_kv(rest, line_num)?;
                rule.env.insert(k, v);
            } else if let Some(rest) = line.strip_prefix("run ") {
                rule.commands.push(rest.to_string());
            } else if let Some(rest) = line.strip_prefix("description ") {
                rule.description = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("phony ") {
                let value = rest.trim();
                if value.eq_ignore_ascii_case("true") {
                    rule.phony = true;
                } else if value.eq_ignore_ascii_case("false") {
                    rule.phony = false;
                } else {
                    return Err(format!(
                        "line {line_num}: phony must be true or false, got: {value}"
                    ));
                }
            } else {
                let token = line.split_whitespace().next().unwrap_or(line);
                const INNER: &[&str] = &[
                    "deps",
                    "inputs",
                    "outputs",
                    "env",
                    "run",
                    "description",
                    "phony",
                ];
                return Err(crate::suggest::with_hint(
                    &format!("line {line_num}: unknown rule directive: {line}"),
                    token,
                    INNER,
                ));
            }
        }
    }

    // finalize last rule
    if let Some(r) = current_rule.take() {
        insert_rule(rules, r)?;
    }

    Ok(())
}

/// Attach the include site and included path to a failed `include`.
///
/// Missing files and cycles become `line N: cannot include 'spec': ...`.
/// Nested parse errors become `line L of spec (included from file:N): ...`.
fn wrap_include_error(line_num: usize, spec: &str, from_file: &str, err: String) -> String {
    if let Some(rest) = err.strip_prefix("line ") {
        if let Some((loc, msg)) = rest.split_once(": ") {
            let first = loc.split_whitespace().next().unwrap_or("");
            if !first.is_empty() && first.chars().all(|c| c.is_ascii_digit()) {
                if let Some(stripped) = loc.strip_suffix(')') {
                    if let Some(idx) = stripped.find(" (included from ") {
                        let head = &stripped[..idx];
                        let inner = &stripped[idx + " (included from ".len()..];
                        return format!(
                            "line {head} (included from {inner}, included from {from_file}:{line_num}): {msg}"
                        );
                    }
                }
                if loc.contains(" of ") {
                    return format!("line {loc} (included from {from_file}:{line_num}): {msg}");
                }
                return format!(
                    "line {loc} of {spec} (included from {from_file}:{line_num}): {msg}"
                );
            }
        }
    }
    if err.starts_with("cannot include ") {
        format!("line {line_num}: {err} (included from {from_file})")
    } else {
        format!("line {line_num}: cannot include '{spec}': {err}")
    }
}

fn include_file(
    spec: &str,
    base_dir: &Path,
    ctx: &mut IncludeCtx,
    rules: &mut HashMap<String, Rule>,
    global_env: &mut HashMap<String, String>,
    default_target: &mut Option<String>,
) -> Result<(), String> {
    let path = base_dir.join(spec);
    let canonical = fs::canonicalize(&path).map_err(|e| format!("cannot include '{spec}': {e}"))?;

    if let Some(pos) = ctx.stack.iter().position(|f| f.canonical == canonical) {
        let mut parts: Vec<&str> = ctx.stack[pos..]
            .iter()
            .map(|f| f.display.as_str())
            .collect();
        parts.push(spec);
        return Err(format!("include cycle: {}", parts.join(" -> ")));
    }

    if ctx.loaded.contains(&canonical) {
        return Ok(());
    }

    let content =
        fs::read_to_string(&canonical).map_err(|e| format!("cannot include '{spec}': {e}"))?;
    let child_base = parent_dir(&path);
    ctx.stack.push(IncludeFrame {
        display: spec.to_string(),
        canonical: canonical.clone(),
    });
    let result = parse_into(
        &content,
        child_base,
        Some(ctx),
        rules,
        global_env,
        default_target,
    );
    ctx.stack.pop();
    if result.is_ok() {
        ctx.loaded.insert(canonical);
    }
    result
}

fn insert_rule(rules: &mut HashMap<String, Rule>, rule: Rule) -> Result<(), String> {
    if rules.contains_key(&rule.name) {
        return Err(format!(
            "line {}: duplicate rule '{}'",
            rule.header_line, rule.name
        ));
    }
    rules.insert(rule.name.clone(), rule);
    Ok(())
}

fn parse_kv(s: &str, line_num: usize) -> Result<(String, String), String> {
    let s = s.trim();
    let eq_pos = s
        .find('=')
        .ok_or_else(|| format!("line {line_num}: expected KEY = VALUE, got: {s}"))?;
    let key = s[..eq_pos].trim().to_string();
    let val = s[eq_pos + 1..].trim().to_string();
    if key.is_empty() {
        return Err(format!("line {line_num}: empty key in env directive"));
    }
    Ok((key, val))
}

fn split_list(s: &str) -> Vec<String> {
    s.split_whitespace()
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// Append names that are not already present. A duplicate edge would
/// raise `in_degree` twice and the build can hang.
fn extend_unique(dst: &mut Vec<String>, extra: Vec<String>) {
    for name in extra {
        if !dst.contains(&name) {
            dst.push(name);
        }
    }
}

/// Expand `$VAR` and `${VAR}` references in a string using the given env map.
pub fn expand_vars(s: &str, env: &HashMap<String, String>) -> String {
    let mut result = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'{' {
                // ${VAR} form
                if let Some(end) = s[i + 2..].find('}') {
                    let var_name = &s[i + 2..i + 2 + end];
                    if let Some(val) = env.get(var_name) {
                        result.push_str(val);
                    }
                    i = i + 2 + end + 1;
                    continue;
                }
            }
            // $VAR form. Scan Unicode scalar values so a name like `café`
            // is consumed whole. Stop at `-` and any other non-name char.
            let start = i + 1;
            let mut end = start;
            for ch in s[start..].chars() {
                if ch.is_alphanumeric() || ch == '_' {
                    end += ch.len_utf8();
                } else {
                    break;
                }
            }
            if end > start {
                let var_name = &s[start..end];
                if let Some(val) = env.get(var_name) {
                    result.push_str(val);
                }
                i = end;
                continue;
            }
        }
        let ch = match s[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        result.push(ch);
        i += ch.len_utf8();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_minimal() {
        let input = "rule hello\n  run echo hello\n";
        let bf = parse(input).unwrap();
        assert_eq!(bf.rules.len(), 1);
        assert_eq!(bf.rules["hello"].commands, vec!["echo hello"]);
    }

    #[test]
    fn test_parse_full() {
        let input = "\
env CC = gcc
env CFLAGS = -Wall

default all

rule all
  deps compile link
  description Build everything
  phony true

rule compile
  inputs src/main.c
  outputs build/main.o
  env EXTRA = -DDEBUG
  run $CC $CFLAGS -c src/main.c -o build/main.o

rule link
  deps compile
  inputs build/main.o
  outputs build/app
  run $CC build/main.o -o build/app
";
        let bf = parse(input).unwrap();
        assert_eq!(bf.rules.len(), 3);
        assert_eq!(bf.global_env["CC"], "gcc");
        assert_eq!(bf.default_target.as_deref(), Some("all"));
        assert!(bf.rules["all"].phony);
        assert_eq!(bf.rules["all"].deps, vec!["compile", "link"]);
        assert_eq!(bf.rules["compile"].inputs, vec!["src/main.c"]);
        assert_eq!(bf.rules["compile"].outputs, vec!["build/main.o"]);
        assert_eq!(bf.rules["compile"].env["EXTRA"], "-DDEBUG");
    }

    #[test]
    fn test_parse_duplicate_rule() {
        let input = "rule a\n  run echo a\nrule a\n  run echo b\n";
        let err = parse(input).unwrap_err();
        assert!(
            err.starts_with("line 3:"),
            "duplicate should name the second rule header, got: {err}"
        );
        assert!(err.contains("duplicate rule"), "got: {err}");
    }

    #[test]
    fn test_parse_empty() {
        assert!(parse("").is_err());
        assert!(parse("# just comments\n").is_err());
    }

    #[test]
    fn test_expand_vars() {
        let mut env = HashMap::new();
        env.insert("CC".to_string(), "gcc".to_string());
        env.insert("FLAGS".to_string(), "-O2".to_string());
        assert_eq!(expand_vars("$CC $FLAGS -c foo.c", &env), "gcc -O2 -c foo.c");
        assert_eq!(expand_vars("${CC} ${FLAGS}", &env), "gcc -O2");
    }

    #[test]
    fn test_expand_vars_missing() {
        let env = HashMap::new();
        assert_eq!(expand_vars("$MISSING test", &env), " test");
    }

    #[test]
    fn test_expand_vars_utf8_literal() {
        let env = HashMap::new();
        assert_eq!(expand_vars("echo café", &env), "echo café");
    }

    #[test]
    fn test_expand_vars_utf8_value() {
        let mut env = HashMap::new();
        env.insert("GREETING".to_string(), "café".to_string());
        assert_eq!(expand_vars("echo $GREETING", &env), "echo café");
    }

    #[test]
    fn test_parse_indented_line_outside_rule() {
        let input = "  run echo orphan\n";
        let err = parse(input).unwrap_err();
        assert!(err.contains("indented line outside of a rule block"));
    }

    #[test]
    fn test_parse_empty_rule_name() {
        // "rule" alone (no name following) should error
        let input = "rule\n  run echo test\n";
        let err = parse(input).unwrap_err();
        assert!(err.contains("rule has no name"));
    }

    #[test]
    fn test_parse_rule_trailing_whitespace_only() {
        // "rule   " (only whitespace after prefix) should also error
        let input = "rule   \n  run echo test\n";
        let err = parse(input).unwrap_err();
        assert!(err.contains("rule has no name"));
    }

    #[test]
    fn test_parse_unknown_top_level_directive() {
        let input = "unknown_directive something\n";
        let err = parse(input).unwrap_err();
        assert!(err.contains("unexpected top-level directive"));
    }

    #[test]
    fn test_parse_unknown_top_level_suggests() {
        let err = parse("rul hello\n").unwrap_err();
        assert!(err.contains("unexpected top-level directive"), "got: {err}");
        assert!(err.contains("did you mean `rule`"), "got: {err}");
    }

    #[test]
    fn test_parse_unknown_rule_directive() {
        let input = "rule a\n  badkey value\n";
        let err = parse(input).unwrap_err();
        assert!(err.contains("unknown rule directive"));
    }

    #[test]
    fn test_parse_unknown_rule_suggests() {
        let err = parse("rule a\n  dep b\n").unwrap_err();
        assert!(err.contains("unknown rule directive"), "got: {err}");
        assert!(err.contains("did you mean `deps`"), "got: {err}");
    }

    #[test]
    fn test_expand_vars_bare_dollar_at_end() {
        let env = HashMap::new();
        // Bare $ at end of string should pass through as literal $
        assert_eq!(expand_vars("hello$", &env), "hello$");
    }

    #[test]
    fn test_expand_vars_unclosed_brace() {
        let env = HashMap::new();
        // ${VAR without closing brace should pass through as literal
        assert_eq!(expand_vars("${UNCLOSED", &env), "${UNCLOSED");
    }

    #[test]
    fn test_parse_env_empty_key() {
        let input = "env  = value\nrule a\n  run echo a\n";
        let err = parse(input).unwrap_err();
        assert!(err.contains("empty key"));
    }

    #[test]
    fn test_expand_vars_double_dollar() {
        let mut env = HashMap::new();
        env.insert("X".to_string(), "val".to_string());
        // First $ sees next char $ (not alphanumeric), passes through as literal $.
        // Second $ sees X, expands to "val". Result: "$val"
        let result = expand_vars("$$X", &env);
        assert_eq!(result, "$val");
    }

    #[test]
    fn test_parse_unicode_rule_name() {
        let input = "rule caf\u{00e9}\n  run echo hello\n";
        let bf = parse(input).unwrap();
        assert!(bf.rules.contains_key("caf\u{00e9}"));
    }

    #[test]
    fn test_parse_many_deps() {
        let mut input = String::from("rule top\n  deps");
        for i in 0..50 {
            input.push_str(&format!(" dep{i}"));
        }
        input.push('\n');
        for i in 0..50 {
            input.push_str(&format!("rule dep{i}\n  run echo {i}\n"));
        }
        let bf = parse(&input).unwrap();
        assert_eq!(bf.rules["top"].deps.len(), 50);
    }

    #[test]
    fn test_parse_env_missing_equals() {
        let input = "env BROKEN\nrule a\n  run echo a\n";
        assert!(parse(input).is_err());
    }

    fn write_temp_build(dir_name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(dir_name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for (name, body) in files {
            fs::write(dir.join(name), body).unwrap();
        }
        dir
    }

    #[test]
    fn test_include_sibling_rule() {
        let dir = write_temp_build(
            "minibuild_test_include_sibling",
            &[
                ("child.mb", "rule child\n  run echo child\n"),
                (
                    "parent.mb",
                    "include child.mb\nrule parent\n  deps child\n  run echo parent\n",
                ),
            ],
        );
        let bf = parse_file(&dir.join("parent.mb")).unwrap();
        assert!(bf.rules.contains_key("child"));
        assert!(bf.rules.contains_key("parent"));
        assert_eq!(bf.rules["parent"].deps, vec!["child"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_cycle() {
        let dir = write_temp_build(
            "minibuild_test_include_cycle",
            &[
                ("a", "include b\nrule ra\n  run echo a\n"),
                ("b", "include a\nrule rb\n  run echo b\n"),
            ],
        );
        let err = parse_file(&dir.join("a")).unwrap_err();
        assert!(err.contains("include cycle: a -> b -> a"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_missing_file() {
        let dir = write_temp_build(
            "minibuild_test_include_missing",
            &[("parent.mb", "include missing.mb\nrule a\n  run echo a\n")],
        );
        let err = parse_file(&dir.join("parent.mb")).unwrap_err();
        assert!(err.contains("cannot include 'missing.mb'"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_missing_reports_line_and_spec() {
        let dir = write_temp_build(
            "minibuild_test_include_missing_line",
            &[(
                "parent.mb",
                "env FOO = bar\ndefault a\ninclude vanished.mb\nrule a\n  run echo a\n",
            )],
        );
        let err = parse_file(&dir.join("parent.mb")).unwrap_err();
        assert!(err.contains("line 3"), "got: {err}");
        assert!(err.contains("vanished.mb"), "got: {err}");
        assert!(err.contains("cannot include 'vanished.mb'"), "got: {err}");
        assert!(err.contains("parent.mb"), "got: {err}");
        assert!(err.contains("included from"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_nested_parse_error_reports_site() {
        let dir = write_temp_build(
            "minibuild_test_include_nested_parse",
            &[
                (
                    "child.mb",
                    "rule child\n  run echo child\nnot_a_directive oops\n",
                ),
                (
                    "parent.mb",
                    "env FOO = bar\ninclude child.mb\nrule parent\n  deps child\n  run echo parent\n",
                ),
            ],
        );
        let err = parse_file(&dir.join("parent.mb")).unwrap_err();
        assert!(err.contains("line 3 of child.mb"), "got: {err}");
        assert!(err.contains("included from parent.mb:2"), "got: {err}");
        assert!(err.contains("unexpected"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_duplicate_rule() {
        let dir = write_temp_build(
            "minibuild_test_include_duplicate",
            &[
                ("child.mb", "rule shared\n  run echo child\n"),
                (
                    "parent.mb",
                    "include child.mb\nrule shared\n  run echo parent\n",
                ),
            ],
        );
        let err = parse_file(&dir.join("parent.mb")).unwrap_err();
        assert!(
            err.starts_with("line 2:"),
            "duplicate should name the parent rule header, got: {err}"
        );
        assert!(err.contains("duplicate rule"), "got: {err}");
        assert!(err.contains("shared"), "got: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_diamond() {
        let dir = write_temp_build(
            "minibuild_test_include_diamond",
            &[
                ("common.mb", "rule shared\n  run echo shared\n"),
                (
                    "b.mb",
                    "include common.mb\nrule b\n  deps shared\n  run echo b\n",
                ),
                (
                    "c.mb",
                    "include common.mb\nrule c\n  deps shared\n  run echo c\n",
                ),
                (
                    "root.mb",
                    "include b.mb\ninclude c.mb\nrule root\n  deps b c\n  run echo root\n",
                ),
            ],
        );
        let bf = parse_file(&dir.join("root.mb")).unwrap();
        assert!(bf.rules.contains_key("shared"));
        assert!(bf.rules.contains_key("b"));
        assert!(bf.rules.contains_key("c"));
        assert!(bf.rules.contains_key("root"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_include_same_file_twice() {
        let dir = write_temp_build(
            "minibuild_test_include_twice",
            &[
                ("child.mb", "rule child\n  run echo child\n"),
                (
                    "parent.mb",
                    "include child.mb\ninclude child.mb\nrule parent\n  deps child\n  run echo parent\n",
                ),
            ],
        );
        let bf = parse_file(&dir.join("parent.mb")).unwrap();
        assert!(bf.rules.contains_key("child"));
        assert!(bf.rules.contains_key("parent"));
        assert_eq!(bf.rules.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_include_rejects_without_filesystem() {
        let err = parse("include x\n").unwrap_err();
        assert!(
            err.contains("include requires a file path; use parse_file"),
            "got: {err}"
        );
        assert!(!err.contains("cannot include"), "got: {err}");
        assert!(!err.contains("cannot read"), "got: {err}");
    }

    #[test]
    fn test_bugfix_parser_repeated_deps() {
        let input = "\
rule top
  deps a b
  deps b c
  run echo top
rule a
  run echo a
rule b
  run echo b
rule c
  run echo c
";
        let bf = parse(input).unwrap();
        assert_eq!(bf.rules["top"].deps, vec!["a", "b", "c"]);
    }

    #[test]
    fn test_bugfix_parser_repeated_inputs() {
        let input = "\
rule compile
  inputs a.c
  inputs b.c
  run echo compile
";
        let bf = parse(input).unwrap();
        assert_eq!(bf.rules["compile"].inputs, vec!["a.c", "b.c"]);
    }

    #[test]
    fn test_bugfix_parser_repeated_outputs() {
        let input = "\
rule compile
  outputs a.o b.o
  outputs b.o c.o
  run echo compile
";
        let bf = parse(input).unwrap();
        assert_eq!(bf.rules["compile"].outputs, vec!["a.o", "b.o", "c.o"]);
    }

    #[test]
    fn test_bugfix_parser_expand_cafe() {
        let mut env = HashMap::new();
        env.insert("caf\u{00e9}".to_string(), "hi".to_string());
        assert_eq!(expand_vars("$caf\u{00e9}", &env), "hi");
    }

    #[test]
    fn test_bugfix_parser_parse_cafe_env() {
        let input = "env caf\u{00e9} = hi\nrule t\n  run echo $caf\u{00e9}\n";
        let bf = parse(input).unwrap();
        assert_eq!(
            bf.global_env.get("caf\u{00e9}").map(String::as_str),
            Some("hi")
        );
        assert_eq!(
            expand_vars(&bf.rules["t"].commands[0], &bf.global_env),
            "echo hi"
        );
    }

    #[test]
    fn test_bugfix_parser_expand_cafe_missing() {
        let env = HashMap::new();
        assert_eq!(expand_vars("$caf\u{00e9}", &env), "");
    }

    #[test]
    fn test_bugfix_parser_expand_cafe_hyphen() {
        let mut env = HashMap::new();
        env.insert("caf\u{00e9}".to_string(), "hi".to_string());
        assert_eq!(expand_vars("$caf\u{00e9}-x", &env), "hi-x");
    }

    #[test]
    fn test_bugfix_parser_phony_yes() {
        let err = parse("rule a\n  phony yes\n  run echo a\n").unwrap_err();
        assert!(err.contains("true") && err.contains("false"), "got: {err}");
    }

    #[test]
    fn test_bugfix_parser_phony_true() {
        let bf = parse("rule a\n  phony true\n  run echo a\n").unwrap();
        assert!(bf.rules["a"].phony);
    }

    #[test]
    fn test_bugfix_parser_phony_false() {
        let bf = parse("rule a\n  phony FALSE\n  run echo a\n").unwrap();
        assert!(!bf.rules["a"].phony);
    }
}
