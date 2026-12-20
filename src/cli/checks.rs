//! Built-in checks. Requests choose among these; the CLI never runs commands.

use litze::{Check, View};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The demo's retry file.
pub const RETRY: &str = "config/retry.toml";
/// The demo's HTTP file.
pub const HTTP: &str = "config/http.toml";
/// The demo's deadline in seconds.
pub const DEADLINE_SECS: u64 = 6;

/// A built-in check and its parameters.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum CheckSpec {
    /// Worst-case retry time: `attempts x timeout` must stay within a limit.
    /// Both values are read as `key = <integer>` lines.
    Deadline {
        /// Check name; defaults to `deadline`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// File holding the attempt count.
        #[serde(default = "default_attempts_path")]
        attempts_path: String,
        /// Key of the attempt count.
        #[serde(default = "default_attempts_key")]
        attempts_key: String,
        /// File holding the timeout in seconds.
        #[serde(default = "default_timeout_path")]
        timeout_path: String,
        /// Key of the timeout.
        #[serde(default = "default_timeout_key")]
        timeout_key: String,
        /// The limit in seconds.
        #[serde(default = "default_limit")]
        limit_secs: u64,
    },
    /// The file must exist.
    Exists {
        /// Check name; defaults to `exists <path>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The file.
        path: String,
    },
    /// The file must not exist.
    Absent {
        /// Check name; defaults to `absent <path>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The file.
        path: String,
    },
    /// The file must exist and contain `text`.
    Contains {
        /// Check name; defaults to `contains <path>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The file.
        path: String,
        /// The required text.
        text: String,
    },
    /// The file, if present, must not contain `text`.
    Lacks {
        /// Check name; defaults to `lacks <path>`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// The file.
        path: String,
        /// The forbidden text.
        text: String,
    },
}

fn default_attempts_path() -> String {
    RETRY.to_string()
}
fn default_attempts_key() -> String {
    "attempts".to_string()
}
fn default_timeout_path() -> String {
    HTTP.to_string()
}
fn default_timeout_key() -> String {
    "timeout_secs".to_string()
}
const fn default_limit() -> u64 {
    DEADLINE_SECS
}

/// The result of one built-in check with a human-readable detail.
pub struct Evaluation {
    pub passed: bool,
    pub detail: String,
}

impl CheckSpec {
    /// The demo's deadline check with default parameters.
    pub fn deadline() -> Self {
        Self::Deadline {
            name: None,
            attempts_path: default_attempts_path(),
            attempts_key: default_attempts_key(),
            timeout_path: default_timeout_path(),
            timeout_key: default_timeout_key(),
            limit_secs: default_limit(),
        }
    }

    /// The check's name as reported in results.
    pub fn name(&self) -> String {
        match self {
            Self::Deadline { name, .. } => name.clone().unwrap_or_else(|| "deadline".into()),
            Self::Exists { name, path } => name.clone().unwrap_or_else(|| format!("exists {path}")),
            Self::Absent { name, path } => name.clone().unwrap_or_else(|| format!("absent {path}")),
            Self::Contains { name, path, .. } => {
                name.clone().unwrap_or_else(|| format!("contains {path}"))
            }
            Self::Lacks { name, path, .. } => {
                name.clone().unwrap_or_else(|| format!("lacks {path}"))
            }
        }
    }

    /// Evaluates the check against `view`.
    pub fn evaluate(&self, view: &dyn View) -> Evaluation {
        match self {
            Self::Deadline {
                attempts_path,
                attempts_key,
                timeout_path,
                timeout_key,
                limit_secs,
                ..
            } => {
                let measured = setting(view, attempts_path, attempts_key)
                    .and_then(|attempts| Ok((attempts, setting(view, timeout_path, timeout_key)?)));
                match measured {
                    Ok((attempts, timeout)) => {
                        let total = u128::from(attempts) * u128::from(timeout);
                        Evaluation {
                            passed: total <= u128::from(*limit_secs),
                            detail: format!(
                                "{attempts} attempts x {timeout}s = {total}s (limit {limit_secs}s)"
                            ),
                        }
                    }
                    Err(detail) => Evaluation {
                        passed: false,
                        detail,
                    },
                }
            }
            Self::Exists { path, .. } => {
                let passed = view.read(path).is_some();
                Evaluation {
                    passed,
                    detail: format!("{path} {}", if passed { "exists" } else { "is missing" }),
                }
            }
            Self::Absent { path, .. } => {
                let passed = view.read(path).is_none();
                Evaluation {
                    passed,
                    detail: format!("{path} {}", if passed { "is absent" } else { "exists" }),
                }
            }
            Self::Contains { path, text, .. } => match view.read_str(path) {
                None => Evaluation {
                    passed: false,
                    detail: format!("{path} is missing or not UTF-8"),
                },
                Some(content) => {
                    let passed = content.contains(text.as_str());
                    Evaluation {
                        passed,
                        detail: format!(
                            "{path} {} {text:?}",
                            if passed { "contains" } else { "lacks" }
                        ),
                    }
                }
            },
            Self::Lacks { path, text, .. } => {
                let found = view
                    .read_str(path)
                    .is_some_and(|content| content.contains(text.as_str()));
                Evaluation {
                    passed: !found,
                    detail: format!(
                        "{path} {} {text:?}",
                        if found { "contains" } else { "lacks" }
                    ),
                }
            }
        }
    }

    /// A library [`Check`] that runs this spec.
    pub fn to_check(&self) -> Check {
        let spec = self.clone();
        Check::new(self.name(), move |view| {
            let evaluation = spec.evaluate(view);
            if evaluation.passed {
                Ok(())
            } else {
                Err(evaluation.detail)
            }
        })
    }
}

/// One check that passes only when every spec passes, for diagnosis.
pub fn combined(specs: &[CheckSpec]) -> Check {
    let names: Vec<String> = specs.iter().map(CheckSpec::name).collect();
    let specs = specs.to_vec();
    Check::new(names.join(" + "), move |view| {
        let failures: Vec<String> = specs
            .iter()
            .map(|spec| (spec.name(), spec.evaluate(view)))
            .filter(|(_, evaluation)| !evaluation.passed)
            .map(|(name, evaluation)| format!("{name}: {}", evaluation.detail))
            .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    })
}

/// Runs every spec against `view` and reports each outcome in request order.
pub fn outcomes(view: &dyn View, specs: &[CheckSpec]) -> (bool, Vec<Value>) {
    let mut all = true;
    let rows = specs
        .iter()
        .map(|spec| {
            let evaluation = spec.evaluate(view);
            all &= evaluation.passed;
            json!({
                "name": spec.name(),
                "status": if evaluation.passed { "pass" } else { "fail" },
                "detail": evaluation.detail,
            })
        })
        .collect();
    (all, rows)
}

/// Reads `key = <integer>` from a one-line-per-key config file.
fn setting(view: &dyn View, path: &str, key: &str) -> Result<u64, String> {
    let text = view
        .read_str(path)
        .ok_or_else(|| format!("{path} is missing"))?;
    text.lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == key)
        .ok_or_else(|| format!("{path} has no {key}"))?
        .1
        .trim()
        .parse()
        .map_err(|err| format!("{path}: {key}: {err}"))
}
