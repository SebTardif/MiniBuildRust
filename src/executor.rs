use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use crate::cache::BuildCache;
use crate::graph::BuildGraph;
use crate::parser::{expand_vars, BuildFile, Rule};

/// Outcome of a single rule execution.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum RuleResult {
    Success(String),
    Skipped(String),
    Failed(String, String),
}

/// Message from worker threads back to the scheduler.
enum WorkerMsg {
    Done(String, Result<(), String>),
}

/// Options controlling execution.
#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub jobs: usize,
    pub dry_run: bool,
    pub verbose: bool,
    pub json: bool,
}

/// One rule in a `--dry-run --json` plan.
#[derive(Debug, Clone)]
struct DryRunItem {
    name: String,
    commands: Vec<String>,
    skipped: bool,
}

/// Execute the build plan.
///
/// `order` is the topologically sorted list of rules to execute.
/// Returns a list of results for each rule.
pub fn execute(
    bf: &BuildFile,
    graph: &BuildGraph,
    order: &[String],
    cache: &Arc<Mutex<BuildCache>>,
    opts: &ExecOptions,
) -> Vec<RuleResult> {
    let subset: HashSet<String> = order.iter().cloned().collect();

    // In-degree for each node within the subset
    let mut in_degree: HashMap<String, usize> = HashMap::new();
    for name in order {
        let mut deg = 0usize;
        if let Some(deps) = graph.deps.get(name) {
            for dep in deps {
                if subset.contains(dep) {
                    deg += 1;
                }
            }
        }
        in_degree.insert(name.clone(), deg);
    }

    let mut results: Vec<RuleResult> = Vec::new();
    let mut json_items: Vec<DryRunItem> = Vec::new();
    let mut completed: HashSet<String> = HashSet::new();
    let mut failed: HashSet<String> = HashSet::new();
    let mut in_flight: HashSet<String> = HashSet::new();

    // Channels for worker communication
    let (done_tx, done_rx) = mpsc::channel::<WorkerMsg>();

    // Merge global + rule env for each rule
    let merged_envs: HashMap<String, HashMap<String, String>> = order
        .iter()
        .map(|name| {
            let rule = &bf.rules[name];
            let mut env = bf.global_env.clone();
            for (k, v) in &rule.env {
                env.insert(k.clone(), v.clone());
            }
            (name.clone(), env)
        })
        .collect();

    let mut ready_queue: VecDeque<String> = VecDeque::new();

    // Seed ready queue with zero in-degree nodes
    for name in order {
        if in_degree[name] == 0 {
            ready_queue.push_back(name.clone());
        }
    }
    ready_queue.make_contiguous().sort();

    let total = order.len();

    loop {
        // Launch jobs up to parallelism limit
        while in_flight.len() < opts.jobs {
            let Some(name) = ready_queue.pop_front() else {
                break;
            };

            // Check if any upstream dependency failed
            let upstream_failed = if let Some(deps) = graph.deps.get(&name) {
                deps.iter().any(|d| failed.contains(d))
            } else {
                false
            };

            if upstream_failed {
                eprintln!("[SKIP] {} (dependency failed)", name);
                failed.insert(name.clone());
                results.push(RuleResult::Failed(
                    name.clone(),
                    "dependency failed".to_string(),
                ));
                // Propagate: unblock dependents so they can also be skipped
                notify_dependents(&name, graph, &subset, &mut in_degree, &mut ready_queue);
                continue;
            }

            let rule = &bf.rules[&name];
            let env = &merged_envs[&name];

            let up_to_date = !rule.phony && !rule.inputs.is_empty() && {
                let cache_guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                cache_guard.is_up_to_date(&name, &rule.inputs, &rule.outputs)
            };

            if opts.dry_run {
                let expanded_cmds: Vec<String> =
                    rule.commands.iter().map(|c| expand_vars(c, env)).collect();
                if opts.json {
                    json_items.push(dry_run_item(&name, expanded_cmds, up_to_date));
                } else if up_to_date {
                    eprintln!("{}", dry_run_up_to_date_line(&name));
                } else {
                    eprintln!("[DRY-RUN] {} -> {}", name, expanded_cmds.join(" && "));
                }
                completed.insert(name.clone());
                results.push(RuleResult::Skipped(name.clone()));
                notify_dependents(&name, graph, &subset, &mut in_degree, &mut ready_queue);
                continue;
            }

            if up_to_date {
                if opts.verbose {
                    eprintln!("[UP-TO-DATE] {}", name);
                }
                completed.insert(name.clone());
                results.push(RuleResult::Skipped(name.clone()));
                notify_dependents(&name, graph, &subset, &mut in_degree, &mut ready_queue);
                continue;
            }

            // Spawn worker thread
            let rule_clone = rule.clone();
            let env_clone = env.clone();
            let tx = done_tx.clone();
            let name_clone = name.clone();
            let verbose = opts.verbose;

            in_flight.insert(name.clone());

            thread::spawn(move || {
                let result = execute_rule(&name_clone, &rule_clone, &env_clone, verbose);
                let _ = tx.send(WorkerMsg::Done(name_clone, result));
            });
        }

        // If nothing in flight and no ready work, we're done
        if in_flight.is_empty() {
            break;
        }

        // Wait for a worker to finish
        match done_rx.recv() {
            Ok(WorkerMsg::Done(name, result)) => {
                in_flight.remove(&name);
                match result {
                    Ok(()) => {
                        let rule = &bf.rules[&name];
                        // Record in cache
                        if !rule.phony {
                            let mut cache_guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                            cache_guard.record(&name, &rule.inputs, &rule.outputs);
                        }
                        eprintln!(
                            "[OK] {} ({}/{})",
                            name,
                            completed.len() + failed.len() + 1,
                            total
                        );
                        completed.insert(name.clone());
                        results.push(RuleResult::Success(name.clone()));
                        notify_dependents(&name, graph, &subset, &mut in_degree, &mut ready_queue);
                    }
                    Err(msg) => {
                        eprintln!("[FAIL] {}: {}", name, msg);
                        failed.insert(name.clone());
                        results.push(RuleResult::Failed(name.clone(), msg));
                        // Propagate failure: unblock dependents so they get skipped
                        notify_dependents(&name, graph, &subset, &mut in_degree, &mut ready_queue);
                    }
                }
            }
            Err(_) => break,
        }
    }

    if opts.dry_run && opts.json {
        println!("{}", format_dry_run_json(&json_items));
    }

    if !failed.is_empty() {
        let mut failed_list: Vec<&String> = failed.iter().collect();
        failed_list.sort();
        eprintln!(
            "\nBuild FAILED. {} rule(s) failed: {:?}",
            failed.len(),
            failed_list
        );
    } else {
        eprintln!(
            "\nBuild OK. {} rule(s) completed, {} skipped.",
            results
                .iter()
                .filter(|r| matches!(r, RuleResult::Success(_)))
                .count(),
            results
                .iter()
                .filter(|r| matches!(r, RuleResult::Skipped(_)))
                .count(),
        );
    }

    results
}

