//! Replays the conformance corpus (`conformance/corpus/v{2,3}/*.jsonl`) with
//! the shared checker in `memrail_dsl::conformance` (also used by the
//! WebAssembly build's test suite).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use memrail_dsl::conformance::check_case;
use memrail_dsl::Version;
use serde_json::Value as J;

fn corpus_dir(version: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../conformance/corpus").join(version)
}

fn known_divergences(version: &str) -> Vec<String> {
    match fs::read_to_string(corpus_dir(version).join("known-divergences.json")) {
        Ok(text) => {
            let j: J = serde_json::from_str(&text).unwrap();
            j["cases"].as_array().unwrap().iter().map(|c| c["expr"].as_str().unwrap().to_string()).collect()
        }
        Err(_) => Vec::new(),
    }
}

fn run(version_dir: &str, version: Version) {
    let divergent = known_divergences(version_dir);
    let mut files: Vec<PathBuf> = fs::read_dir(corpus_dir(version_dir))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|x| x == "jsonl").unwrap_or(false))
        .collect();
    files.sort();
    let (mut total, mut skipped) = (0usize, 0usize);
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    for file in files {
        for (n, line) in fs::read_to_string(&file).unwrap().lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let case: J = serde_json::from_str(line).unwrap_or_else(|e| panic!("{}:{}: {}", file.display(), n + 1, e));
            total += 1;
            *kinds.entry(case["kind"].as_str().unwrap_or("?").to_string()).or_default() += 1;
            if let Err(msg) = check_case(&case, version) {
                if case.get("expr").and_then(|e| e.as_str()).map(|e| divergent.iter().any(|d| d == e)).unwrap_or(false) {
                    skipped += 1;
                } else {
                    failures.push(format!("{}:{}: {}", file.file_name().unwrap().to_string_lossy(), n + 1, msg));
                }
            }
        }
    }
    if !failures.is_empty() {
        panic!(
            "{} of {} {} cases failed:\n{}",
            failures.len(),
            total,
            version_dir,
            failures.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
        );
    }
    eprintln!(
        "{}: {} cases passed {:?} ({} documented environment-dependent divergences)",
        version_dir,
        total - skipped,
        kinds,
        skipped
    );
}

#[test]
fn v2_corpus() {
    run("v2", Version::V2);
}

#[test]
fn v3_corpus() {
    run("v3", Version::V3);
}
