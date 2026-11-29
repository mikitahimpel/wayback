use super::common::*;
use crate::*;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct ClaudeAdapter {
    pub roots: Vec<PathBuf>,
}
impl ClaudeAdapter {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            roots: roots.into_iter().collect(),
        }
    }
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self::new([root.into()])
    }
}
/// Claude Code's configuration directory: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".claude")))
}
impl Default for ClaudeAdapter {
    fn default() -> Self {
        Self::new(config_dir().map(|p| p.join("projects")))
    }
}
impl AgentAdapter for ClaudeAdapter {
    fn agent(&self) -> Agent {
        Agent::Claude
    }
    fn discover(&self) -> Result<Vec<SessionFile>> {
        discover_jsonl(&self.roots)
    }
    fn discover_until(&self, stop: &std::sync::atomic::AtomicBool) -> Result<Vec<SessionFile>> {
        discover_jsonl_until(&self.roots, stop)
    }
    fn parse_record(
        &self,
        session: &Session,
        record: &[u8],
        source: SourceRef,
    ) -> Result<ParsedRecord> {
        let v = object(record)?;
        let native = string(v.get("sessionId").or_else(|| v.get("session_id")));
        let cwd = string(v.get("cwd")).map(PathBuf::from);
        let metadata = SessionMetadataPatch {
            native_id: native,
            cwd,
            started_at: timestamp(v.get("timestamp")),
            git: recorded_git(&v),
        };
        if v.get("isMeta").and_then(|v| v.as_bool()) == Some(true)
            || v.get("is_meta").and_then(|v| v.as_bool()) == Some(true)
        {
            return Ok(ParsedRecord {
                metadata,
                events: vec![],
            });
        }
        let kind = match string(v.get("type")).as_deref() {
            Some("user") => EventKind::User,
            Some("assistant") => EventKind::Assistant,
            _ => {
                return Ok(ParsedRecord {
                    metadata,
                    events: vec![],
                })
            }
        };
        let msg = v.get("message").unwrap_or(&v);
        let content = msg.get("content").unwrap_or(msg);
        // Tool results and tool calls are protocol traffic, not conversation text.
        if kind == EventKind::User
            && content.as_array().is_some_and(|blocks| {
                !blocks.is_empty()
                    && blocks
                        .iter()
                        .all(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
            })
        {
            return Ok(ParsedRecord {
                metadata,
                events: vec![],
            });
        }
        let mut events = Vec::new();
        if let Some(s) = text(content) {
            if !s.trim().is_empty() {
                events.push(NormalizedEvent {
                    session_id: session.id.clone(),
                    kind,
                    timestamp: timestamp(v.get("timestamp")),
                    source,
                    text: s,
                });
            }
        }
        Ok(ParsedRecord { metadata, events })
    }
}

/// Claude Code records the branch on every conversational line and the repository
/// identity only when a pull request is in play. It records no commit.
fn recorded_git(v: &serde_json::Value) -> Option<RecordedGit> {
    let git = RecordedGit {
        repository_url: None,
        repository: non_empty(string(
            v.get("prRepository").or_else(|| v.get("pr_repository")),
        )),
        branch: branch_name(string(v.get("gitBranch").or_else(|| v.get("git_branch")))),
        commit: None,
    };
    (!git.is_empty()).then_some(git)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session() -> Session {
        Session {
            id: SessionId::new(Agent::Claude, "fixture"),
            source: source("fixture.jsonl".as_ref(), 1, 0, 0),
            cwd: None,
            repository: None,
            repository_root: None,
            worktree: None,
            branch: None,
            commit: None,
            started_at: None,
            ended_at: None,
            git_observed_at: None,
        }
    }
    #[test]
    fn extracts_text_and_skips_protocol_fields() {
        let r = br#"{"type":"assistant","sessionId":"s","message":{"role":"assistant","content":[{"type":"text","text":"Unicode \u2603 answer"},{"type":"tool_use","id":"secret","input":{"password":"no"}}]}}"#;
        let parsed = ClaudeAdapter::with_root(".")
            .parse_record(
                &session(),
                r,
                source("fixture.jsonl".as_ref(), 1, 0, r.len()),
            )
            .unwrap();
        assert_eq!(parsed.events[0].text, "Unicode ☃ answer");
        assert!(!parsed.events[0].text.contains("secret"));
    }
    #[test]
    fn records_transcript_branch_and_pull_request_repository() {
        let adapter = ClaudeAdapter::with_root(".");
        let r = br#"{"type":"user","sessionId":"s","cwd":"/gone/worktree","gitBranch":"feature/prices","prRepository":"owner/name","message":{"content":"question"}}"#;
        let parsed = adapter
            .parse_record(&session(), r, source("x".as_ref(), 1, 0, r.len()))
            .unwrap();
        let git = parsed.metadata.git.unwrap();
        assert_eq!(git.branch.as_deref(), Some("feature/prices"));
        assert_eq!(git.repository.as_deref(), Some("owner/name"));
        assert_eq!(git.repository_url, None);
        assert_eq!(git.commit, None);
        assert_eq!(parsed.metadata.cwd, Some(PathBuf::from("/gone/worktree")));
    }
    #[test]
    fn a_non_git_cwd_records_no_provenance() {
        let adapter = ClaudeAdapter::with_root(".");
        for r in [
            &br#"{"type":"user","cwd":"/tmp/plain","gitBranch":"","message":{"content":"hi"}}"#[..],
            &br#"{"type":"user","cwd":"/tmp/plain","message":{"content":"hi"}}"#[..],
            &br#"{"type":"user","cwd":"/tmp/plain","gitBranch":"HEAD","message":{"content":"hi"}}"#
                [..],
            &br#"{"type":"user","cwd":"/tmp/plain","gitBranch":7,"message":{"content":"hi"}}"#[..],
        ] {
            let parsed = adapter
                .parse_record(&session(), r, source("x".as_ref(), 1, 0, r.len()))
                .unwrap();
            assert_eq!(parsed.metadata.git, None);
        }
    }
    #[test]
    fn malformed_is_an_error() {
        assert!(ClaudeAdapter::with_root(".")
            .parse_record(&session(), b"{", source("x".as_ref(), 1, 0, 1))
            .is_err());
    }
    #[test]
    fn excludes_meta_and_tool_result_but_keeps_mixed_user_text() {
        let adapter = ClaudeAdapter::with_root(".");
        let meta = br#"{"type":"user","isMeta":true,"message":{"content":"hidden"}}"#;
        assert!(adapter
            .parse_record(&session(), meta, source("x".as_ref(), 1, 0, meta.len()))
            .unwrap()
            .events
            .is_empty());
        let mixed = br#"{"type":"user","message":{"content":[{"type":"text","text":"question"},{"type":"tool_result","content":[{"type":"text","text":"secret output"}]}]}}"#;
        let parsed = adapter
            .parse_record(&session(), mixed, source("x".as_ref(), 1, 0, mixed.len()))
            .unwrap();
        assert_eq!(parsed.events[0].text, "question");
        assert!(!parsed.events[0].text.contains("secret"));
    }
}