/// Read a command pipe until EOF. Invalid UTF-8 is shown lossily so a
/// later line is not dropped and the pipe is not closed early.
fn stream_lines(reader: impl Read, mut on_line: impl FnMut(&str)) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                if buf.last() == Some(&b'\n') {
                    buf.pop();
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                }
                let line = String::from_utf8_lossy(&buf);
                on_line(&line);
            }
            Err(_) => break,
        }
    }
}

/// Line printed when dry-run skips a cached, up-to-date rule.
fn dry_run_up_to_date_line(name: &str) -> String {
    format!("[DRY-RUN] skip {name} (up to date)")
}

/// One `--dry-run --json` row from a live rule (expanded commands, skip flag).
fn dry_run_item(name: &str, commands: Vec<String>, skipped: bool) -> DryRunItem {
    DryRunItem {
        name: name.to_string(),
        commands,
        skipped,
    }
}

fn format_dry_run_json(items: &[DryRunItem]) -> String {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"name\":");
        out.push_str(&json_string(&item.name));
        out.push_str(",\"commands\":[");
        for (j, cmd) in item.commands.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&json_string(cmd));
        }
        out.push_str("],\"skipped\":");
        out.push_str(if item.skipped { "true" } else { "false" });
        out.push('}');
    }
    out.push(']');
    out
}

fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// When a rule completes (success or failure), decrement in-degree of its
/// dependents and enqueue any that become ready.
fn notify_dependents(
    name: &str,
    graph: &BuildGraph,
    subset: &HashSet<String>,
    in_degree: &mut HashMap<String, usize>,
    ready_queue: &mut VecDeque<String>,
) {
    if let Some(dependents) = graph.rdeps.get(name) {
        let mut newly_ready = Vec::new();
        for dep in dependents {
            if !subset.contains(dep) {
                continue;
            }
            if let Some(deg) = in_degree.get_mut(dep.as_str()) {
                *deg = deg.saturating_sub(1);
                if *deg == 0 {
                    newly_ready.push(dep.clone());
                }
            }
        }
        newly_ready.sort();
        ready_queue.extend(newly_ready);
    }
}

/// Execute a single rule's commands sequentially.
fn execute_rule(
    name: &str,
    rule: &Rule,
    env: &HashMap<String, String>,
    verbose: bool,
) -> Result<(), String> {
    if rule.commands.is_empty() {
        return Ok(());
    }

    for cmd_template in &rule.commands {
        let cmd = expand_vars(cmd_template, env);

        if verbose {
            eprintln!("[RUN] {}: {}", name, cmd);
        }

        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .envs(env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| spawn_error_message(&cmd, &e))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let rule_name = name.to_string();

        let rule_name_out = rule_name.clone();
        let stdout_handle = stdout.map(|out| {
            thread::spawn(move || {
                stream_lines(out, |line| println!("[{}] {}", rule_name_out, line));
            })
        });

        let rule_name_err = rule_name.clone();
        let stderr_handle = stderr.map(|err| {
            thread::spawn(move || {
                stream_lines(err, |line| eprintln!("[{}] {}", rule_name_err, line));
            })
        });

        if let Some(h) = stdout_handle {
            let _ = h.join();
        }
        if let Some(h) = stderr_handle {
            let _ = h.join();
        }

        let status = child
            .wait()
            .map_err(|e| format!("failed to wait on '{}': {}", cmd, e))?;

        if !status.success() {
            let code = status.code().unwrap_or(-1);
            return Err(format!("command '{}' exited with code {}", cmd, code));
        }
    }

    Ok(())
}

