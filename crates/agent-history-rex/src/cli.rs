//! The `rex` command boundary. Commands are argv vectors, so paths and IDs
//! are never interpolated into shell source.
//!
//! Claude Code reports its state to the terminal with the Program Status
//! Protocol, and Rex keeps those records per terminal block. A record's owner
//! pid leads to `~/.claude/sessions/<pid>.json`, which names the Claude
//! session. Nothing here keeps state of its own.
use crate::{AgentState, OpenIn, Opened, Project, RexAgent, RexHost, RexSession};
use agent_history_core::{Agent, CoreError, Result, SessionId};
use agent_history_restore::plan::is_uuid;
use agent_history_tui::report::sanitize;
use serde::{de::DeserializeOwned, Deserialize};
use std::{ffi::OsString, path::Path, path::PathBuf};

/// Names the `rex` executable to run instead of the one on `PATH`.
pub const BIN_ENV: &str = "REX_BIN";

/// Where the Rex app installs its CLI, under the home directory. Rex runs an
/// action's command without the shell's `PATH`, so `rex` may not be found
/// there when Rex opens the browser.
const APP_BIN: &str = "Library/Application Support/com.superlogical.rex/RexServer/Versions/\
                       Current/Rex Server.app/Contents/MacOS/rex";

/// The block flavor of a Rex terminal.
const TERMINAL_FLAVOR: &str = "com.superlogical.terminal.shell";

/// The Program Status `app` Claude Code reports.
const CLAUDE_APP: &str = "claude-code";

/// `REX_BIN` when set, else `rex` from `PATH`, else the CLI inside the app.
pub fn rex_bin() -> OsString {
    if let Some(bin) = std::env::var_os(BIN_ENV).filter(|value| !value.is_empty()) {
        return bin;
    }
    if let Some(found) = on_path("rex") {
        return found.into();
    }
    let app = home().map(|home| home.join(APP_BIN));
    match app {
        Some(app) if app.is_file() => app.into(),
        _ => "rex".into(),
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Where Claude Code writes one `<pid>.json` per running process.
pub fn claude_sessions_dir() -> PathBuf {
    home().unwrap_or_default().join(".claude/sessions")
}

/// How a command that ran ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Exit {
    /// A zero exit, with what the command printed.
    Success(String),
    /// A nonzero exit: `status` describes it, `message` is the tool's own
    /// sanitized stderr.
    Failure { status: String, message: String },
}

pub trait CommandRunner {
    /// Runs `rex` with `args`. Failing to start it is an error; its exit
    /// status is the caller's to judge.
    fn run(&mut self, args: &[String]) -> Result<Exit>;
}

pub struct ProcessRunner {
    program: OsString,
}

impl ProcessRunner {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(rex_bin())
    }
}

impl CommandRunner for ProcessRunner {
    fn run(&mut self, args: &[String]) -> Result<Exit> {
        let output = std::process::Command::new(&self.program)
            .args(args)
            // The browser owns the terminal; a command reading it would take
            // keystrokes meant for the search box.
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => CoreError::Unsupported(format!(
                    "rex was not found; install Rex, put rex on PATH, or set {BIN_ENV}"
                )),
                _ => CoreError::Io(error),
            })?;
        if !output.status.success() {
            return Ok(Exit::Failure {
                status: output.status.to_string(),
                message: message(&output.stderr),
            });
        }
        let stdout = String::from_utf8(output.stdout)
            .map_err(|e| CoreError::Unsupported(format!("rex returned non-UTF-8 output: {e}")))?;
        Ok(Exit::Success(stdout))
    }
}

/// `rex`'s own stderr, as one sanitized line without its `Error: ` prefix.
fn message(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    let text = text.strip_prefix("Error: ").unwrap_or(text);
    sanitize(&text.replace('\n', " "))
}

/// Rex driven through its `rex` CLI.
pub struct RexCli<R> {
    runner: R,
    claude_sessions: PathBuf,
    warning: Option<String>,
}

impl RexCli<ProcessRunner> {
    pub fn from_env() -> Self {
        Self::new(ProcessRunner::from_env(), claude_sessions_dir())
    }
}

