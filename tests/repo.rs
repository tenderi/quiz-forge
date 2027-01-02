//! Rules for the repository's own automation: what may reach the live service,
//! and how. Plain text checks, so a slip in a workflow fails the PR.

use std::fs;
use std::path::PathBuf;

fn root() -> PathBuf {
    env!("CARGO_MANIFEST_DIR").into()
}

fn workflows() -> Vec<(String, String)> {
    let mut out: Vec<_> = fs::read_dir(root().join(".github/workflows"))
        .unwrap()
        .map(|e| {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read_to_string(p).unwrap())
        })
        .collect();
    out.sort();
    out
}

/// The jobs of a workflow as (name, text): two-space keys under `jobs:`.
fn jobs(workflow: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for l in workflow.split("\njobs:\n").nth(1).unwrap().lines() {
        let key = l.strip_prefix("  ").and_then(|l| l.strip_suffix(':'));
        match key.filter(|k| !k.starts_with([' ', '#'])) {
            Some(k) => out.push((k.into(), String::new())),
            None => {
                if let Some((_, text)) = out.last_mut() {
                    text.push_str(l);
                    text.push('\n');
                }
            }
        }
    }
    out
}

#[test]
fn actions_are_pinned_to_a_commit() {
    let mut seen = 0;
    for (file, text) in workflows() {
        for l in text.lines() {
            let Some((_, uses)) = l.split_once("uses: ") else {
                continue;
            };
            let (action, version) = uses.split_once(" # v").unwrap_or((uses, ""));
            let sha = action.split_once('@').map_or("", |(_, r)| r);
            assert!(
                sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "{file}: pin {uses} to a full commit"
            );
            assert!(!version.is_empty(), "{file}: say which version {uses} is");
            seen += 1;
        }
    }
    assert!(seen > 5);
}

#[test]
fn only_a_push_to_main_deploys_and_only_that_job_has_secrets() {
    for (file, text) in workflows() {
        assert!(!text.contains("workflow_run:"), "{file}");
        assert!(!text.contains("pull_request_target"), "{file}");
        for (job, body) in jobs(&text) {
            if (file.as_str(), job.as_str()) != ("ci.yml", "deploy") {
                assert!(!body.contains("secrets."), "{file}: {job} needs no secrets");
                continue;
            }
            let when = body.lines().find(|l| l.starts_with("    if: ")).unwrap();
            for part in [
                "github.event_name == 'push'",
                "github.ref == 'refs/heads/main'",
                "github.repository == ",
            ] {
                assert!(when.contains(part), "{when}");
            }
            assert!(!when.contains("||"), "{when}");
            assert!(body.contains("    permissions: {}\n"));
            let uses: Vec<_> = body.lines().filter(|l| l.contains("uses: ")).collect();
            assert!(
                uses.len() == 1 && uses[0].contains("actions/download-artifact@"),
                "the job with the key only downloads the finished binary: {uses:?}"
            );
            for tool in ["cargo", "rustup", "apt-get", "checkout"] {
                assert!(!body.contains(tool), "{tool} in the deploy job");
            }
        }
    }
    let ci = fs::read_to_string(root().join(".github/workflows/ci.yml")).unwrap();
    let names: Vec<_> = jobs(&ci).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["test", "build", "deploy"]);
}

#[test]
fn updates_wait_a_week_and_majors_wait_for_a_person() {
    let raw = fs::read_to_string(root().join("renovate.json")).unwrap();
    let r: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(r["minimumReleaseAge"], "7 days");
    assert_eq!(r["major"]["automerge"], false);
    assert_eq!(r["lockFileMaintenance"]["enabled"], false);
    assert!(r["vulnerabilityAlerts"]["minimumReleaseAge"].is_null());
    let presets = r["extends"].as_array().unwrap();
    assert!(presets.contains(&"helpers:pinGitHubActionDigests".into()));
}
