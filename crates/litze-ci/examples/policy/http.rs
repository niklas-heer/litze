//! A project that checks the retry budget whenever the HTTP client config changes.
use litze_ci::{Recipe, policy::Selector};

pub fn rules() -> Selector {
    let basic = Recipe::File {
        path: "http.toml".into(),
        contains: vec!["timeout_secs = ".into()],
        excludes: vec![],
    };
    // 3 attempts of 2 s fit the 6 s deadline. At 3 s the third attempt starts too late.
    let retry_budget = Recipe::File {
        path: "http.toml".into(),
        contains: vec![
            "attempts = 3".into(),
            "deadline_secs = 6".into(),
            "timeout_secs = 2".into(),
        ],
        excludes: vec!["timeout_secs = 3".into()],
    };
    Selector {
        source: include_str!("../http.mr").into(),
        grants: ["changed".into()].into(),
        fuel: 10_000,
        memory: 1_048_576,
        checks: [
            ("basic".into(), basic),
            ("retry-budget".into(), retry_budget),
        ]
        .into(),
    }
}
