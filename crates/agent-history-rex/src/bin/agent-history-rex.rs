use agent_history_rex::{cli::RexCli, integration::RexIntegration};
use agent_history_tui::{report, run};
use std::io;
use std::process::ExitCode;

/// Variables Rex sets in the terminals it hosts. Older Rex builds set
/// `REX_SESSION`; current ones set `REX_BLOCK` (the pane) and no longer
/// export the session, so either one marks a Rex terminal.
const REX_TERMINAL_MARKERS: [&str; 2] = ["REX_BLOCK", "REX_SESSION"];

fn main() -> ExitCode {
    report::exit("agent-history-rex", start())
}

fn start() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let integration = || RexIntegration::new(RexCli::from_env());
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return run(args, &mut integration());
    }
    if !in_rex_terminal() {
        return Err(io::Error::other(
            "Open a terminal in Rex, or use agent-history browse for standalone search.",
        ));
    }
    run(
        args,
        &mut integration().with_background_host(|| Box::new(RexCli::from_env())),
    )
}

fn in_rex_terminal() -> bool {
    REX_TERMINAL_MARKERS
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}
