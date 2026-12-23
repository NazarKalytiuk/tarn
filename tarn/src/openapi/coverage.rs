//! `tarn coverage`: which operations and responses of the OpenAPI
//! document a run has reached. Read from the run's report, so it needs
//! no request of its own.

use super::contract::document_path;
use super::{Operation, Spec};
use crate::error::TarnError;
use crate::path_util::{canonical, to_forward_slash};
use crate::report::run_dir;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

/// Coverage of every document a run has used.
#[derive(Debug, Serialize)]
pub struct Coverage {
    pub schema_version: u32,
    pub run_id: String,
    pub operations: Ratio,
    pub responses: Ratio,
    pub documents: Vec<DocumentCoverage>,
}

/// How many of how many.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize)]
pub struct Ratio {
    pub covered: usize,
    pub total: usize,
    /// Rounded down to a tenth, so 100 means all of them. 100 when
    /// there is nothing to cover.
    pub percent: f64,
}

#[derive(Debug, Serialize)]
pub struct DocumentCoverage {
    /// Relative to the project when it is in it.
    pub spec: String,
    pub operations: Ratio,
    pub responses: Ratio,
    pub details: Vec<OperationCoverage>,
    /// Requests that belong to no operation, `GET /users/7`.
    pub undocumented_requests: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct OperationCoverage {
    pub operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub covered: bool,
    /// The documented statuses the run has got, and those it has not.
    pub covered_responses: Vec<String>,
    pub uncovered_responses: Vec<String>,
    /// Statuses it has got that are not documented.
    pub undocumented_statuses: Vec<u16>,
}

/// What a run did with one document.
#[derive(Debug, Default)]
struct Reached {
    /// By `GET /users/{id}`.
    operations: BTreeMap<String, BTreeSet<u16>>,
    undocumented: BTreeSet<String>,
}

impl Ratio {
    fn new(covered: usize, total: usize) -> Self {
        let percent = (covered * 1000)
            .checked_div(total)
            .map_or(100.0, |permille| permille as f64 / 10.0);
        Self {
            covered,
            total,
            percent,
        }
    }

    fn sum(parts: impl Iterator<Item = Ratio>) -> Self {
        let (covered, total) = parts.fold((0, 0), |(covered, total), part| {
            (covered + part.covered, total + part.total)
        });
        Self::new(covered, total)
    }
}

impl Coverage {
    /// Coverage of the run whose JSON report is `report`: of the
    /// documents its tests name, and the one of the project at
    /// `workspace_root`.
    pub fn of_run(report: &Value, run_id: &str, workspace_root: &Path) -> Result<Self, TarnError> {
        let mut reached = reached_in(report);
        if let Some(path) = document_path(None, workspace_root) {
            reached
                .entry(to_forward_slash(&canonical(&path)))
                .or_default();
        }
        if reached.is_empty() {
            return Err(TarnError::Config(format!(
                "run {run_id} used no OpenAPI document; set `openapi: PATH` in tarn.config.yaml or at the top of a test file, and run the tests again"
            )));
        }
        let root = canonical(workspace_root);
        let documents = reached
            .into_iter()
            .map(|(path, reached)| {
                let path = Path::new(&path);
                let label = to_forward_slash(path.strip_prefix(&root).unwrap_or(path));
                Ok(DocumentCoverage::new(
                    label,
                    &Spec::load(path)? as &Spec,
                    reached,
                ))
            })
            .collect::<Result<Vec<_>, TarnError>>()?;
        Ok(Self {
            schema_version: 1,
            run_id: run_id.to_string(),
            operations: Ratio::sum(documents.iter().map(|d| d.operations)),
            responses: Ratio::sum(documents.iter().map(|d| d.responses)),
            documents,
        })
    }

    /// Coverage of the archived run `run`: an id or an alias, `last`.
    pub fn of_archived_run(workspace_root: &Path, run: &str) -> Result<Self, TarnError> {
        let run_id = run_dir::resolve_run_id(workspace_root, run)
            .map_err(|e| TarnError::Config(e.to_string()))?;
        let path = run_dir::run_directory(workspace_root, &run_id).join("report.json");
        let unreadable =
            |e: String| TarnError::Config(format!("cannot read {}: {e}", path.display()));
        let text = std::fs::read_to_string(&path).map_err(|e| unreadable(e.to_string()))?;
        let report = serde_json::from_str(&text).map_err(|e| unreadable(e.to_string()))?;
        Self::of_run(&report, &run_id, workspace_root)
    }

