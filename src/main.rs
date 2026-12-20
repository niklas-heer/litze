//! The `litze` command-line interface.

use std::process::ExitCode;

use litze::{Check, ComposeError, Snapshot, Verdict, View, compose, verify};

const RETRY: &str = "config/retry.toml";
const HTTP: &str = "config/http.toml";
const DEADLINE_SECS: u64 = 6;

const USAGE: &str = "\
Usage: litze <command>

Commands:
  demo       Show two agents whose changes pass alone and fail together
  help       Show this help
  version    Show the version
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["demo"] => {
            print!("{}", demo());
            ExitCode::SUCCESS
        }
        [] | ["help" | "-h" | "--help"] => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        ["version" | "-V" | "--version"] => {
            println!("litze {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("litze: unknown arguments: {}\n\n{USAGE}", other.join(" "));
            ExitCode::from(2)
        }
    }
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

fn worst_case(view: &dyn View) -> Result<(u64, u64), String> {
    Ok((
        setting(view, RETRY, "attempts")?,
        setting(view, HTTP, "timeout_secs")?,
    ))
}

fn deadline_check() -> Check {
    Check::new("deadline", |view| {
        let (attempts, timeout) = worst_case(view)?;
        let total = attempts.saturating_mul(timeout);
        if total <= DEADLINE_SECS {
            Ok(())
        } else {
            Err(format!(
                "{attempts} attempts x {timeout}s = {total}s exceeds {DEADLINE_SECS}s"
            ))
        }
    })
}

fn report(out: &mut Vec<String>, view: &dyn View, verdict: &Verdict) {
    let detail = match worst_case(view) {
        Ok((attempts, timeout)) => format!(
            "{attempts} attempts x {timeout}s = {}s (limit {DEADLINE_SECS}s)",
            attempts.saturating_mul(timeout)
        ),
        Err(err) => err,
    };
    let status = if verdict.passed() { "pass" } else { "FAIL" };
    out.push(format!("  check deadline: {detail}  {status}\n"));
}

fn demo() -> String {
    let mut out = Vec::new();
    let base = Snapshot::new([(RETRY, "attempts = 2\n"), (HTTP, "timeout_secs = 2\n")]);
    let check = deadline_check();

    out.push("Two agents, one six-second deadline\n\n".into());
    out.push(format!("base {} ({} files)\n", base.id(), base.len()));
    report(&mut out, &base, &verify(&base, &[&check]));

    let mut agent_a = base.fork("agent-a");
    agent_a.write(RETRY, "attempts = 3\n");
    out.push(format!("\n{}: {RETRY} attempts 2 -> 3\n", agent_a.name()));
    report(&mut out, &agent_a, &verify(&agent_a, &[&check]));

    let mut agent_b = base.fork("agent-b");
    agent_b.write(HTTP, "timeout_secs = 3\n");
    out.push(format!(
        "\n{}: {HTTP} timeout_secs 2 -> 3\n",
        agent_b.name()
    ));
    report(&mut out, &agent_b, &verify(&agent_b, &[&check]));

    out.push("\ncompose agent-a + agent-b\n".into());
    match compose(&base, &[agent_a.change(), agent_b.change()]) {
        Ok(candidate) => {
            let paths: Vec<&str> = candidate.edits().map(|(path, _)| path).collect();
            out.push(format!(
                "  no conflicts; candidate changes {}\n",
                paths.join(", ")
            ));
            let checked = candidate.check(&[&check]);
            report(&mut out, &candidate, checked.verdict());
            if checked.accept().is_some() {
                out.push("  candidate accepted\n".into());
            } else {
                out.push("  candidate rejected: each change passes alone, together they miss the deadline\n".into());
            }
        }
        Err(err) => out.push(format!("  {err}\n")),
    }

    let mut agent_c = base.fork("agent-c");
    if let Err(err) = agent_c.delete(HTTP) {
        out.push(format!("  {err}\n"));
    }
    out.push(format!(
        "\n{}: deletes {HTTP}\ncompose agent-b + agent-c\n",
        agent_c.name()
    ));
    match compose(&base, &[agent_b.change(), agent_c.change()]) {
        Ok(_) => out.push("  unexpectedly composed\n".into()),
        Err(ComposeError::Conflicts(conflicts)) => {
            for conflict in conflicts {
                out.push(format!("  {conflict}\n"));
            }
            out.push("  candidate not built: no change wins by default\n".into());
        }
        Err(err) => out.push(format!("  {err}\n")),
    }

    out.push(format!(
        "\nbase unchanged: {} ({RETRY}: attempts = 2)\n",
        base.id()
    ));
    out.concat()
}
