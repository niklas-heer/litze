//! Sandboxed evaluation of a selector script with the embedded Morrow compiler and VM.
//!
//! The script is one self-contained Morrow module without imports, standard library or I/O.
//! It exports `pub fn select() -> String` and may declare only the host functions listed in
//! [`CAPABILITIES`], each of which the operator must grant explicitly.

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use morrow::{
    CallError, CompileLimits, HostCtx, HostError, HostValue, Limits, Linker, Program, SourceSet,
    Trap, TrapKind, TypeRef, Vm,
};

/// Module name the selector source is compiled under.
const MODULE: &str = "policy";
/// Exported entry point every selector must define.
const ENTRY: &str = "select";
/// Largest accepted selector source.
const MAX_SOURCE_BYTES: usize = 16 * 1024;
/// Deepest call stack a selector may build.
const CALL_DEPTH: u32 = 64;
/// Most diagnostic text kept in one compile error.
const MAX_ERROR_BYTES: usize = 4 * 1024;

/// Capability granting `extern fn changed(path: String) -> Bool`.
const CHANGED: &str = "changed";
/// Capability granting `extern fn revision_count() -> Int`.
const REVISION_COUNT: &str = "revision_count";
/// Every capability a selector may request.
const CAPABILITIES: [&str; 2] = [CHANGED, REVISION_COUNT];

/// Facts a selector may read through granted host functions.
struct Facts<'a> {
    changed: bool,
    revision_count: bool,
    paths: &'a [String],
    revisions: u32,
}

/// Compiles `source`, checks its declared capabilities against `grants`, and runs
/// `select()` within `fuel` and `memory` logical bytes.
///
/// `paths` must be sorted and unique. Returns the selected recipe name and the exact,
/// deterministic fuel the run used.
pub(super) fn evaluate(
    source: &str,
    grants: &BTreeSet<String>,
    fuel: u64,
    memory: u64,
    paths: &[String],
    revisions: u32,
) -> io::Result<(String, u64)> {
    if let Some(unknown) = grants.iter().find(|g| !CAPABILITIES.contains(&g.as_str())) {
        return Err(invalid(format!(
            "policy grant `{unknown}` names no capability; known capabilities are `{CHANGED}` and `{REVISION_COUNT}`"
        )));
    }
    if fuel == 0 || memory == 0 {
        return Err(invalid("policy fuel and memory budgets must be positive"));
    }
    if source.len() > MAX_SOURCE_BYTES {
        return Err(invalid(format!(
            "policy source has {} bytes; the limit is {MAX_SOURCE_BYTES}",
            source.len()
        )));
    }

    let program = compile(source)?;
    check_externs(&program, grants)?;
    check_entry(&program)?;

    let facts = Facts {
        changed: grants.contains(CHANGED),
        revision_count: grants.contains(REVISION_COUNT),
        paths,
        revisions,
    };
    let linker = linker(&facts)?;
    let instance = linker
        .instantiate(&program)
        .map_err(|err| invalid(format!("policy capability check failed: {err}")))?;

    let limits = Limits {
        fuel,
        memory_bytes: memory,
        call_depth: CALL_DEPTH,
    };
    let mut vm = Vm::new();
    let mut state = facts;
    let outcome = instance
        .call(&mut vm, &mut state, ENTRY, &[], limits)
        .map_err(|err| match err {
            CallError::Trap(trap) => trapped(&trap, limits),
            CallError::ExportNotFound(name) => invalid(format!(
                "policy does not export `pub fn {name}() -> String`"
            )),
        })?;
    match outcome.value {
        HostValue::String(name) => Ok((name, outcome.stats.fuel_used)),
        _ => Err(invalid(
            "policy `select` returned a value that is not a String",
        )),
    }
}

/// Compiles one self-contained module; imports fail because no modules are available.
fn compile(source: &str) -> io::Result<Arc<Program>> {
    let mut sources = SourceSet::new();
    sources
        .add(MODULE, source)
        .map_err(|err| invalid(format!("policy source rejected: {err}")))?;
    let limits = CompileLimits {
        max_source_bytes: MAX_SOURCE_BYTES,
        ..CompileLimits::default()
    };
    morrow::compile(&sources, MODULE, &limits).map_err(|err| {
        let mut text = err.render(morrow::RenderOptions::plain());
        if text.len() > MAX_ERROR_BYTES {
            let mut end = MAX_ERROR_BYTES;
            while !text.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            text.truncate(end);
            text.push_str("\n[diagnostics truncated]");
        }
        invalid(format!("policy does not compile:\n{text}"))
    })
}

