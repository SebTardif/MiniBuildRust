mod cache;
mod cli;
mod executor;
mod graph;
mod parser;
mod suggest;

use std::path::Path;
use std::process;
use std::sync::{Arc, Mutex};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match cli::parse_args(&args) {
        Ok(cli::ParseOutcome::Run(c)) => c,
        Ok(cli::ParseOutcome::Info(msg)) => {
            println!("{}", msg);
            return;
        }
        Err(msg) => {
            eprintln!("{}", msg);
            process::exit(1);
        }
    };

    // Clean mode: `--clean --dry-run` plans a full rebuild but keeps the file.
    if cli.clean {
        match apply_clean(true, cli.dry_run, Path::new(".")) {
            Ok(true) => eprintln!("Cache cleaned."),
            Ok(false) => eprintln!("would clean cache"),
            Err(msg) => {
                eprintln!("error: {msg}");
                process::exit(1);
            }
        }
    }

    // Parse from disk so include paths resolve relative to the file.
    let bf = match parser::parse_file(Path::new(&cli.file)) {
        Ok(bf) => bf,
        Err(e) => {
            eprintln!("error: {}", e);
            process::exit(1);
        }
    };

    if cli.list {
        for name in list_rule_names(&bf) {
            println!("{name}");
        }
        return;
    }

    // Determine target
    let target = cli
        .target
        .clone()
        .or_else(|| bf.default_target.clone())
        .unwrap_or_else(|| {
            let names: Vec<&str> = bf.rules.keys().map(String::as_str).collect();
            eprintln!("{}", missing_target_message(&names));
            process::exit(1);
        });

    // Build graph
    let g = match graph::build_graph(&bf) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("graph error: {}", e);
            process::exit(1);
        }
    };

    // Find reachable rules
    let reachable = match graph::reachable_from(&target, &g) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {}", e);
            process::exit(1);
        }
    };

    // Topological sort
    let order = graph::topological_sort(&g, &reachable);

    eprintln!("jobs: {}", cli.jobs);
    if cli.verbose {
        eprintln!("Execution order: {:?}", order);
    }

    // `--clean` uses an empty in-memory cache so the plan is a full rebuild.
    // `--clean --dry-run` does not load or rewrite the on-disk file.
    let cache = if cli.clean {
        Arc::new(Mutex::new(cache::BuildCache::new()))
    } else {
        Arc::new(Mutex::new(cache::BuildCache::load(Path::new("."))))
    };

    // Execute
    let opts = executor::ExecOptions {
        jobs: cli.jobs,
        dry_run: cli.dry_run,
        verbose: cli.verbose,
        json: cli.json,
    };

    let results = executor::execute(&bf, &g, &order, &cache, &opts);

    // Save cache
    if !cli.dry_run {
        if let Err(e) = cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .save(Path::new("."))
        {
            eprintln!("warning: failed to save cache: {}", e);
        }
    }

    // Exit with failure if any rule failed
    let failures: Vec<_> = results
        .iter()
        .filter_map(|r| match r {
            executor::RuleResult::Failed(name, reason) => Some((name, reason)),
            _ => None,
        })
        .collect();
    if !failures.is_empty() {
        process::exit(1);
    }
}

/// Delete `.minibuild_cache` only when `--clean` is set and this is not a dry-run.
/// `Ok(true)` means the clean succeeded, including when the file was already gone.
/// `Ok(false)` means this call did not try to delete the file.
fn apply_clean(clean: bool, dry_run: bool, dir: &Path) -> Result<bool, String> {
    if !clean || dry_run {
        return Ok(false);
    }
    cache::BuildCache::clean(dir).map_err(|e| format!("failed to clean cache: {e}"))?;
    Ok(true)
}

/// Sorted rule names from a parsed Buildfile. `--list` prints these and exits.
fn list_rule_names(bf: &parser::BuildFile) -> Vec<String> {
    let mut names: Vec<String> = bf.rules.keys().cloned().collect();
    names.sort();
    names
}

fn missing_target_message(rule_names: &[&str]) -> String {
    if rule_names.is_empty() {
        return "error: no target specified and no default target in build file".to_string();
    }
    let mut names: Vec<&str> = rule_names.to_vec();
    names.sort_unstable();
    format!(
        "error: no target specified and no default target in build file (available: {})",
        names.join(", ")
    )
}

#[cfg(test)]
mod integration_tests {
    use std::collections::HashSet;
    use std::fs;
    use std::sync::{Arc, Mutex};

    use crate::cache::BuildCache;
    use crate::executor::{self, ExecOptions, RuleResult};
    use crate::graph;
    use crate::parser;

