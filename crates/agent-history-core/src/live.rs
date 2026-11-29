//! Which native sessions a process on this machine is already running.
//!
//! A host names the session a pane started with, and Claude's own id moves on
//! from there: `/resume`, a fork or a continuation writes a new transcript
//! under a new id while the same pane keeps showing the conversation. Asking
//! the host alone therefore reports a live conversation as merely resumable,
//! and Enter starts a second process against a transcript that already has
//! one. The agent itself is not so forgetful: it carries the id it is serving
//! in its own command line, which is true whoever started it, Herdr or not.
//!
//! Claude Code also keeps a small record per running process,
//! `<config dir>/sessions/<pid>.json`, naming the session that process is
//! serving now, whatever its command line said when it started. A record
//! outlives a process that crashed, so it counts only while a process with
//! that pid and that start time is still running.
use crate::{Agent, SessionId};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

/// A per-process record is a few hundred bytes. Anything far larger is not
/// one, and is skipped rather than read.
const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// Every native session an agent process on this machine is serving.
///
/// A failure to ask is not a claim that nothing is running: it yields an
/// empty set, which only costs the caller the improvement this provides.
pub fn running_sessions() -> HashSet<SessionId> {
    let processes = processes();
    let mut ids = session_ids(processes.values().map(|p| p.command_line.as_str()));
    if let Some(root) = crate::adapters::claude::config_dir() {
        ids.extend(recorded_sessions(&root.join("sessions"), &processes));
    }
    ids
}

/// One of this user's processes, as `ps` lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Process {
    /// When it started, as `ps` prints `lstart` in UTC, single-spaced:
    /// `Sun Nov 29 12:19:13 2026`.
    pub started: String,
    pub command_line: String,
}

/// This user's processes by pid; empty when `ps` cannot be asked.
fn processes() -> HashMap<u32, Process> {
    // `-x` is this user's processes, which is as far as a resume could reach
    // anyway, and `ww` keeps the whole command line rather than a window's
    // worth of it. UTC is the zone Claude writes a record's start time in.
    let output = std::process::Command::new("/bin/ps")
        .args(["-xww", "-o", "pid=,lstart=,args="])
        .env("TZ", "UTC0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => {
            process_table(String::from_utf8_lossy(&output.stdout).lines())
        }
        _ => HashMap::new(),
    }
}

/// The words `lstart` prints: weekday, month, day, time and year.
const START_WORDS: usize = 5;

/// Parses `ps -o pid=,lstart=,args=` output. A line that does not have that
/// shape is skipped.
pub fn process_table<'a>(lines: impl Iterator<Item = &'a str>) -> HashMap<u32, Process> {
    let mut table = HashMap::new();
    for line in lines {
        let mut words = line.split_whitespace();
        let Some(Ok(pid)) = words.next().map(str::parse::<u32>) else {
            continue;
        };
        let started: Vec<&str> = words.by_ref().take(START_WORDS).collect();
        if started.len() < START_WORDS {
            continue;
        }
        let process = Process {
            started: started.join(" "),
            command_line: words.collect::<Vec<_>>().join(" "),
        };
        table.insert(pid, process);
    }
    table
}

/// What Claude Code records about one of its running processes. Only the
/// fields used here are read.
#[derive(Deserialize)]
struct ProcessRecord {
    pid: u32,
    #[serde(rename = "sessionId")]
    session_id: String,
    /// Absent from older records, which are then trusted on the pid alone.
    #[serde(rename = "procStart")]
    process_started: Option<String>,
}

/// The Claude sessions recorded in `dir` whose process is still running.
///
/// A record names its process by pid, and a pid is reused once its process
/// is gone, so a record from a process that crashed would otherwise mark its
/// session active for as long as an unrelated process holds the number. The
/// start time tells the two apart.
pub fn recorded_sessions(dir: &Path, processes: &HashMap<u32, Process>) -> HashSet<SessionId> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| is_record_name(&entry.file_name().to_string_lossy()))
        .filter(|entry| entry.metadata().is_ok_and(|m| m.len() <= MAX_RECORD_BYTES))
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .filter_map(|bytes| serde_json::from_slice::<ProcessRecord>(&bytes).ok())
        .filter(|record| is_uuid(&record.session_id))
        .filter(|record| is_running(record, processes))
        .map(|record| SessionId::new(Agent::Claude, record.session_id))
        .collect()
}