/// Rejects every declared extern that is unknown, ungranted or has the wrong signature,
/// whether or not the script can reach it.
fn check_externs(program: &Program, grants: &BTreeSet<String>) -> io::Result<()> {
    for ext in &program.externs {
        // Root-module externs carry their bare name; anything else is unknown.
        let name = ext.qualified_name.as_str();
        let expected = match name {
            CHANGED => (vec![TypeRef::String], TypeRef::Bool),
            REVISION_COUNT => (Vec::new(), TypeRef::Int),
            _ => {
                return Err(invalid(format!(
                    "policy declares unknown capability `extern fn {}`",
                    ext.qualified_name
                )));
            }
        };
        if !grants.contains(name) {
            return Err(invalid(format!(
                "policy declares capability `{name}` that the selector does not grant"
            )));
        }
        if ext.sig.params != expected.0 || ext.sig.ret != expected.1 {
            return Err(invalid(format!(
                "policy declares capability `{name}` with the wrong signature; expected {}",
                signature(name)
            )));
        }
    }
    Ok(())
}

/// Requires `pub fn select() -> String`.
fn check_entry(program: &Program) -> io::Result<()> {
    match program.find_export(ENTRY) {
        Some((_, func)) if func.sig.params.is_empty() && func.sig.ret == TypeRef::String => Ok(()),
        Some(_) => Err(invalid(
            "policy entry must have the signature `pub fn select() -> String`",
        )),
        None => Err(invalid(
            "policy does not export `pub fn select() -> String`",
        )),
    }
}

/// Binds exactly the two known capabilities; each re-checks its grant at dispatch.
fn linker<'a>(facts: &Facts<'a>) -> io::Result<Linker<Facts<'a>>> {
    let mut linker = Linker::new();
    if facts.changed {
        linker
            .bind(
                CHANGED,
                |_ctx: &mut HostCtx<'_>, facts: &mut Facts<'a>, args: &[HostValue]| {
                    if !facts.changed {
                        return Err(denied(CHANGED));
                    }
                    match args {
                        [HostValue::String(path)] => {
                            Ok(HostValue::Bool(facts.paths.binary_search(path).is_ok()))
                        }
                        _ => Err(HostError::new(format!(
                            "capability `{CHANGED}` expects {}",
                            signature(CHANGED)
                        ))),
                    }
                },
            )
            .map_err(|err| invalid(err.to_string()))?;
    }
    if facts.revision_count {
        linker
            .bind(
                REVISION_COUNT,
                |_ctx: &mut HostCtx<'_>, facts: &mut Facts<'a>, args: &[HostValue]| {
                    if !facts.revision_count {
                        return Err(denied(REVISION_COUNT));
                    }
                    if !args.is_empty() {
                        return Err(HostError::new(format!(
                            "capability `{REVISION_COUNT}` expects {}",
                            signature(REVISION_COUNT)
                        )));
                    }
                    Ok(HostValue::Int(i64::from(facts.revisions)))
                },
            )
            .map_err(|err| invalid(err.to_string()))?;
    }
    Ok(linker)
}

fn signature(name: &str) -> &'static str {
    if name == CHANGED {
        "`extern fn changed(path: String) -> Bool`"
    } else {
        "`extern fn revision_count() -> Int`"
    }
}

fn denied(name: &str) -> HostError {
    HostError::new(format!("capability `{name}` is unavailable to this policy"))
}