impl<R> RexCli<R> {
    /// `claude_sessions` is the directory of Claude Code's `<pid>.json` files.
    pub fn new(runner: R, claude_sessions: impl Into<PathBuf>) -> Self {
        Self {
            runner,
            claude_sessions: claude_sessions.into(),
            warning: None,
        }
    }

    pub fn into_inner(self) -> R {
        self.runner
    }

    /// The Claude session a Claude Code process serves, from its session
    /// file. A process that has not written one yet serves none.
    fn claude_session(&self, pid: Option<u32>) -> ClaudeSessionFile {
        let Some(pid) = pid else {
            return ClaudeSessionFile::default();
        };
        let path = self.claude_sessions.join(format!("{pid}.json"));
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
}

impl<R: CommandRunner> RexCli<R> {
    /// Runs a command whose failure is an error.
    fn run(&mut self, args: Vec<String>) -> Result<String> {
        match self.runner.run(&args)? {
            Exit::Success(stdout) => Ok(stdout),
            Exit::Failure { status, message } => Err(failed(&args, &status, &message)),
        }
    }

    /// Runs a command; `None` for a nonzero exit.
    fn try_run(&mut self, args: Vec<String>) -> Result<Option<String>> {
        match self.runner.run(&args)? {
            Exit::Success(stdout) => Ok(Some(stdout)),
            Exit::Failure { .. } => Ok(None),
        }
    }

    fn json<T: DeserializeOwned>(&mut self, args: Vec<String>) -> Result<T> {
        let command = command_name(&args);
        let stdout = self.run(args)?;
        parse(&command, &stdout)
    }

    /// Like [`Self::json`], but `None` for a nonzero exit or unexpected
    /// output: a block that closed or never answered is skipped.
    fn try_json<T: DeserializeOwned>(&mut self, args: Vec<String>) -> Result<Option<T>> {
        let stdout = self.try_run(args)?;
        Ok(stdout.and_then(|stdout| serde_json::from_str(&stdout).ok()))
    }

    /// Every Rex session whose ID can be passed on safely.
    fn sessions(&mut self) -> Result<Vec<Listed>> {
        let list: SessionList = self.json(args(["ls", "--json"]))?;
        Ok(list
            .sessions
            .into_iter()
            .filter(|session| is_rex_id(&session.session_id))
            .collect())
    }

    /// The terminal blocks of a session; none for one that closed meanwhile.
    fn terminals(&mut self, session_id: &str) -> Result<Vec<String>> {
        let inspect = args(["session", "inspect", "--json", "--", session_id]);
        let view: Option<SessionView> = self.try_json(inspect)?;
        Ok(view.map(terminal_blocks).unwrap_or_default())
    }

    /// The JSON a terminal block method returns; `None` when it fails.
    fn call<T: DeserializeOwned>(
        &mut self,
        session_id: &str,
        block_id: &str,
        method: &str,
    ) -> Result<Option<T>> {
        let call = vec![
            "block".to_string(),
            "call".into(),
            format!("--session={session_id}"),
            format!("--block={block_id}"),
            method.into(),
        ];
        self.try_json(call)
    }

    /// The Claude Code agent a terminal runs, if any.
    fn agent_in(&mut self, session_id: &str, block_id: &str) -> Result<Option<RexAgent>> {
        let status: Option<ProgramStatus> = self.call(session_id, block_id, "program_status")?;
        let Some(record) = status.and_then(claude_record) else {
            return Ok(None);
        };
        let claude = self.claude_session(record.owner.and_then(|owner| owner.pid));
        Ok(Some(RexAgent {
            rex_session_id: session_id.into(),
            block_id: block_id.into(),
            session: claude
                .session_id
                .filter(|id| is_uuid(id))
                .map(|id| SessionId::new(Agent::Claude, id)),
            cwd: claude.cwd,
            state: record.state.as_deref().and_then(AgentState::parse),
        }))
    }