    pub fn render_human(&self) -> String {
        let mut out = format!("OpenAPI coverage of run {}\n", self.run_id);
        for document in &self.documents {
            document.render(&mut out);
        }
        if self.documents.len() > 1 {
            let _ = writeln!(out, "\nTotal");
            render_ratios(&mut out, self.operations, self.responses);
        }
        out
    }
}

fn render_ratios(out: &mut String, operations: Ratio, responses: Ratio) {
    for (what, ratio) in [("Operations", operations), ("Responses", responses)] {
        let Ratio {
            covered,
            total,
            percent,
        } = ratio;
        let _ = writeln!(out, "  {what:<11} {covered}/{total} ({percent}%)");
    }
}

impl DocumentCoverage {
    fn new(label: String, spec: &Spec, mut reached: Reached) -> Self {
        let details: Vec<OperationCoverage> = spec
            .operations()
            .iter()
            .map(|operation| {
                OperationCoverage::new(operation, reached.operations.remove(&operation.name()))
            })
            .collect();
        let responses = details.iter().map(|d| {
            let covered = d.covered_responses.len();
            Ratio::new(covered, covered + d.uncovered_responses.len())
        });
        Self {
            spec: label,
            operations: Ratio::new(details.iter().filter(|d| d.covered).count(), details.len()),
            responses: Ratio::sum(responses),
            details,
            // What is left was removed from the document since the run.
            undocumented_requests: reached
                .undocumented
                .into_iter()
                .chain(reached.operations.into_keys())
                .collect(),
        }
    }

    fn render(&self, out: &mut String) {
        let _ = writeln!(out, "\n{}", self.spec);
        render_ratios(out, self.operations, self.responses);
        let list = |out: &mut String, title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                let _ = writeln!(out, "\n  {title}:");
                for line in lines {
                    let _ = writeln!(out, "    {line}");
                }
            }
        };
        let lines = |of: &dyn Fn(&OperationCoverage) -> Option<String>| -> Vec<String> {
            self.details.iter().filter_map(of).collect()
        };
        list(
            out,
            "Operations not reached",
            lines(&|d| {
                let id = d.operation_id.as_ref();
                let id = id.map(|id| format!(" ({id})")).unwrap_or_default();
                (!d.covered).then(|| format!("{}{id}", d.operation))
            }),
        );
        list(
            out,
            "Responses not seen",
            lines(&|d| {
                let missing = d.uncovered_responses.join(", ");
                (d.covered && !missing.is_empty()).then(|| format!("{}: {missing}", d.operation))
            }),
        );
        list(
            out,
            "Statuses not documented",
            lines(&|d| {
                let statuses: Vec<String> =
                    d.undocumented_statuses.iter().map(u16::to_string).collect();
                let statuses = statuses.join(", ");
                (!statuses.is_empty()).then(|| format!("{}: {statuses}", d.operation))
            }),
        );
        list(
            out,
            "Requests not documented",
            self.undocumented_requests.clone(),
        );
    }
}

impl OperationCoverage {
    /// `statuses` are those the run has got; `None` when it has not
    /// reached the operation.
    fn new(operation: &Operation, statuses: Option<BTreeSet<u16>>) -> Self {
        let covered = statuses.is_some();
        let mut seen = BTreeSet::new();
        let mut undocumented_statuses = Vec::new();
        for status in statuses.into_iter().flatten() {
            match operation.response_for(status) {
                Some(position) => {
                    seen.insert(position);
                }
                None => undocumented_statuses.push(status),
            }
        }
        let (covered_responses, uncovered_responses): (Vec<_>, Vec<_>) = operation
            .statuses()
            .enumerate()
            .partition(|(position, _)| seen.contains(position));
        let names = |responses: Vec<(usize, &str)>| {
            responses
                .into_iter()
                .map(|(_, status)| status.to_string())
                .collect()
        };
        Self {
            operation: operation.name(),
            operation_id: operation.id.clone(),
            covered,
            covered_responses: names(covered_responses),
            uncovered_responses: names(uncovered_responses),
            undocumented_statuses,
        }
    }
}