/// `<pid>.json`; the directory also holds other files beside the records.
fn is_record_name(name: &str) -> bool {
    name.strip_suffix(".json")
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

fn is_running(record: &ProcessRecord, processes: &HashMap<u32, Process>) -> bool {
    let Some(process) = processes.get(&record.pid) else {
        return false;
    };
    let Some(recorded) = &record.process_started else {
        return true;
    };
    let recorded = recorded.split_whitespace().collect::<Vec<_>>().join(" ");
    recorded == process.started
}

/// A hyphenated UUID, the only native session ID form recognized here.
pub fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].into_iter().all(|i| bytes[i] == b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| [8, 13, 18, 23].contains(&i) || b.is_ascii_hexdigit())
}

/// The sessions named by a list of command lines, one per line.
pub fn session_ids<'a>(command_lines: impl Iterator<Item = &'a str>) -> HashSet<SessionId> {
    command_lines.flat_map(session_ids_in).collect()
}

/// Every session one command line serves, judged by the shape of its
/// arguments rather than by the program's name: Claude runs from a versioned
/// path whose file name is a version number, not `claude`.
///
/// One process can serve more than one of them. A fork writes a new
/// transcript under a new ID while reading the one it grew out of, and both
/// are the conversation the reader was looking at, so resuming either would
/// put a second agent beside the one already showing it.
fn session_ids_in(command_line: &str) -> Vec<SessionId> {
    let argv: Vec<&str> = command_line.split_whitespace().collect();
    let values = |flag: &'static str| {
        argv.iter()
            .enumerate()
            .filter(move |(_, arg)| **arg == flag)
            .filter_map(|(i, _)| argv.get(i + 1).copied())
    };
    // The ID the agent writes under, which a fork sets for itself.
    let written = values("--session-id")
        .filter(|value| is_uuid(value))
        .map(|id| SessionId::new(Agent::Claude, id));
    // What `--resume` was pointed at: an ID, as this integration starts it,
    // or the transcript a fork grew out of.
    let read = values("--resume")
        .filter_map(resumed_session)
        .map(|id| SessionId::new(Agent::Claude, id));
    // `codex resume <id>`, whose subcommand is positional. The program is
    // checked here because `resume` is too ordinary a word to stand alone.
    let codex = argv
        .iter()
        .any(|arg| arg.rsplit('/').next() == Some("codex"))
        .then(|| values("resume").filter(|value| is_uuid(value)))
        .into_iter()
        .flatten()
        .map(|id| SessionId::new(Agent::Codex, id));
    written.chain(read).chain(codex).collect()
}