    /// The foreground program's directory, else the one the shell last
    /// reported.
    fn terminal_dir(&mut self, session_id: &str, block_id: &str) -> Result<Option<PathBuf>> {
        let process: Option<Process> = self.call(session_id, block_id, "process")?;
        let foreground = process.and_then(|process| process.foreground);
        if let Some(cwd) = foreground.and_then(|program| program.cwd) {
            return Ok(Some(cwd));
        }
        let pwd: Option<Pwd> = self.call(session_id, block_id, "pwd")?;
        Ok(pwd
            .and_then(|pwd| pwd.pwd)
            .as_deref()
            .and_then(file_url_path))
    }

    /// Whether a terminal of the session works inside the project.
    fn works_in(&mut self, session_id: &str, project: &Project) -> Result<bool> {
        for block in self.terminals(session_id)? {
            let dir = self.terminal_dir(session_id, &block)?;
            if dir.is_some_and(|dir| project.contains(&dir)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Focuses the block, then asks the app to show its session. The app
    /// refuses that while its Remote Control is off; the pane is focused
    /// either way, so that is a warning, not a failure.
    fn focus_block(&mut self, session_id: &str, block_id: &str) -> Result<()> {
        let focus = vec![
            "focus".to_string(),
            format!("--session={session_id}"),
            "--".into(),
            block_id.into(),
        ];
        self.run(focus)?;
        let select = args(["do", "session.select", &format!("session_id={session_id}")]);
        if let Exit::Failure { message, .. } = self.runner.run(&select)? {
            self.warning = Some(format!(
                "focused the pane, but the app did not switch to it ({message}). \
                 Turn on Remote Control in Rex settings to allow this."
            ));
        }
        Ok(())
    }
}

impl<R: CommandRunner> RexHost for RexCli<R> {
    fn agents(&mut self) -> Result<Vec<RexAgent>> {
        let mut agents = Vec::new();
        for session in self.sessions()? {
            for block in self.terminals(&session.session_id)? {
                agents.extend(self.agent_in(&session.session_id, &block)?);
            }
        }
        Ok(agents)
    }

    fn focus(&mut self, agent: &RexAgent) -> Result<()> {
        if !is_rex_id(&agent.rex_session_id) || !is_rex_id(&agent.block_id) {
            return Err(CoreError::Unsupported(
                "Rex reported an invalid block ID".into(),
            ));
        }
        self.focus_block(&agent.rex_session_id, &agent.block_id)
    }

    fn session_for(&mut self, project: &Project) -> Result<Option<RexSession>> {
        let listed = self.sessions()?;
        let mut working = Vec::new();
        for session in &listed {
            if self.works_in(&session.session_id, project)? {
                working.push(session);
            }
        }
        Ok(choose(&listed, &working, &project.name))
    }

    fn open(&mut self, into: OpenIn<'_>, cwd: &Path, tab: &str, argv: &[String]) -> Result<Opened> {
        let cwd = utf8(cwd)?;
        let opened = match into {
            OpenIn::Session(session) => self.open_tab(session, cwd, tab, argv)?,
            OpenIn::NewSession(name) => self.open_session(name, cwd, tab, argv)?,
        };
        self.focus_block(&opened.rex_session_id, &opened.block_id)?;
        Ok(opened)
    }

    fn take_warning(&mut self) -> Option<String> {
        self.warning.take()
    }
}

impl<R: CommandRunner> RexCli<R> {
    fn open_tab(
        &mut self,
        session: &RexSession,
        cwd: &str,
        tab: &str,
        argv: &[String],
    ) -> Result<Opened> {
        if !is_rex_id(&session.session_id) {
            return Err(CoreError::Unsupported(
                "Rex reported an invalid session ID".into(),
            ));
        }
        let mut window = vec![
            "window".to_string(),
            "new".into(),
            format!("--session={}", session.session_id),
            format!("--cwd={cwd}"),
            "--keep-open".into(),
            "--json".into(),
            label_arg(tab)?,
            "--".into(),
        ];
        window.extend(argv.iter().cloned());
        let created: CreatedWindow = self.json(window)?;
        Ok(Opened {
            rex_session_id: session.session_id.clone(),
            block_id: first_block(created.block_ids)?,
        })
    }

    fn open_session(
        &mut self,
        name: &str,
        cwd: &str,
        tab: &str,
        argv: &[String],
    ) -> Result<Opened> {
        let mut new = vec![
            "new".to_string(),
            format!("--cwd={cwd}"),
            "--keep-open".into(),
            format!("--window={tab}"),
            "--json".into(),
            label_arg(name)?,
            "--".into(),
        ];
        new.extend(argv.iter().cloned());
        let created: CreatedSession = self.json(new)?;
        if !is_rex_id(&created.session_id) {
            return Err(CoreError::Unsupported(
                "Rex reported an invalid session ID".into(),
            ));
        }
        let window = created.initial_windows.into_iter().next();
        Ok(Opened {
            rex_session_id: created.session_id,
            block_id: first_block(window.map(|w| w.block_ids).unwrap_or_default())?,
        })
    }
}

/// The project's session among `listed`: the one session working in it;
/// among several, the one named after it; else any session named after it.
pub fn choose(listed: &[Listed], working: &[&Listed], name: &str) -> Option<RexSession> {
    let chosen = match working {
        [one] => Some(*one),
        _ => working
            .iter()
            .copied()
            .find(|session| session.label == name)
            .or_else(|| listed.iter().find(|session| session.label == name)),
    };
    chosen.map(|session| RexSession {
        session_id: session.session_id.clone(),
        label: session.label.clone(),
    })
}

fn args<const N: usize>(words: [&str; N]) -> Vec<String> {
    words.into_iter().map(String::from).collect()
}

/// The command's name for messages: its words before the first option.
fn command_name(args: &[String]) -> String {
    let words: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .take_while(|word| !word.starts_with('-'))
        .collect();
    words.join(" ")
}

fn failed(args: &[String], status: &str, message: &str) -> CoreError {
    let message = if message.is_empty() {
        "no message"
    } else {
        message
    };
    CoreError::Unsupported(format!(
        "`rex {}` failed with {status}: {message}",
        command_name(args)
    ))
}

fn parse<T: DeserializeOwned>(command: &str, stdout: &str) -> Result<T> {
    serde_json::from_str(stdout)
        .map_err(|e| CoreError::Unsupported(format!("unexpected `rex {command}` output: {e}")))
}

/// An ID Rex reported that can be passed back as an argument: one that could
/// be read as an option or carries control characters is refused.
fn is_rex_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('-') && !id.chars().any(char::is_control)
}

/// A label in the positional slot `rex` reads it from.
fn label_arg(label: &str) -> Result<String> {
    if is_rex_id(label) {
        Ok(label.into())
    } else {
        Err(CoreError::Unsupported(format!(
            "{label:?} cannot be a Rex label"
        )))
    }
}

fn first_block(block_ids: Vec<String>) -> Result<String> {
    block_ids
        .into_iter()
        .next()
        .filter(|id| is_rex_id(id))
        .ok_or_else(|| CoreError::Unsupported("Rex did not report the new terminal".into()))
}

fn utf8(cwd: &Path) -> Result<&str> {
    cwd.to_str()
        .ok_or_else(|| CoreError::Unsupported("session directory is not UTF-8".into()))
}

/// The path of a `file://` URL, percent-decoded; `None` for anything else.
fn file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    // The host part, usually empty or the machine's name, ends at the path.
    let path = &rest[rest.find('/')?..];
    let bytes = percent_decode(path.as_bytes())?;
    Some(PathBuf::from(String::from_utf8(bytes).ok()?))
}

fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&byte, tail)) = rest.split_first() {
        if byte != b'%' {
            decoded.push(byte);
            rest = tail;
            continue;
        }
        let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
        decoded.push(u8::from_str_radix(hex, 16).ok()?);
        rest = &tail[2..];
    }
    Some(decoded)
}

