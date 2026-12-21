#![forbid(unsafe_code)]
//! `litze-desktop SESSION [--snap PNG]`: review parallel agent work in a native window.

mod bridge;
mod ui;
mod welcome;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [] => welcome::run(),
        [flag] if flag == "--version" || flag == "-V" => {
            println!("litze-desktop {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [flag, path] if flag == "--snap" => welcome::snapshot(std::path::Path::new(path)),
        _ => bridge::launch().and_then(|(client, snap)| ui::run(client, snap)),
    };
    if let Err(e) = result {
        eprintln!("litze-desktop: {e}");
        std::process::exit(1);
    }
}
