//! Checks the steps of a test file against the document it names.

use super::{paths, Found, Spec};
use crate::assert::types::AssertionResult;
use crate::config;
use crate::error::TarnError;
use crate::http::HttpResponse;
use crate::model::{Assertion, OpenApiAssertion, TestFile};
use crate::path_util::{canonical, to_forward_slash};
use crate::project::absolute_path;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The document of a test file.
#[derive(Debug, Clone)]
pub struct Contract {
    spec: Arc<Spec>,
    /// The document in messages: relative to the project when it is in it.
    label: Arc<str>,
    /// `defaults.openapi`: check the steps that do not say.
    by_default: bool,
}

/// The operation a request was found to belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedOperation {
    /// The absolute path of the document.
    pub spec: String,
    /// `GET /users/{id}`; the request itself, `GET /users/7`, when
    /// `documented` is false.
    pub operation: String,
    pub operation_id: Option<String>,
    pub documented: bool,
}

/// The document of a test file in `base_dir`: the one it names in
/// `openapi:`, else the one of its project.
pub fn document_path(named: Option<&str>, base_dir: &Path) -> Option<PathBuf> {
    if let Some(named) = named {
        return Some(base_dir.join(named));
    }
    let root = config::find_project_root(&absolute_path(base_dir))?;
    let document = config::load_config(&root).ok()?.openapi?;
    Some(root.join(document))
}

/// Why a step or `defaults` cannot have the check it asks for, if so.
pub(crate) fn request_problem(
    asked: Option<&OpenApiAssertion>,
    spec: Option<&Spec>,
) -> Option<String> {
    match (asked?, spec) {
        (OpenApiAssertion::Check(false), _) | (OpenApiAssertion::Check(true), Some(_)) => None,
        (_, None) => Some(
            "asks for an OpenAPI check, but no document is named; set `openapi: PATH` at the top of the test file or in tarn.config.yaml".into(),
        ),
        (OpenApiAssertion::Operation(id), Some(spec)) => {
            if spec.by_id(id).is_some() {
                return None;
            }
            let known = spec.operations().iter().filter_map(|o| o.id.as_deref());
            let hint = crate::suggest::closest(id, known)
                .map(|known| format!(" (did you mean '{known}'?)"))
                .unwrap_or_default();
            Some(format!(
                "names operation '{id}', which {} does not have{hint}",
                spec.reader.path().display()
            ))
        }
    }
}

impl Contract {
    /// The document of `test_file`, if it names one, relative to
    /// `base_dir`, the file's directory. Fails when the document cannot
    /// be used, and when a step asks for what it does not have.
    pub fn load(test_file: &TestFile, base_dir: &Path) -> Result<Option<Self>, TarnError> {
        let spec = match &test_file.openapi {
            Some(path) => Some(Spec::load(&base_dir.join(path))?),
            None => None,
        };
        let by_default = test_file.defaults.as_ref().and_then(|d| d.openapi);
        let by_default = by_default.unwrap_or(false);
        let defaults = OpenApiAssertion::Check(by_default);
        let mut asked = vec![("defaults".to_string(), &defaults)];
        for (_, step) in crate::lint::walk_steps(test_file, "") {
            let polled = step.poll.iter().flat_map(|poll| poll.conditions());
            let assertions = step.assertions.iter().chain(polled.map(|(_, c)| c));
            asked.extend(
                assertions
                    .filter_map(|a| a.openapi.as_ref())
                    .map(|openapi| (format!("step '{}'", step.name), openapi)),
            );
        }
        for (place, openapi) in asked {
            if let Some(problem) = request_problem(Some(openapi), spec.as_deref()) {
                return Err(TarnError::Config(format!("{place} {problem}")));
            }
        }
        Ok(spec.map(|spec| {
            let path = spec.reader.path();
            let root = config::find_project_root(&absolute_path(base_dir))
                .map(|root| canonical(&root))
                .unwrap_or_else(|| canonical(base_dir));
            let label = to_forward_slash(path.strip_prefix(root).unwrap_or(path)).into();
            Self {
                spec,
                label,
                by_default,
            }
        }))
    }

    /// Find the operation of a response's request, and check the response
    /// if `assertion` or the defaults ask for it.
    pub fn observe(
        &self,
        assertion: Option<&Assertion>,
        response: &HttpResponse,
    ) -> (ObservedOperation, Option<AssertionResult>) {
        let own = assertion.and_then(|a| a.openapi.as_ref());
        let found = self.find(own, response);
        let checked = match own {
            Some(own) => *own != OpenApiAssertion::Check(false),
            // Asked for in general, a request the document does not know
            // is not a failure; `tarn coverage` lists it.
            None => self.by_default && matches!(found, Found::Operation(_)),
        };
        let request = request_name(response);
        let result = checked.then(|| self.result(&found, &request, response));
        let operation = match found {
            Found::Operation(index) => Some(&self.spec.operations()[index]),
            _ => None,
        };
        let observed = ObservedOperation {
            spec: to_forward_slash(self.spec.reader.path()),
            operation: operation.map_or(request, |o| o.name()),
            operation_id: operation.and_then(|o| o.id.clone()),
            documented: operation.is_some(),
        };
        (observed, result)
    }

    /// The check a condition of a `poll:` asks for, if it does.
    pub fn check_condition(
        &self,
        condition: &Assertion,
        response: &HttpResponse,
    ) -> Option<AssertionResult> {
        condition.openapi.as_ref()?;
        self.observe(Some(condition), response).1
    }

    fn find(&self, own: Option<&OpenApiAssertion>, response: &HttpResponse) -> Found {
        match own {
            Some(OpenApiAssertion::Operation(id)) => {
                self.spec.by_id(id).map_or(Found::Nothing, Found::Operation)
            }
            _ => self.spec.find(&response.method, &response.url),
        }
    }

    fn result(&self, found: &Found, request: &str, response: &HttpResponse) -> AssertionResult {
        let expected = |what: &str| format!("{what} as in {}", self.label);
        let undocumented = |why: String| {
            AssertionResult::fail("openapi", expected(request), "not documented", why)
        };
        match found {
            Found::Operation(index) => {
                let name = self.spec.operations()[*index].name();
                match self.spec.check(*index, response) {
                    Ok(actual) => AssertionResult::pass("openapi", expected(&name), actual),
                    Err(problem) => {
                        let message = format!("{name}: {problem}");
                        AssertionResult::fail("openapi", expected(&name), problem, message)
                    }
                }
            }
            Found::OtherMethods(methods) => undocumented(format!(
                "{request}: {} documents this path only for {}",
                self.label,
                methods.join(", ")
            )),
            Found::Nothing => undocumented(format!(
                "{request}: {} has no such path; if a gateway changes it, name the operation: `openapi: OPERATION_ID`",
                self.label
            )),
        }
    }
}

/// `GET /users/7`
fn request_name(response: &HttpResponse) -> String {
    format!("{} {}", response.method, paths::path_of(&response.url))
}