/// A session `rex ls --json` lists.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Listed {
    pub session_id: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Deserialize)]
struct SessionList {
    #[serde(default)]
    sessions: Vec<Listed>,
}

/// `rex session inspect --json`: windows of layers of blocks.
#[derive(Deserialize)]
struct SessionView {
    #[serde(default)]
    windows: Vec<WindowView>,
}

#[derive(Deserialize)]
struct WindowView {
    #[serde(default)]
    layers: Vec<LayerView>,
}

#[derive(Deserialize)]
struct LayerView {
    #[serde(default)]
    blocks: Vec<BlockView>,
}

#[derive(Deserialize)]
struct BlockView {
    block_id: String,
    #[serde(default)]
    flavor: String,
}

fn terminal_blocks(view: SessionView) -> Vec<String> {
    view.windows
        .into_iter()
        .flat_map(|window| window.layers)
        .flat_map(|layer| layer.blocks)
        .filter(|block| block.flavor == TERMINAL_FLAVOR && is_rex_id(&block.block_id))
        .map(|block| block.block_id)
        .collect()
}

#[derive(Deserialize)]
struct ProgramStatus {
    #[serde(default)]
    records: Vec<StatusRecord>,
}

#[derive(Deserialize)]
struct StatusRecord {
    /// Set on the records of an agent's background tasks; the agent's own
    /// record has none.
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    effective_app: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    owner: Option<Owner>,
}