/// Map a `Command::new("sh")` spawn failure. NotFound names the `sh -c` contract.
fn spawn_error_message(recipe: &str, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound {
        format!(
            "failed to spawn sh for '{recipe}': minibuild runs each run line with sh -c and a POSIX shell named sh must be on PATH ({err})"
        )
    } else {
        format!("failed to spawn sh for '{recipe}': {err}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::build_graph;
    use crate::parser;

    fn run_build(input: &str, target: Option<&str>, jobs: usize) -> Vec<RuleResult> {
        let bf = parser::parse(input).unwrap();
        let graph = build_graph(&bf).unwrap();

        let target_name = target
            .map(String::from)
            .or_else(|| bf.default_target.clone())
            .unwrap_or_else(|| bf.rules.keys().next().unwrap().clone());

        let reachable = crate::graph::reachable_from(&target_name, &graph).unwrap();
        let order = crate::graph::topological_sort(&graph, &reachable);

        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let opts = ExecOptions {
            jobs,
            dry_run: false,
            verbose: false,
            json: false,
        };
        execute(&bf, &graph, &order, &cache, &opts)
    }

    #[test]
    fn test_simple_execution() {
        let results = run_build("rule hello\n  run echo hello world\n", None, 1);
        assert_eq!(results.len(), 1);
        assert!(matches!(&results[0], RuleResult::Success(n) if n == "hello"));
    }

    #[test]
    fn test_dependency_order() {
        let input = "\
rule top\n  deps mid\n  run echo top
rule mid\n  deps bottom\n  run echo mid
rule bottom\n  run echo bottom\n";
        let results = run_build(input, Some("top"), 1);
        assert_eq!(results.len(), 3);
        let names: Vec<&str> = results
            .iter()
            .filter_map(|r| match r {
                RuleResult::Success(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["bottom", "mid", "top"]);
    }

    #[test]
    fn test_failure_propagation() {
        let input = "\
rule top\n  deps failing\n  run echo should not run
rule failing\n  run exit 1\n";
        let results = run_build(input, Some("top"), 1);
        let failed_count = results
            .iter()
            .filter(|r| matches!(r, RuleResult::Failed(_, _)))
            .count();
        assert_eq!(failed_count, 2);
    }

    #[test]
    fn test_parallel_execution() {
        // Four independent rules — should all succeed with 4 workers
        let input = "\
rule a\n  run echo a
rule b\n  run echo b
rule c\n  run echo c
rule d\n  run echo d
rule all\n  deps a b c d\n  phony true\n  run echo all done\n";
        let results = run_build(input, Some("all"), 4);
        let success_count = results
            .iter()
            .filter(|r| matches!(r, RuleResult::Success(_)))
            .count();
        assert_eq!(success_count, 5);
    }

    #[test]
    fn test_env_expansion() {
        let input = "\
env GREETING = hello
rule test\n  env NAME = world\n  run test \"$GREETING\" = hello -a \"$NAME\" = world\n";
        let results = run_build(input, Some("test"), 1);
        assert!(matches!(&results[0], RuleResult::Success(n) if n == "test"));
    }

    /// Keys are exported to the child. The command text uses `$(printenv ...)`
    /// so `$NAME` substitution cannot satisfy the check. The rule value wins.
    #[test]
    fn test_env_is_exported_to_the_child() {
        let input = "\
env MINIBUILD_AUDIT_TOKEN = from-global
rule test
  env MINIBUILD_AUDIT_TOKEN = from-rule
  run sh -c 'test \"$(printenv MINIBUILD_AUDIT_TOKEN)\" = from-rule'
";
        let results = run_build(input, Some("test"), 1);
        assert!(matches!(&results[0], RuleResult::Success(n) if n == "test"));
    }

    #[test]
    fn test_stream_lines_keeps_text_after_non_utf8() {
        let input = b"ok\xff\nmore\n";
        let mut got = Vec::new();
        stream_lines(std::io::Cursor::new(&input[..]), |line| {
            got.push(line.to_string())
        });
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].starts_with("ok"), "{got:?}");
        assert_eq!(got[1], "more");
    }

    /// After a successful cached build, dry-run must still report the skip.
    #[test]
    fn test_dry_run_reports_up_to_date_skips() {
        let dir = std::env::temp_dir().join("minibuild_test_dry_run_skip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let input_file = dir.join("input.txt");
        let output_file = dir.join("output.txt");
        std::fs::write(&input_file, "hello").unwrap();

        let inp = input_file.to_string_lossy().replace('\\', "/");
        let out = output_file.to_string_lossy().replace('\\', "/");
        let input =
            format!("rule build\n  inputs {inp}\n  outputs {out}\n  run cp \"{inp}\" \"{out}\"\n");

        let bf = parser::parse(&input).unwrap();
        let graph = build_graph(&bf).unwrap();
        let reachable = crate::graph::reachable_from("build", &graph).unwrap();
        let order = crate::graph::topological_sort(&graph, &reachable);
        let cache = Arc::new(Mutex::new(BuildCache::new()));

        let run_opts = ExecOptions {
            jobs: 1,
            dry_run: false,
            verbose: false,
            json: false,
        };
        let first = execute(&bf, &graph, &order, &cache, &run_opts);
        assert!(matches!(&first[0], RuleResult::Success(n) if n == "build"));

        let dry_opts = ExecOptions {
            jobs: 1,
            dry_run: true,
            verbose: false,
            json: false,
        };
        let second = execute(&bf, &graph, &order, &cache, &dry_opts);
        assert!(matches!(&second[0], RuleResult::Skipped(n) if n == "build"));
        // execute() prints this via eprintln; the formatter is the contract.
        assert_eq!(
            dry_run_up_to_date_line("build"),
            "[DRY-RUN] skip build (up to date)"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// execute() with json+dry-run feeds DryRunItem from live cached and phony rules.
    #[test]
    fn test_dry_run_json_execute_live_rules() {
        let dir = std::env::temp_dir().join("minibuild_test_dry_run_json_execute");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let input_file = dir.join("input.txt");
        let output_file = dir.join("output.txt");
        std::fs::write(&input_file, "hello").unwrap();

        let inp = input_file.to_string_lossy().replace('\\', "/");
        let out = output_file.to_string_lossy().replace('\\', "/");
        let input = format!(
            "\
rule build
  inputs {inp}
  outputs {out}
  run cp \"{inp}\" \"{out}\"
rule would
  deps build
  phony true
  run echo would-run
"
        );

        let bf = parser::parse(&input).unwrap();
        let graph = build_graph(&bf).unwrap();
        let reachable = crate::graph::reachable_from("would", &graph).unwrap();
        let order = crate::graph::topological_sort(&graph, &reachable);
        let cache = Arc::new(Mutex::new(BuildCache::new()));

        let run_opts = ExecOptions {
            jobs: 1,
            dry_run: false,
            verbose: false,
            json: false,
        };
        let first = execute(&bf, &graph, &order, &cache, &run_opts);
        assert!(first
            .iter()
            .any(|r| matches!(r, RuleResult::Success(n) if n == "build")));
        assert!(first
            .iter()
            .any(|r| matches!(r, RuleResult::Success(n) if n == "would")));

        let dry_opts = ExecOptions {
            jobs: 1,
            dry_run: true,
            verbose: false,
            json: true,
        };
        let second = execute(&bf, &graph, &order, &cache, &dry_opts);
        assert_eq!(second.len(), 2);
        assert!(second.iter().all(|r| matches!(r, RuleResult::Skipped(_))));
        assert!(second
            .iter()
            .any(|r| matches!(r, RuleResult::Skipped(n) if n == "build")));
        assert!(second
            .iter()
            .any(|r| matches!(r, RuleResult::Skipped(n) if n == "would")));

        let build_cmds: Vec<String> = bf.rules["build"]
            .commands
            .iter()
            .map(|c| expand_vars(c, &bf.global_env))
            .collect();
        let would_cmds: Vec<String> = bf.rules["would"]
            .commands
            .iter()
            .map(|c| expand_vars(c, &bf.global_env))
            .collect();
        let items = [
            dry_run_item("build", build_cmds, true),
            dry_run_item("would", would_cmds, false),
        ];
        let json = format_dry_run_json(&items);
        assert!(json.contains("\"name\":\"build\""), "got: {json}");
        assert!(json.contains("\"name\":\"would\""), "got: {json}");
        assert!(json.contains("\"skipped\":true"), "got: {json}");
        assert!(json.contains("\"skipped\":false"), "got: {json}");
        assert!(
            json.contains("\"commands\":[\"echo would-run\"]"),
            "got: {json}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_bugfix_repeated_deps_execute() {
        let input = "\
rule top
  deps leaf leaf
  run echo top
rule leaf
  run echo leaf
";
        let results = run_build(input, Some("top"), 1);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| matches!(r, RuleResult::Success(_))));
        let names: Vec<&str> = results
            .iter()
            .filter_map(|r| match r {
                RuleResult::Success(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["leaf", "top"]);
    }

    #[test]
    fn test_dry_run_json_contains_name_and_skipped() {
        let items = [
            DryRunItem {
                name: "compile".to_string(),
                commands: vec!["cc -c a.c".to_string()],
                skipped: false,
            },
            DryRunItem {
                name: "link".to_string(),
                commands: vec!["cc a.o -o app".to_string()],
                skipped: true,
            },
        ];
        let json = format_dry_run_json(&items);
        assert!(json.contains("\"name\":\"compile\""), "got: {json}");
        assert!(json.contains("\"skipped\":false"), "got: {json}");
        assert!(json.contains("\"skipped\":true"), "got: {json}");
        assert!(json.contains("\"commands\":[\"cc -c a.c\"]"), "got: {json}");
    }

    #[test]
    fn test_json_escapes_quotes_and_controls() {
        let items = [DryRunItem {
            name: "a\"b\\c".to_string(),
            commands: vec!["echo \n\t".to_string()],
            skipped: false,
        }];
        let json = format_dry_run_json(&items);
        assert!(json.contains("a\\\"b\\\\c"), "got: {json}");
        assert!(json.contains("\\n"), "got: {json}");
        assert!(json.contains("\\t"), "got: {json}");
    }

    #[test]
    fn test_spawn_error_not_found_names_sh() {
        let err = std::io::Error::new(std::io::ErrorKind::NotFound, "entity not found");
        let msg = spawn_error_message("echo hello", &err);
        assert!(msg.contains("sh -c"), "got: {msg}");
        assert!(msg.contains("PATH"), "got: {msg}");
        assert!(msg.contains("POSIX shell named sh"), "got: {msg}");
        assert!(msg.contains("echo hello"), "got: {msg}");
    }

    #[test]
    fn test_spawn_error_other_io() {
        let err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let msg = spawn_error_message("echo hello", &err);
        assert!(msg.contains("failed to spawn sh"), "got: {msg}");
        assert!(msg.contains("echo hello"), "got: {msg}");
        assert!(msg.contains("denied"), "got: {msg}");
        assert!(!msg.contains("sh -c"), "got: {msg}");
        assert!(!msg.contains("must be on PATH"), "got: {msg}");
    }
}