    /// Helper: parse, build graph, sort, execute — return results.
    fn full_build(
        input: &str,
        target: &str,
        jobs: usize,
        cache: &Arc<Mutex<BuildCache>>,
    ) -> Vec<RuleResult> {
        let bf = parser::parse(input).unwrap();
        let g = graph::build_graph(&bf).unwrap();
        let reachable = graph::reachable_from(target, &g).unwrap();
        let order = graph::topological_sort(&g, &reachable);
        let opts = ExecOptions {
            jobs,
            dry_run: false,
            verbose: false,
            json: false,
        };
        executor::execute(&bf, &g, &order, cache, &opts)
    }

    /// Diamond dependency: A→B, A→C, B→D, C→D
    #[test]
    fn test_diamond_dependency() {
        let input = "\
rule a
  deps b c
  run echo a

rule b
  deps d
  run echo b

rule c
  deps d
  run echo c

rule d
  run echo d
";
        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let results = full_build(input, "a", 4, &cache);

        let successes: Vec<&str> = results
            .iter()
            .filter_map(|r| match r {
                RuleResult::Success(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(successes.len(), 4);
        // d must come before b and c; b and c before a
        let pos = |name: &str| successes.iter().position(|&n| n == name).unwrap();
        assert!(pos("d") < pos("b"));
        assert!(pos("d") < pos("c"));
        assert!(pos("b") < pos("a"));
        assert!(pos("c") < pos("a"));
    }

    /// Large graph: 100+ rules in a chain.
    #[test]
    fn test_large_chain_graph() {
        let mut input = String::new();
        let n = 120;
        for i in 0..n {
            if i == 0 {
                input.push_str(&format!("rule r{}\n  run echo r{}\n", i, i));
            } else {
                input.push_str(&format!(
                    "rule r{}\n  deps r{}\n  run echo r{}\n",
                    i,
                    i - 1,
                    i
                ));
            }
        }
        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let results = full_build(&input, &format!("r{}", n - 1), 8, &cache);

        let success_count = results
            .iter()
            .filter(|r| matches!(r, RuleResult::Success(_)))
            .count();
        assert_eq!(success_count, n);
    }

    /// Large fan-out graph: 100+ independent rules under one parent.
    #[test]
    fn test_large_fanout_graph() {
        let n = 110;
        let mut input = String::new();

        let dep_list: Vec<String> = (0..n).map(|i| format!("leaf{}", i)).collect();
        input.push_str(&format!(
            "rule root\n  deps {}\n  phony true\n  run echo done\n",
            dep_list.join(" ")
        ));

        for i in 0..n {
            input.push_str(&format!("rule leaf{}\n  run echo leaf{}\n", i, i));
        }

        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let results = full_build(&input, "root", 16, &cache);

        let success_count = results
            .iter()
            .filter(|r| matches!(r, RuleResult::Success(_)))
            .count();
        assert_eq!(success_count, n + 1);
    }

    /// Incremental rebuild: second run should skip unchanged rules.
    #[test]
    fn test_incremental_rebuild() {
        let dir = std::env::temp_dir().join("minibuild_test_incremental");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let input_file = dir.join("input.txt");
        let output_file = dir.join("output.txt");
        fs::write(&input_file, "hello").unwrap();

        // Use forward-slash paths for shell compatibility on all platforms
        let inp = input_file.to_string_lossy().replace('\\', "/");
        let out = output_file.to_string_lossy().replace('\\', "/");

        let input =
            format!("rule build\n  inputs {inp}\n  outputs {out}\n  run cp \"{inp}\" \"{out}\"\n",);

        let cache = Arc::new(Mutex::new(BuildCache::new()));

        // First build
        let results1 = full_build(&input, "build", 1, &cache);
        assert!(matches!(&results1[0], RuleResult::Success(_)));
        assert!(output_file.exists());

        // Second build should skip (inputs unchanged)
        let results2 = full_build(&input, "build", 1, &cache);
        assert!(matches!(&results2[0], RuleResult::Skipped(_)));

        // Modify input then rebuild
        std::thread::sleep(std::time::Duration::from_millis(2100));
        fs::write(&input_file, "changed").unwrap();

        let results3 = full_build(&input, "build", 1, &cache);
        assert!(matches!(&results3[0], RuleResult::Success(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    /// Failure propagation: if a deep dependency fails, all downstream are skipped.
    #[test]
    fn test_failure_propagation_chain() {
        let input = "\
rule top
  deps mid
  run echo top

rule mid
  deps bottom
  run echo mid

rule bottom
  run exit 1
";
        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let results = full_build(input, "top", 1, &cache);

        // bottom fails, mid and top should be marked as failed (dependency failed)
        let failed_names: HashSet<&str> = results
            .iter()
            .filter_map(|r| match r {
                RuleResult::Failed(n, _) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        assert!(failed_names.contains("bottom"));
        assert!(failed_names.contains("mid"));
        assert!(failed_names.contains("top"));
    }

    /// Partial failure: independent branches should still succeed.
    #[test]
    fn test_partial_failure() {
        let input = "\
rule all
  deps good_branch bad_branch
  phony true
  run echo all

rule good_branch
  run echo success

rule bad_branch
  run exit 1
";
        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let results = full_build(input, "all", 4, &cache);

        let succeeded: HashSet<&str> = results
            .iter()
            .filter_map(|r| match r {
                RuleResult::Success(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        let failed: HashSet<&str> = results
            .iter()
            .filter_map(|r| match r {
                RuleResult::Failed(n, _) => Some(n.as_str()),
                _ => None,
            })
            .collect();

        assert!(succeeded.contains("good_branch"));
        assert!(failed.contains("bad_branch"));
        assert!(failed.contains("all"));
    }

    /// Dry run should not execute anything.
    #[test]
    fn test_dry_run() {
        let input = "rule test\n  run echo should not print\n";
        let bf = parser::parse(input).unwrap();
        let g = graph::build_graph(&bf).unwrap();
        let reachable = graph::reachable_from("test", &g).unwrap();
        let order = graph::topological_sort(&g, &reachable);
        let cache = Arc::new(Mutex::new(BuildCache::new()));
        let opts = ExecOptions {
            jobs: 1,
            dry_run: true,
            verbose: false,
            json: false,
        };
        let results = executor::execute(&bf, &g, &order, &cache, &opts);
        // Should be skipped, not executed
        assert!(matches!(&results[0], RuleResult::Skipped(_)));
    }

    /// Phony rules should never be skipped by cache.
    #[test]
    fn test_phony_never_cached() {
        let dir = std::env::temp_dir().join("minibuild_test_phony_never_cached");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let input_file = dir.join("input.txt");
        let output_file = dir.join("output.txt");
        fs::write(&input_file, "hello").unwrap();

        let inp = input_file.to_string_lossy().replace('\\', "/");
        let out = output_file.to_string_lossy().replace('\\', "/");

        let cache = Arc::new(Mutex::new(BuildCache::new()));
        cache
            .lock()
            .unwrap()
            .record("always_run", std::slice::from_ref(&inp), &[]);

        let phony = format!("rule always_run\n  phony true\n  inputs {inp}\n  run echo running\n");
        let results1 = full_build(&phony, "always_run", 1, &cache);
        assert!(matches!(&results1[0], RuleResult::Success(_)));

        let results2 = full_build(&phony, "always_run", 1, &cache);
        assert!(matches!(&results2[0], RuleResult::Success(_)));

        let cached =
            format!("rule cached\n  inputs {inp}\n  outputs {out}\n  run cp \"{inp}\" \"{out}\"\n");
        let results3 = full_build(&cached, "cached", 1, &cache);
        assert!(matches!(&results3[0], RuleResult::Success(_)));
        let results4 = full_build(&cached, "cached", 1, &cache);
        assert!(matches!(&results4[0], RuleResult::Skipped(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_list_rule_names_matches_parse_keys() {
        let input = "\
rule zebra
  run echo z

rule apple
  run echo a

rule middle
  run echo m
";
        let bf = parser::parse(input).unwrap();
        let listed = super::list_rule_names(&bf);
        let mut keys: Vec<String> = bf.rules.keys().cloned().collect();
        keys.sort();
        assert_eq!(listed, keys);
        assert_eq!(listed, vec!["apple", "middle", "zebra"]);
    }

    #[test]
    fn test_missing_target_message_lists_rules() {
        let msg = super::missing_target_message(&["compile", "all"]);
        assert!(msg.contains("no target specified"), "got: {msg}");
        assert!(msg.contains("available: all, compile"), "got: {msg}");
    }

    #[test]
    fn test_missing_target_message_empty() {
        let msg = super::missing_target_message(&[]);
        assert!(msg.contains("no target specified"), "got: {msg}");
        assert!(!msg.contains("available:"), "got: {msg}");
    }

    #[test]
    fn test_apply_clean_dry_run_keeps_file() {
        let dir = std::env::temp_dir().join("minibuild_test_apply_clean_dry_run");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cache_path = dir.join(".minibuild_cache");
        fs::write(&cache_path, "RULE test\n").unwrap();

        assert!(!super::apply_clean(true, true, &dir).unwrap());
        assert!(cache_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_apply_clean_deletes_file() {
        let dir = std::env::temp_dir().join("minibuild_test_apply_clean_deletes");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cache_path = dir.join(".minibuild_cache");
        fs::write(&cache_path, "RULE test\n").unwrap();

        assert!(super::apply_clean(true, false, &dir).unwrap());
        assert!(!cache_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_apply_clean_fails_when_cache_path_is_a_directory() {
        let dir = std::env::temp_dir().join("minibuild_test_apply_clean_dir");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".minibuild_cache")).unwrap();

        let err = super::apply_clean(true, false, &dir).unwrap_err();
        assert!(err.contains("failed to clean cache"), "got: {err}");
        assert!(dir.join(".minibuild_cache").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