#[derive(Deserialize)]
struct Owner {
    #[serde(default)]
    pid: Option<u32>,
}

/// The record Claude Code keeps for itself, not one of its tasks'.
fn claude_record(status: ProgramStatus) -> Option<StatusRecord> {
    status.records.into_iter().find(|record| {
        let app = record.effective_app.as_ref().or(record.app.as_ref());
        app.is_some_and(|app| app == CLAUDE_APP) && record.id.is_none()
    })
}

#[derive(Default, Deserialize)]
struct ClaudeSessionFile {
    #[serde(default, rename = "sessionId")]
    session_id: Option<String>,
    #[serde(default)]
    cwd: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Process {
    #[serde(default)]
    foreground: Option<Program>,
}

#[derive(Deserialize)]
struct Program {
    #[serde(default)]
    cwd: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Pwd {
    #[serde(default)]
    pwd: Option<String>,
}

#[derive(Deserialize)]
struct CreatedWindow {
    #[serde(default)]
    block_ids: Vec<String>,
}

#[derive(Deserialize)]
struct CreatedSession {
    session_id: String,
    #[serde(default)]
    initial_windows: Vec<CreatedWindow>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_history_core::test_support::TempDir;
    use std::os::unix::fs::PermissionsExt;

    const ID: &str = "00000000-0000-4000-8000-000000000001";
    const S1: &str = "session:1";
    const S2: &str = "session:2";

    /// Records each command and answers it from `answer`, which sees the
    /// command as one space-joined line.
    struct Fake {
        calls: Vec<String>,
        answer: Box<dyn FnMut(&str) -> Exit>,
    }

    impl CommandRunner for Fake {
        fn run(&mut self, args: &[String]) -> Result<Exit> {
            let line = args.join(" ");
            self.calls.push(line.clone());
            Ok((self.answer)(&line))
        }
    }

    fn fake(answer: impl FnMut(&str) -> Exit + 'static) -> Fake {
        Fake {
            calls: Vec::new(),
            answer: Box::new(answer),
        }
    }

    fn ok(stdout: &str) -> Exit {
        Exit::Success(stdout.into())
    }

    fn failure(message: &str) -> Exit {
        Exit::Failure {
            status: "exit status: 3".into(),
            message: message.into(),
        }
    }

    fn cli(answer: impl FnMut(&str) -> Exit + 'static) -> RexCli<Fake> {
        RexCli::new(fake(answer), "/nonexistent/claude/sessions")
    }

    const LS: &str = r#"{"sessions":[
        {"session_id":"session:1","label":"web"},
        {"session_id":"session:2","label":"api"},
        {"session_id":"--help","label":"odd"}]}"#;

