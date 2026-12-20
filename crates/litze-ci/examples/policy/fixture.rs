//! A project that checks the shipment key whenever routing changes.
use litze_ci::{Recipe, policy::Selector};

pub fn rules() -> Selector {
    let basic = Recipe::File {
        path: "routing".into(),
        contains: vec!["shipment_key=".into()],
        excludes: vec![],
    };
    let retry = Recipe::File {
        path: "routing".into(),
        contains: vec!["shipment_key=order_id".into()],
        excludes: vec!["request_id".into()],
    };
    Selector {
        source: include_str!("../routing.mr").into(),
        grants: ["changed".into()].into(),
        fuel: 10_000,
        memory: 1_048_576,
        checks: [("basic".into(), basic), ("retry".into(), retry)].into(),
    }
}
