use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: litze-site [--root DIR] [--out DIR]

Render docs/*.md and copy site/ into a static site for Cloudflare.
  --root DIR  repository root (default: current directory)
  --out DIR   output directory, replaced on each run (default: ROOT/scratch/site)";

fn main() -> ExitCode {
    let mut root = PathBuf::from(".");
    let mut out = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" | "--out" => {
                let Some(value) = args.next() else {
                    eprintln!("{arg} needs a value\n\n{USAGE}");
                    return ExitCode::from(2);
                };
                if arg == "--root" {
                    root = PathBuf::from(value);
                } else {
                    out = Some(PathBuf::from(value));
                }
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument `{other}`\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let out = out.unwrap_or_else(|| root.join("scratch/site"));
    match litze_site::build(&litze_site::Options {
        root,
        out: out.clone(),
    }) {
        Ok(report) => {
            println!(
                "Built {} pages and {} data files into {} ({} site assets copied).",
                report.pages.len(),
                report.data_files.len(),
                out.display(),
                report.copied_assets
            );
            for page in report.pages.iter().chain(&report.data_files) {
                println!("  {}{page}", litze_site::ORIGIN);
            }
            ExitCode::SUCCESS
        }
        Err(errors) => {
            eprintln!("site build failed with {} problem(s):", errors.len());
            for e in errors {
                eprintln!("  {e}");
            }
            ExitCode::FAILURE
        }
    }
}