    fn inspect(blocks: &[(&str, &str)]) -> String {
        let blocks: Vec<String> = blocks
            .iter()
            .map(|(id, flavor)| format!(r#"{{"block_id":"{id}","label":"","flavor":"{flavor}"}}"#))
            .collect();
        format!(
            r#"{{"session_id":"s","windows":[{{"window_id":"w","layers":[
                {{"layer_id":"l","kind":"tiled","blocks":[{}]}}]}}]}}"#,
            blocks.join(",")
        )
    }

    const SHELL: &str = TERMINAL_FLAVOR;

    #[test]
    fn agents_are_the_claude_records_of_every_terminal_with_their_claude_session() {
        let temp = TempDir::new("rex-agents").unwrap();
        std::fs::write(
            temp.path().join("42.json"),
            format!(r#"{{"pid":42,"sessionId":"{ID}","cwd":"/w/web","name":"x"}}"#),
        )
        .unwrap();
        let runner = fake(|line| match line {
            "ls --json" => ok(LS),
            "session inspect --json -- session:1" => ok(&inspect(&[
                ("block:a", SHELL),
                ("block:browser", "com.superlogical.web"),
                ("block:gone", SHELL),
                ("block:codex", SHELL),
            ])),
            "session inspect --json -- session:2" => ok(&inspect(&[("block:b", SHELL)])),
            "block call --session=session:1 --block=block:a program_status" => ok(r#"{"records":[
                {"id":"task1","state":"working","app":"claude-code","owner":{"pid":42}},
                {"state":"blocked","app":"claude-code","effective_app":"claude-code",
                 "owner":{"pid":42,"name":"2.1"}}]}"#),
            "block call --session=session:1 --block=block:gone program_status" => {
                failure("block not found")
            }
            "block call --session=session:1 --block=block:codex program_status" => {
                ok(r#"{"records":[{"state":"working","app":"codex","owner":{"pid":7}}]}"#)
            }
            "block call --session=session:2 --block=block:b program_status" => {
                ok(r#"{"records":[{"state":"dreaming","app":"claude-code","owner":{"pid":9}}]}"#)
            }
            other => panic!("unexpected `rex {other}`"),
        });
        let mut cli = RexCli::new(runner, temp.path());
        let agents = cli.agents().unwrap();
        assert_eq!(
            agents,
            [
                RexAgent {
                    rex_session_id: S1.into(),
                    block_id: "block:a".into(),
                    session: Some(SessionId::new(Agent::Claude, ID)),
                    cwd: Some("/w/web".into()),
                    state: Some(AgentState::Blocked),
                },
                RexAgent {
                    rex_session_id: S2.into(),
                    block_id: "block:b".into(),
                    session: None,
                    cwd: None,
                    state: None,
                },
            ],
            "no session file yet names no session, and an unknown state is not guessed"
        );
        let calls = cli.into_inner().calls;
        assert!(
            !calls.iter().any(|call| call.contains("--help")),
            "an ID that reads as an option is never passed: {calls:?}"
        );
        assert!(!calls.iter().any(|call| call.contains("block:browser")));
    }

    #[test]
    fn states_parse_and_a_rex_that_cannot_list_is_an_error() {
        for (raw, state) in [
            ("working", AgentState::Working),
            ("blocked", AgentState::Blocked),
            ("done", AgentState::Done),
            ("idle", AgentState::Idle),
            ("error", AgentState::Error),
        ] {
            assert_eq!(AgentState::parse(raw), Some(state));
        }
        let error = cli(|_| failure("connect: no such file"))
            .agents()
            .unwrap_err()
            .to_string();
        assert!(error.contains("`rex ls` failed"), "{error}");
        assert!(error.contains("connect: no such file"), "{error}");
        assert!(cli(|_| ok("not json")).agents().is_err());
    }

    fn project(name: &str, roots: &[&str]) -> Project {
        Project {
            name: name.into(),
            roots: roots.iter().map(PathBuf::from).collect(),
        }
    }

    /// `session:1` works in /w/web through its foreground program,
    /// `session:2` in /t/web/fix through the shell's reported directory.
    fn directories(line: &str) -> Exit {
        match line {
            "ls --json" => ok(LS),
            "session inspect --json -- session:1" => ok(&inspect(&[("block:a", SHELL)])),
            "session inspect --json -- session:2" => ok(&inspect(&[("block:b", SHELL)])),
            "block call --session=session:1 --block=block:a process" => {
                ok(r#"{"foreground":{"pid":1,"cwd":"/w/web/src"}}"#)
            }
            "block call --session=session:2 --block=block:b process" => {
                ok(r#"{"foreground":null}"#)
            }
            "block call --session=session:2 --block=block:b pwd" => {
                ok(r#"{"pwd":"file://mac.local/t/web/fix%20it"}"#)
            }
            other => panic!("unexpected `rex {other}`"),
        }
    }

    fn found(session_id: &str, label: &str) -> Option<RexSession> {
        Some(RexSession {
            session_id: session_id.into(),
            label: label.into(),
        })
    }

    #[test]
    fn the_project_session_is_the_one_working_in_any_of_its_checkouts() {
        let mut cli = cli(directories);
        let main_checkout = project("web", &["/w/web"]);
        assert_eq!(cli.session_for(&main_checkout).unwrap(), found(S1, "web"));
        let worktree = project("other", &["/t/web/fix it"]);
        assert_eq!(cli.session_for(&worktree).unwrap(), found(S2, "api"));
        // Neither works there, and no session is named for it.
        assert_eq!(cli.session_for(&project("cli", &["/w/cli"])).unwrap(), None);
    }

    #[test]
    fn without_a_session_working_there_the_one_named_for_the_project_is_used() {
        let mut cli = cli(directories);
        assert_eq!(
            cli.session_for(&project("api", &["/w/api"])).unwrap(),
            found(S2, "api")
        );
    }

    #[test]
    fn several_sessions_working_in_a_project_are_narrowed_by_name_or_not_at_all() {
        let listed = [
            Listed {
                session_id: S1.into(),
                label: "fix-a".into(),
            },
            Listed {
                session_id: S2.into(),
                label: "web".into(),
            },
            Listed {
                session_id: "session:3".into(),
                label: "fix-b".into(),
            },
        ];
        let both = [&listed[0], &listed[1]];
        assert_eq!(choose(&listed, &both, "web"), found(S2, "web"));
        let unnamed = [&listed[0], &listed[2]];
        assert_eq!(choose(&listed, &unnamed, "web"), found(S2, "web"));
        assert_eq!(
            choose(&listed, &unnamed, "cli"),
            None,
            "no guess between two"
        );
        assert_eq!(
            choose(&listed, &[&listed[2]], "web"),
            found("session:3", "fix-b")
        );
    }

    #[test]
    fn a_resume_opens_a_tab_in_the_project_session_and_focuses_it() {
        let mut cli = cli(|line| {
            if line.starts_with("window new") {
                ok(r#"{"window_id":"window:n","block_ids":["block:n"]}"#)
            } else {
                ok("")
            }
        });
        let into = RexSession {
            session_id: S1.into(),
            label: "web".into(),
        };
        let argv = vec!["claude".to_string(), "--resume".into(), ID.into()];
        let opened = cli
            .open(
                OpenIn::Session(&into),
                Path::new("/w/-odd dir; rm -rf ~"),
                "claude",
                &argv,
            )
            .unwrap();
        assert_eq!(
            opened,
            Opened {
                rex_session_id: S1.into(),
                block_id: "block:n".into()
            }
        );
        assert_eq!(cli.take_warning(), None);
        assert_eq!(
            cli.into_inner().calls,
            [
                format!(
                    "window new --session=session:1 --cwd=/w/-odd dir; rm -rf ~ --keep-open \
                     --json claude -- claude --resume {ID}"
                ),
                "focus --session=session:1 -- block:n".into(),
                "do session.select session_id=session:1".into(),
            ]
        );
    }

    #[test]
    fn a_project_without_a_session_gets_one_named_for_it() {
        let mut cli = cli(|line| {
            if line.starts_with("new ") {
                ok(r#"{"session_id":"session:n","initial_windows":[{"block_ids":["block:n"]}]}"#)
            } else if line.starts_with("do ") {
                failure("403 Forbidden: remote control is disabled")
            } else {
                ok("")
            }
        });
        let argv = vec!["codex".to_string(), "resume".into(), ID.into()];
        let opened = cli
            .open(
                OpenIn::NewSession("web"),
                Path::new("/w/web"),
                "codex",
                &argv,
            )
            .unwrap();
        assert_eq!(opened.rex_session_id, "session:n");
        assert_eq!(opened.block_id, "block:n");
        let warning = cli.take_warning().unwrap();
        assert!(warning.contains("did not switch"), "{warning}");
        assert!(warning.contains("403"), "{warning}");
        assert_eq!(cli.take_warning(), None, "a warning is reported once");
        assert_eq!(
            cli.into_inner().calls[0],
            format!("new --cwd=/w/web --keep-open --window=codex --json web -- codex resume {ID}")
        );
    }

    #[test]
    fn ids_and_labels_that_read_as_options_are_never_passed() {
        let mut cli = cli(|line| panic!("unexpected `rex {line}`"));
        for (session, block) in [(S1, ""), (S1, "--help"), (S1, "block:\u{1b}"), ("-s", "b")] {
            let agent = RexAgent {
                rex_session_id: session.into(),
                block_id: block.into(),
                session: None,
                cwd: None,
                state: None,
            };
            assert!(cli.focus(&agent).is_err(), "{session:?} {block:?}");
        }
        let argv = vec!["claude".to_string()];
        let named = cli.open(OpenIn::NewSession("--x"), Path::new("/w"), "claude", &argv);
        assert!(named.is_err());
        assert!(cli.into_inner().calls.is_empty());
    }

    #[test]
    fn file_urls_decode_to_paths() {
        assert_eq!(file_url_path("file:///w/a%20b"), Some("/w/a b".into()));
        assert_eq!(
            file_url_path("file://host/w/%E2%9C%93"),
            Some("/w/\u{2713}".into())
        );
        assert_eq!(file_url_path("file:///w/bad%2"), None);
        assert_eq!(file_url_path("https://x/w"), None);
        assert_eq!(file_url_path(""), None);
    }

    fn script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("rex");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The real process path against a stand-in `rex`: arguments arrive one
    /// per argv slot, and a failure carries the tool's own message.
    #[test]
    fn the_process_runner_passes_argv_and_reports_failures() {
        let temp = TempDir::new("rex-runner").unwrap();
        let log = temp.path().join("argv");
        let ok = script(
            temp.path(),
            &format!(
                "for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\n\
                 echo '{{\"session_id\":\"session:n\",\"initial_windows\":\
                 [{{\"block_ids\":[\"block:n\"]}}]}}'",
                log.display()
            ),
        );
        let mut cli = RexCli::new(ProcessRunner::new(&ok), temp.path());
        let argv = vec!["codex".to_string(), "resume".into(), ID.into()];
        let opened = cli
            .open(
                OpenIn::NewSession("a b; $(x)"),
                Path::new("/w/a b"),
                "codex",
                &argv,
            )
            .unwrap();
        assert_eq!(opened.block_id, "block:n");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!(
                "new\n--cwd=/w/a b\n--keep-open\n--window=codex\n--json\na b; $(x)\n--\n\
                 codex\nresume\n{ID}\n\
                 focus\n--session=session:n\n--\nblock:n\n\
                 do\nsession.select\nsession_id=session:n\n"
            )
        );

        let failing = script(temp.path(), "echo 'Error: no session \"x\"' >&2\nexit 3");
        let error = RexCli::new(ProcessRunner::new(&failing), temp.path())
            .agents()
            .unwrap_err()
            .to_string();
        assert!(error.contains("`rex ls` failed"), "{error}");
        assert!(error.contains(": no session \"x\""), "{error}");

        let missing = RexCli::new(ProcessRunner::new(temp.path().join("absent")), temp.path())
            .agents()
            .unwrap_err()
            .to_string();
        assert!(missing.contains("REX_BIN"), "{missing}");
    }
}