/// The session a `--resume` value names: an ID, or the transcript file of one.
fn resumed_session(value: &str) -> Option<&str> {
    if is_uuid(value) {
        return Some(value);
    }
    let id = value.rsplit('/').next()?.strip_suffix(".jsonl")?;
    is_uuid(id).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "00000000-0000-4000-8000-000000000001";
    const OTHER: &str = "00000000-0000-4000-8000-000000000002";

    fn one(command_line: &str) -> Vec<SessionId> {
        let mut ids = session_ids_in(command_line);
        ids.sort();
        ids
    }

    fn claude(id: &str) -> SessionId {
        SessionId::new(Agent::Claude, id)
    }

    /// The shape Claude's own background host runs in. Both conversations are
    /// the one on screen: resuming the transcript it grew out of would start a
    /// second agent beside the fork already showing it.
    #[test]
    fn a_fork_serves_the_conversation_it_read_as_well_as_the_one_it_writes() {
        let argv = format!(
            "/Users/x/.local/share/claude/versions/2.1.306 --session-id {ID} \
             --fork-session --resume /Users/x/.claude/projects/-p/{OTHER}.jsonl --model opus"
        );
        let mut expected = vec![claude(ID), claude(OTHER)];
        expected.sort();
        assert_eq!(one(&argv), expected);
    }

    #[test]
    fn the_form_this_integration_starts_is_recognized() {
        assert_eq!(one(&format!("claude --resume {ID}")), [claude(ID)]);
        assert_eq!(
            one(&format!("/usr/local/bin/codex resume {ID}")),
            [SessionId::new(Agent::Codex, ID)]
        );
    }

    #[test]
    fn a_resume_that_names_no_session_claims_none() {
        // Nothing here identifies a conversation, and guessing one would
        // suppress a resume the user is entitled to.
        for argv in [
            "claude",
            "claude --resume",
            "codex resume --last",
            "claude --resume /Users/x/.claude/projects/-p/latest.jsonl",
            &format!("claude --resume /Users/x/.claude/projects/-p/{ID}.json"),
            &format!("some-tool resume {ID}"),
            &format!("claude --session-id {}", &ID[..8]),
        ] {
            assert_eq!(one(argv), [], "{argv}");
        }
    }

    #[test]
    fn a_transcript_path_names_the_session_it_holds() {
        assert_eq!(
            one(&format!(
                "claude --resume /Users/x/.claude/projects/-p/{ID}.jsonl"
            )),
            [claude(ID)]
        );
    }

    const STARTED: &str = "Sun Nov 29 12:19:13 2026";

    fn table(lines: &[&str]) -> HashMap<u32, Process> {
        process_table(lines.iter().copied())
    }

    /// Writes `<pid>.json` records into a fresh directory, as Claude does.
    fn records(name: &str, files: &[(&str, String)]) -> crate::test_support::TempDir {
        let dir = crate::test_support::TempDir::new(name).unwrap();
        for (file, body) in files {
            std::fs::write(dir.path().join(file), body).unwrap();
        }
        dir
    }

    fn record(pid: u32, id: &str, started: Option<&str>) -> String {
        match started {
            Some(started) => format!(
                r#"{{"pid":{pid},"sessionId":"{id}","procStart":"{started}","status":"busy"}}"#
            ),
            None => format!(r#"{{"pid":{pid},"sessionId":"{id}"}}"#),
        }
    }

    #[test]
    fn the_process_table_keeps_each_pid_with_its_start_and_command_line() {
        let processes = table(&[
            "  18785 Sun Nov 29 12:19:13 2026     claude --resume x",
            " 9 Mon Nov  2 01:02:03 2026 /bin/zsh",
            "not a process line",
            "77 Sun Nov 29",
        ]);
        assert_eq!(processes.len(), 2);
        assert_eq!(processes[&18785].started, STARTED);
        assert_eq!(processes[&18785].command_line, "claude --resume x");
        assert_eq!(processes[&9].started, "Mon Nov 2 01:02:03 2026");
    }

    /// The record names the session the process serves now, which its
    /// command line may not: a plain `claude` names none at all.
    #[test]
    fn a_record_of_a_running_process_names_its_session() {
        let dir = records(
            "live-record",
            &[("18785.json", record(18785, ID, Some(STARTED)))],
        );
        let processes = table(&["18785 Sun Nov 29 12:19:13 2026 claude"]);
        assert_eq!(
            recorded_sessions(dir.path(), &processes),
            HashSet::from([claude(ID)])
        );
    }

    #[test]
    fn a_record_whose_process_is_gone_names_nothing() {
        let dir = records(
            "live-gone",
            &[("18785.json", record(18785, ID, Some(STARTED)))],
        );
        let processes = table(&["4242 Sun Nov 29 12:19:13 2026 claude"]);
        assert!(recorded_sessions(dir.path(), &processes).is_empty());
    }

    /// A crashed process leaves its record behind, and its pid can come back
    /// as some other program; the start time tells them apart.
    #[test]
    fn a_reused_pid_does_not_revive_a_stale_record() {
        let dir = records(
            "live-reused",
            &[("18785.json", record(18785, ID, Some(STARTED)))],
        );
        let processes = table(&["18785 Sun Nov 29 18:00:00 2026 /usr/bin/vim"]);
        assert!(recorded_sessions(dir.path(), &processes).is_empty());
    }

    #[test]
    fn a_record_without_a_start_time_is_trusted_on_its_pid() {
        let dir = records("live-unstarted", &[("18785.json", record(18785, ID, None))]);
        let processes = table(&["18785 Sun Nov 29 12:19:13 2026 claude"]);
        assert_eq!(
            recorded_sessions(dir.path(), &processes),
            HashSet::from([claude(ID)])
        );
    }

    #[test]
    fn files_that_are_not_records_are_ignored() {
        let dir = records(
            "live-other-files",
            &[
                ("18785.json", "{ not json".into()),
                ("18786.json", record(18786, "not-a-uuid", None)),
                ("notes.json", record(18787, ID, None)),
                ("18788.abc.key", record(18788, OTHER, None)),
            ],
        );
        let processes = table(&[
            "18785 Sun Nov 29 12:19:13 2026 claude",
            "18786 Sun Nov 29 12:19:13 2026 claude",
            "18787 Sun Nov 29 12:19:13 2026 claude",
            "18788 Sun Nov 29 12:19:13 2026 claude",
        ]);
        assert!(recorded_sessions(dir.path(), &processes).is_empty());
    }

    #[test]
    fn a_missing_records_directory_names_nothing() {
        let dir = crate::test_support::TempDir::new("live-no-dir").unwrap();
        assert!(recorded_sessions(&dir.path().join("sessions"), &HashMap::new()).is_empty());
    }

    #[test]
    fn each_agent_keeps_its_own_identifier_space() {
        let ids = session_ids(
            [
                format!("claude --resume {ID}"),
                format!("codex resume {ID}"),
                format!("claude --resume {ID}"),
            ]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .into_iter(),
        );
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&SessionId::new(Agent::Claude, ID)));
        assert!(ids.contains(&SessionId::new(Agent::Codex, ID)));
    }
}
