//! Command-line entry point for pinned Litze workspaces.

mod cli;

fn main() -> std::process::ExitCode {
    if let Err(error) = cli::run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        eprintln!("litze-mount: {error}");
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::InvalidData)
        {
            return std::process::ExitCode::from(65);
        }
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