/// Turns a VM trap into an error that names the exhausted resource.
fn trapped(trap: &Trap, limits: Limits) -> io::Error {
    let used = trap.stats.fuel_used;
    let message = match trap.kind {
        TrapKind::OutOfFuel => format!(
            "policy ran out of fuel after {used} of {} units",
            limits.fuel
        ),
        TrapKind::OutOfMemory => format!(
            "policy exceeded its memory budget of {} logical bytes (peak {})",
            limits.memory_bytes, trap.stats.mem_peak
        ),
        TrapKind::CallDepthExceeded => format!(
            "policy exceeded the call depth limit of {}",
            limits.call_depth
        ),
        TrapKind::HostError => format!("policy capability call failed: {}", trap.message),
        kind => format!(
            "policy trapped with {}: {} ({})",
            kind.as_str(),
            trap.message,
            kind.help()
        ),
    };
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]
mod tests {
    use super::*;

    const FUEL: u64 = 100_000;
    const MEMORY: u64 = 1024 * 1024;

    fn grants(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn run(source: &str, granted: &[&str]) -> io::Result<(String, u64)> {
        evaluate(
            source,
            &grants(granted),
            FUEL,
            MEMORY,
            &paths(&["docs/a.md", "src/lib.rs"]),
            3,
        )
    }

    fn error(source: &str, granted: &[&str]) -> String {
        run(source, granted)
            .expect_err("policy must fail")
            .to_string()
    }

    const CONSTANT: &str = "pub fn select() -> String {\n    \"quick\"\n}\n";

    const BY_PATH: &str = "extern fn changed(path: String) -> Bool\n\
        pub fn select() -> String {\n\
            if changed(\"src/lib.rs\") { \"full\" } else { \"docs\" }\n\
        }\n";

    const BY_COUNT: &str = "extern fn revision_count() -> Int\n\
        pub fn select() -> String {\n\
            if revision_count() > 2 { \"full\" } else { \"quick\" }\n\
        }\n";

    #[test]
    fn selects_without_grants() {
        let (name, fuel) = run(CONSTANT, &[]).expect("select");
        assert_eq!(name, "quick");
        assert!(fuel > 0);
    }

    #[test]
    fn changed_uses_exact_membership() {
        assert_eq!(run(BY_PATH, &[CHANGED]).expect("select").0, "full");
        let docs_only = evaluate(
            BY_PATH,
            &grants(&[CHANGED]),
            FUEL,
            MEMORY,
            &paths(&["src/lib.rs.orig", "src/lib"]),
            0,
        )
        .expect("select");
        assert_eq!(docs_only.0, "docs");
    }

    #[test]
    fn revision_count_reads_caller_value() {
        assert_eq!(run(BY_COUNT, &[REVISION_COUNT]).expect("select").0, "full");
        let few =
            evaluate(BY_COUNT, &grants(&[REVISION_COUNT]), FUEL, MEMORY, &[], 1).expect("select");
        assert_eq!(few.0, "quick");
    }

    #[test]
    fn both_grants_allow_both_capabilities() {
        let source = "extern fn changed(path: String) -> Bool\n\
            extern fn revision_count() -> Int\n\
            pub fn select() -> String {\n\
                if changed(\"docs/a.md\") && revision_count() == 3 { \"both\" } else { \"none\" }\n\
            }\n";
        assert_eq!(
            run(source, &[CHANGED, REVISION_COUNT]).expect("select").0,
            "both"
        );
    }

    #[test]
    fn is_deterministic() {
        let first = run(BY_PATH, &[CHANGED]).expect("first");
        for _ in 0..3 {
            assert_eq!(run(BY_PATH, &[CHANGED]).expect("again"), first);
        }
    }

    #[test]
    fn rejects_unknown_grant() {
        let err = error(CONSTANT, &["network"]);
        assert!(err.contains("network"), "{err}");
    }

    #[test]
    fn rejects_ungranted_extern_even_unused() {
        let unused = format!("extern fn changed(path: String) -> Bool\n{CONSTANT}");
        let err = error(&unused, &[]);
        assert!(err.contains("capability"), "{err}");
        let err = error(BY_COUNT, &[CHANGED]);
        assert!(err.contains("capability"), "{err}");
    }

    #[test]
    fn rejects_unknown_extern_even_unused() {
        let source = format!("extern fn read_file(path: String) -> String\n{CONSTANT}");
        let err = error(&source, &[CHANGED, REVISION_COUNT]);
        assert!(
            err.contains("capability") && err.contains("read_file"),
            "{err}"
        );
    }

    #[test]
    fn rejects_wrong_extern_signature() {
        for decl in [
            "extern fn changed(path: String) -> Int",
            "extern fn changed() -> Bool",
            "extern fn revision_count(path: String) -> Int",
            "extern fn revision_count() -> String",
        ] {
            let source = format!("{decl}\n{CONSTANT}");
            let err = error(&source, &[CHANGED, REVISION_COUNT]);
            assert!(err.contains("signature"), "{decl}: {err}");
        }
    }

    #[test]
    fn rejects_missing_or_wrong_entry() {
        let err = error("fn helper() -> Int { 1 }\n", &[]);
        assert!(err.contains("select"), "{err}");
        let err = error("pub fn select() -> Int { 1 }\n", &[]);
        assert!(err.contains("select"), "{err}");
        let err = error("pub fn select(n: Int) -> String { \"x\" }\n", &[]);
        assert!(err.contains("select"), "{err}");
    }

    #[test]
    fn rejects_imports_and_bad_source() {
        let err = error(&format!("import std.io\n{CONSTANT}"), &[]);
        assert!(err.contains("compile"), "{err}");
        let err = error("pub fn select( -> String {", &[]);
        assert!(err.contains("compile"), "{err}");
        let large = format!("{CONSTANT}{}", " ".repeat(MAX_SOURCE_BYTES));
        assert!(error(&large, &[]).contains("limit"));
    }

    #[test]
    fn one_unit_of_fuel_is_exhausted() {
        let err = evaluate(BY_PATH, &grants(&[CHANGED]), 1, MEMORY, &[], 0)
            .expect_err("fuel")
            .to_string();
        assert!(err.contains("fuel"), "{err}");
    }

    #[test]
    fn one_byte_of_memory_is_exceeded() {
        let source = "pub fn select() -> String {\n\
            let names = [\"a\", \"b\", \"c\"]\n\
            names[0] + names[1]\n\
        }\n";
        let err = evaluate(source, &BTreeSet::new(), FUEL, 1, &[], 0)
            .expect_err("memory")
            .to_string();
        assert!(err.contains("memory"), "{err}");
    }

    #[test]
    fn loops_end_in_fuel_exhaustion() {
        let source = "pub fn select() -> String {\n\
                let mut i = 0\n\
                while true { i = i + 1 }\n\
                \"never\"\n\
            }\n";
        let err = evaluate(source, &BTreeSet::new(), 10_000, MEMORY, &[], 0)
            .expect_err("fuel")
            .to_string();
        assert!(err.contains("fuel"), "{err}");
    }

    #[test]
    fn deep_recursion_hits_call_depth() {
        let source = "fn down(n: Int) -> Int { if n == 0 { 0 } else { down(n - 1) + 1 } }\n\
            pub fn select() -> String {\n\
                if down(1000) > 0 { \"deep\" } else { \"flat\" }\n\
            }\n";
        let err = evaluate(source, &BTreeSet::new(), 1_000_000, MEMORY, &[], 0)
            .expect_err("depth")
            .to_string();
        assert!(err.contains("depth"), "{err}");
    }

    #[test]
    fn traps_report_kind() {
        let source = "pub fn select() -> String {\n\
            let names = [\"a\"]\n\
            names[3]\n\
        }\n";
        let err = error(source, &[]);
        assert!(err.contains("IndexOutOfBounds"), "{err}");
    }

    #[test]
    fn dispatch_refuses_revoked_capability() {
        let facts = Facts {
            changed: true,
            revision_count: true,
            paths: &[],
            revisions: 0,
        };
        let linker = linker(&facts).expect("linker");
        let program = compile(BY_COUNT).expect("compile");
        let instance = linker.instantiate(&program).expect("instance");
        let mut revoked = Facts {
            changed: false,
            revision_count: false,
            paths: &[],
            revisions: 0,
        };
        let err = instance
            .call(&mut Vm::new(), &mut revoked, ENTRY, &[], Limits::default())
            .expect_err("denied");
        let CallError::Trap(trap) = err else {
            panic!("expected trap, got {err}");
        };
        let err = trapped(&trap, Limits::default()).to_string();
        assert!(err.contains("capability"), "{err}");
    }
}