/// What the steps of a JSON report reached, by document.
fn reached_in(report: &Value) -> BTreeMap<String, Reached> {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut reached: BTreeMap<String, Reached> = BTreeMap::new();
    for file in list(&report["files"]) {
        let mut steps = list(&file["setup"]);
        for test in list(&file["tests"]) {
            steps.extend(list(&test["steps"]));
        }
        steps.extend(list(&file["teardown"]));
        for step in steps {
            let openapi = &step["openapi"];
            let (Some(spec), Some(operation)) =
                (openapi["spec"].as_str(), openapi["operation"].as_str())
            else {
                continue;
            };
            let reached = reached.entry(spec.to_string()).or_default();
            if openapi["documented"] == true {
                let statuses = reached.operations.entry(operation.to_string()).or_default();
                let status = step["response_status"].as_u64();
                statuses.extend(status.and_then(|s| u16::try_from(s).ok()));
            } else {
                reached.undocumented.insert(operation.to_string());
            }
        }
    }
    reached
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    const DOCUMENT: &str = r#"
openapi: 3.0.0
paths:
  /users:
    get: { operationId: listUsers, responses: { 200: {}, 401: {} } }
    post: { responses: { 201: {}, 4XX: {} } }
  /users/{id}:
    delete: { operationId: deleteUser, responses: { 204: {} } }
"#;

    fn project() -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("openapi.yaml"), DOCUMENT).unwrap();
        std::fs::write(
            dir.path().join("tarn.config.yaml"),
            "openapi: openapi.yaml\n",
        )
        .unwrap();
        dir
    }

    fn step(dir: &TempDir, operation: &str, documented: bool, status: u16) -> Value {
        let spec = to_forward_slash(&canonical(&dir.path().join("openapi.yaml")));
        json!({
            "response_status": status,
            "openapi": { "spec": spec, "operation": operation, "documented": documented }
        })
    }

    #[test]
    fn steps_of_every_phase_are_counted_once_per_operation() {
        let dir = project();
        let report = json!({ "files": [
            {
                "setup": [step(&dir, "POST /users", true, 201)],
                "tests": [{ "steps": [
                    step(&dir, "GET /users", true, 200),
                    step(&dir, "GET /users", true, 200),
                    step(&dir, "GET /users", true, 500),
                    step(&dir, "GET /health", false, 200),
                    { "name": "a command" },
                ]}],
                "teardown": [step(&dir, "PUT /gone", true, 200)],
            },
            { "tests": [{ "steps": [step(&dir, "GET /health", false, 200)] }] },
        ]});

        let coverage = Coverage::of_run(&report, "r1", dir.path()).unwrap();

        let ratio = |covered, total, percent| Ratio {
            covered,
            total,
            percent,
        };
        assert_eq!(coverage.operations, ratio(2, 3, 66.6));
        assert_eq!(coverage.responses, ratio(2, 5, 40.0));
        assert_eq!(
            coverage.render_human(),
            "OpenAPI coverage of run r1

openapi.yaml
  Operations  2/3 (66.6%)
  Responses   2/5 (40%)

  Operations not reached:
    DELETE /users/{id} (deleteUser)

  Responses not seen:
    GET /users: 401
    POST /users: 4XX

  Statuses not documented:
    GET /users: 500

  Requests not documented:
    GET /health
    PUT /gone
"
        );
    }

    #[test]
    fn a_run_that_reached_nothing_is_measured_against_the_project_document() {
        let dir = project();
        let coverage = Coverage::of_run(&json!({}), "r1", dir.path()).unwrap();
        assert_eq!(coverage.operations.percent, 0.0);
        assert_eq!(coverage.documents[0].details.len(), 3);
    }

    #[test]
    fn two_documents_are_added_up() {
        let dir = project();
        let other = dir.path().join("other.yaml");
        std::fs::write(&other, "openapi: 3.0.0\npaths: { /a: { get: {} } }").unwrap();
        let mut seen = step(&dir, "GET /a", true, 200);
        seen["openapi"]["spec"] = json!(to_forward_slash(&canonical(&other)));
        let report = json!({ "files": [{ "setup": [seen] }] });
        let coverage = Coverage::of_run(&report, "r1", dir.path()).unwrap();
        assert_eq!(coverage.documents.len(), 2);
        let text = coverage.render_human();
        assert!(
            text.ends_with("\nTotal\n  Operations  1/4 (25%)\n  Responses   0/5 (0%)\n"),
            "{text}"
        );
    }

    #[test]
    fn a_run_without_a_document_is_an_error() {
        let dir = TempDir::new().unwrap();
        let error = Coverage::of_run(&json!({}), "r1", dir.path()).unwrap_err();
        assert!(error
            .to_string()
            .contains("run r1 used no OpenAPI document"));
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn an_archived_run_must_exist_and_be_readable() {
        let dir = project();
        let none = Coverage::of_archived_run(dir.path(), "last").unwrap_err();
        assert_eq!(none.exit_code(), 2, "{none}");
        let run = dir.path().join(".tarn/runs/r1");
        std::fs::create_dir_all(&run).unwrap();
        let missing = Coverage::of_archived_run(dir.path(), "r1").unwrap_err();
        assert!(missing.to_string().contains("cannot read"), "{missing}");
        std::fs::write(run.join("report.json"), "{").unwrap();
        let broken = Coverage::of_archived_run(dir.path(), "r1").unwrap_err();
        assert!(broken.to_string().contains("cannot read"), "{broken}");
        std::fs::write(run.join("report.json"), "{}").unwrap();
        assert!(Coverage::of_archived_run(dir.path(), "r1").is_ok());
    }

    #[test]
    fn a_ratio_is_never_rounded_up_to_all() {
        assert_eq!(Ratio::new(1999, 2000).percent, 99.9);
        assert_eq!(Ratio::new(0, 0).percent, 100.0);
    }
}
