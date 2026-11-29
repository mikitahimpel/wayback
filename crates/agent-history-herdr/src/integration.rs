//! Herdr-specific actions for the shared Agent History browser.
use crate::{restore, resume_in_host, HostRuntime, Resumed};
use agent_history_core::{
    availability::Availability, preview::preview_source, CoreError, Priorities, Result,
    ResultPrioritizer, Session, SqliteStore,
};
use agent_history_restore::{already_running_notice, resumed_notice};
use agent_history_tui::{
    BackgroundPrioritizer, BrowserState, Integration, Key, Mode, Palette, SessionState,
};
use std::sync::Arc;

/// Opens a second, independent connection to Herdr, for the priority query
/// the browser runs on a worker thread. The browser's own connection stays
/// where the keystrokes are, so neither waits for the other.
pub type HostFactory = Arc<dyn Fn() -> Box<dyn HostRuntime + Send> + Send + Sync>;

/// The Herdr adapter owns restoration choices and host side effects. Search,
/// selection, and rendering remain in `agent-history-tui`.
pub struct HerdrIntegration<H> {
    host: H,
    recovery: Vec<restore::RecoveryChoice>,
    confirmation_text: Option<String>,
    palette: Palette,
    host_titled: bool,
    background_host: Option<HostFactory>,
}

impl<H> HerdrIntegration<H> {
    pub fn new(host: H) -> Self {
        Self {
            host,
            recovery: Vec::new(),
            confirmation_text: None,
            palette: Palette::terminal(),
            host_titled: false,
            background_host: None,
        }
    }

    /// Lets the browser ask the host which sessions are running without
    /// blocking on the answer, by opening a connection of its own for the
    /// worker thread. Without this the query runs where the browser draws,
    /// and opening it waits for Herdr.
    pub fn with_background_host(
        mut self,
        open: impl Fn() -> Box<dyn HostRuntime + Send> + Send + Sync + 'static,
    ) -> Self {
        self.background_host = Some(Arc::new(open));
        self
    }

    /// Declares that Herdr frames this pane with a title, as it does for
    /// plugin panes, so the browser does not repeat it.
    pub fn with_host_title(mut self, host_titled: bool) -> Self {
        self.host_titled = host_titled;
        self
    }

    /// Colors the browser with `palette`, normally Herdr's configured theme
    /// from [`crate::theme::palette_from_env`].
    pub fn with_palette(mut self, palette: Palette) -> Self {
        self.palette = palette;
        self
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    fn session(
        &self,
        state: &BrowserState,
        store: &SqliteStore,
    ) -> Result<agent_history_core::Session> {
        let result = state
            .selected_result()
            .ok_or_else(|| CoreError::Unsupported("no session selected".into()))?;
        preview_source(store, &result.source, 0)?;
        let session = agent_history_core::preview::session_for_source(store, &result.source)?;
        if session.id != result.session_id {
            return Err(CoreError::Unsupported(
                "selected session metadata is stale".into(),
            ));
        }
        Ok(session)
    }

    fn resume(&mut self, state: &mut BrowserState, store: &SqliteStore) -> Result<()>
    where
        H: HostRuntime,
    {
        let session = match self.session(state, store) {
            Err(CoreError::StaleSource) => {
                // Usually a running agent that has written since the last scan.
                // Nothing is done to the host until the index has caught up.
                state.reindex_wanted = true;
                state.notice =
                    Some("Reading this conversation again; press Enter in a moment".into());
                return Ok(());
            }
            session => session?,
        };
        if !session.cwd.as_ref().is_some_and(|p| p.is_dir()) {
            self.recovery = restore::recovery_options(
                &session,
                session.repository_root.as_ref().is_some_and(|p| p.is_dir()),
                session.worktree.as_ref().is_some_and(|p| p.exists()),
            )
            .choices;
            state.mode = Mode::Action;
            return Ok(());
        }
        // The browser stays open so one search can resume several sessions.
        // Herdr focuses the resumed pane, so this is what the user sees on return.
        match resume_in_host(&mut self.host, &session)? {
            Resumed::AlreadyRunning => {
                // The conversation has a live process that no pane here
                // accounts for. Starting another would put two agents on one
                // transcript, so it is shown where it can be shown: here.
                state.show_preview(store)?;
                state.notice = Some(already_running_notice(&session));
            }
            outcome => state.notice = Some(resumed_notice(&session, outcome)),
        }
        Ok(())
    }
}

/// The one priority group: sessions whose agent is running in Herdr now.
pub const RUNNING: u32 = 0;

/// Surfaces sessions whose agent Herdr is running, ahead of relevance order.
impl<H: HostRuntime> ResultPrioritizer for HerdrIntegration<H> {
    /// Asks Herdr once for its workspaces and agents. A failed query only
    /// means nothing is prioritized. The answer can be stale by the time Enter
    /// is pressed, and Enter does not rely on it: resuming asks Herdr again.
    fn prioritize(&mut self, sessions: &[Session]) -> Priorities {
        crate::live_priorities(&mut self.host, sessions)
    }
}

impl<H: HostRuntime> Integration for HerdrIntegration<H> {
    fn title(&self) -> &str {
        "Agent History — Herdr"
    }

    fn enter_label(&self) -> &str {
        "Resume"
    }

    fn host_draws_title(&self) -> bool {
        self.host_titled
    }

    fn preview_enter_label(&self) -> Option<&str> {
        Some("Resume")
    }

    fn palette(&self) -> Palette {
        self.palette
    }

    fn prioritizer(&mut self) -> Option<&mut dyn ResultPrioritizer> {
        Some(self)
    }

    /// Preferred over [`Self::prioritizer`] whenever a second connection to
    /// Herdr is available, so that the commands and the process scan this
    /// query needs are paid for beside the browser rather than before it.
    fn background_prioritizer(&mut self) -> Option<BackgroundPrioritizer> {
        let open = self.background_host.clone()?;
        Some(Box::new(move |sessions| {
            crate::live_priorities(open().as_mut(), sessions)
        }))
    }

    fn availability_label(&self, state: SessionState) -> &str {
        match state {
            SessionState::Prioritized(_) => "running",
            SessionState::Stored(Availability::OnDisk) => "resumable",
            SessionState::Stored(Availability::Recoverable) => "recoverable",
            SessionState::Stored(Availability::RepositoryKnown) => "repo gone",
            SessionState::Stored(Availability::TranscriptOnly) => "transcript",
        }
    }

    fn action_lines(&self) -> Vec<String> {
        if let Some(text) = &self.confirmation_text {
            return vec![
                "The recorded workspace is unavailable.".into(),
                text.clone(),
            ];
        }
        let mut lines = vec!["The recorded workspace is unavailable.".into()];
        if self
            .recovery
            .contains(&restore::RecoveryChoice::RecreateWorktree)
        {
            lines.push("w — Recreate worktree and resume (confirmation follows)".into());
        }
        if self
            .recovery
            .contains(&restore::RecoveryChoice::ExistingRepository)
        {
            lines.push("r — Resume in existing repository".into());
        }
        lines.push("v — View original conversation    c/Esc — Cancel".into());
        lines
    }

    fn handle(&mut self, key: Key, state: &mut BrowserState, store: &SqliteStore) -> Result<bool> {
        state.error = None;
        match state.mode {
            Mode::Action => match key {
                Key::Char('y') if self.confirmation_text.is_some() => {
                    let session = self.session(state, store)?;
                    let plan = restore::plan_recreate(&session)?;
                    restore::execute_recreate(&plan, restore::Confirmation::confirmed())?;
                    self.confirmation_text = None;
                    self.resume(state, store)?;
                    Ok(true)
                }
                Key::Char('n') | Key::Esc if self.confirmation_text.is_some() => {
                    self.confirmation_text = None;
                    Ok(true)
                }
                _ if self.confirmation_text.is_some() => Ok(true),
                Key::Char('w')
                    if self
                        .recovery
                        .contains(&restore::RecoveryChoice::RecreateWorktree) =>
                {
                    let session = self.session(state, store)?;
                    let plan = restore::plan_recreate(&session)?;
                    self.confirmation_text = Some(format!(
                        "Create {} at commit {}? y = confirm, n/Esc = back",
                        plan.worktree.display(),
                        session.commit.as_deref().unwrap_or("unknown")
                    ));
                    Ok(true)
                }
                Key::Char('r')
                    if self
                        .recovery
                        .contains(&restore::RecoveryChoice::ExistingRepository) =>
                {
                    let mut session = self.session(state, store)?;
                    session.cwd = session.repository_root.clone();
                    let outcome = resume_in_host(&mut self.host, &session)?;
                    state.mode = Mode::Results;
                    state.notice = Some(resumed_notice(&session, outcome));
                    Ok(true)
                }
                Key::Char('v') => {
                    state.show_preview(store)?;
                    Ok(true)
                }
                Key::Char('c') | Key::Esc => {
                    state.mode = Mode::Results;
                    self.confirmation_text = None;
                    Ok(true)
                }
                _ => Ok(true),
            },
            Mode::Preview if matches!(key, Key::Enter) => {
                self.resume(state, store)?;
                Ok(true)
            }
            Mode::Query | Mode::Results if matches!(key, Key::Enter) => {
                self.resume(state, store)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_history_core::{
        adapters::ClaudeAdapter, git_command, index::index_all, AgentAdapter, Session, SqliteStore,
    };
    use agent_history_tui::{BrowserState, Key, Mode};
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "herdr-adapter-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[derive(Clone, Default)]
    struct Host {
        effects: Vec<String>,
        session: Option<Session>,
        workspaces: Vec<crate::resume::WorkspaceRecord>,
        agents: Vec<crate::resume::LiveAgent>,
        unreachable: bool,
    }
    impl HostRuntime for Host {
        fn workspaces(&mut self) -> Result<Vec<crate::resume::WorkspaceRecord>> {
            self.effects.push("list".into());
            Ok(self.workspaces.clone())
        }
        fn agents(&mut self) -> Result<Vec<crate::resume::LiveAgent>> {
            if self.unreachable {
                return Err(CoreError::Unsupported("herdr is not running".into()));
            }
            Ok(self.agents.clone())
        }
        fn focus_workspace(&mut self, _: &str) -> Result<()> {
            self.effects.push("focus".into());
            Ok(())
        }
        fn focus_agent(&mut self, _: &str) -> Result<()> {
            self.effects.push("agent focus".into());
            Ok(())
        }
        fn open_workspace(&mut self, cwd: &Path) -> Result<crate::resume::WorkspaceRecord> {
            self.effects.push("open".into());
            Ok(crate::resume::WorkspaceRecord {
                id: "w".into(),
                cwd: cwd.into(),
                root_pane_id: None,
                root_pane_occupied: false,
                created: false,
            })
        }
        fn start_agent(
            &mut self,
            _: &crate::resume::WorkspaceRecord,
            s: &Session,
            p: &crate::resume::NativeResumePlan,
        ) -> Result<()> {
            assert_eq!(p.argv.last(), Some(&s.id.native_id));
            self.effects.push("resume".into());
            self.session = Some(s.clone());
            Ok(())
        }
    }
    fn fixture(t: &Temp, cwd: &Path) -> (SqliteStore, PathBuf) {
        let root = t.0.join("histories");
        fs::create_dir(&root).unwrap();
        let source = root.join("native.jsonl");
        fs::write(&source, format!("{}\n{}\n", serde_json::json!({"type":"user","sessionId":"00000000-0000-4000-8000-000000000001","cwd":cwd,"message":{"content":"portfolio visibility original question"}}), serde_json::json!({"type":"assistant","message":{"content":"full original answer not protocol"}}))).unwrap();
        let mut db = SqliteStore::open(t.0.join("private/index.sqlite")).unwrap();
        let adapters: Vec<Box<dyn AgentAdapter>> = vec![Box::new(ClaudeAdapter::with_root(root))];
        index_all(&mut db, &adapters).unwrap();
        (db, source)
    }
    fn search(state: &mut BrowserState, db: &SqliteStore) {
        for c in "portfolio visibility".chars() {
            state
                .handle(if c == ' ' { Key::Space } else { Key::Char(c) }, db)
                .unwrap();
        }
    }
    fn enter(state: &mut BrowserState, db: &SqliteStore, integration: &mut HerdrIntegration<Host>) {
        integration.handle(Key::Enter, state, db).unwrap();
    }

    /// A host whose workspace at `cwd` runs the fixture's session.
    fn running(db: &SqliteStore, cwd: &Path) -> Host {
        let session = db.sessions().unwrap().remove(0);
        Host {
            workspaces: vec![crate::resume::WorkspaceRecord {
                id: "w".into(),
                cwd: cwd.into(),
                root_pane_id: None,
                root_pane_occupied: false,
                created: false,
            }],
            agents: vec![crate::resume::LiveAgent {
                id: "a".into(),
                workspace_id: "w".into(),
                agent: session.id.agent,
                cwd: session.cwd.clone(),
                session_id: Some(session.id),
                name: None,
            }],
            ..Host::default()
        }
    }

    #[test]
    fn running_sessions_are_prioritized_and_marked_running() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0);
        let sessions = db.sessions().unwrap();
        let mut i = HerdrIntegration::new(running(&db, &t.0));
        let priorities = i.prioritize(&sessions);
        assert_eq!(priorities.len(), 1);
        assert_eq!(priorities.group(&sessions[0].id), Some(RUNNING));
        let mut s = BrowserState::default();
        s.set_priorities(priorities, &db);
        search(&mut s, &db);
        assert_eq!(s.prioritized, 1);
        assert_eq!(s.results[0].session_id, sessions[0].id);
        let state = s.availability.state(&sessions[0].id).unwrap();
        assert_eq!(i.availability_label(state), "running");
        // Nothing running here, whether Herdr answers or not: nothing is
        // prioritized.
        i.host_mut().agents.clear();
        assert!(i.prioritize(&sessions).is_empty());
        let mut unreachable = HerdrIntegration::new(Host {
            unreachable: true,
            ..running(&db, &t.0)
        });
        assert!(unreachable.prioritize(&sessions).is_empty());
    }

    /// The browser runs this query on a worker thread, so what that thread
    /// answers must be what the integration would have answered in place.
    /// Opening the panel used to wait for it: a Herdr command per workspace
    /// and a scan of the process table, which is most of a startup.
    #[test]
    fn the_background_query_answers_as_the_direct_one_does() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0);
        let sessions = db.sessions().unwrap();
        let host = running(&db, &t.0);
        let mut i = HerdrIntegration::new(host.clone())
            .with_background_host(move || Box::new(host.clone()));
        let direct = i.prioritize(&sessions);
        assert_eq!(direct.group(&sessions[0].id), Some(RUNNING));
        let mut background = i.background_prioritizer().expect("a query for the worker");
        assert_eq!(background(&sessions), direct);
        // Asked again, it answers again: the browser re-asks after a scan.
        assert_eq!(background(&sessions), direct);
    }

    /// Without a second connection to the host there is nothing to run on a
    /// worker, and the browser asks the integration in place instead.
    #[test]
    fn with_no_second_connection_there_is_no_background_query() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0);
        let mut i = HerdrIntegration::new(running(&db, &t.0));
        assert!(i.background_prioritizer().is_none());
        assert!(i.prioritizer().is_some());
    }

    #[test]
    fn a_session_that_stopped_running_since_it_was_marked_still_resumes() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0);
        let sessions = db.sessions().unwrap();
        let mut i = HerdrIntegration::new(running(&db, &t.0));
        let mut s = BrowserState::default();
        s.set_priorities(i.prioritize(&sessions), &db);
        search(&mut s, &db);
        assert_eq!(s.prioritized, 1);
        enter(&mut s, &db, &mut i);
        assert!(i.host().effects.contains(&"agent focus".to_string()));
        assert!(i.host().session.is_none(), "a running agent is focused");
        // The agent exits after the marking: still shown as running, but Enter
        // asks Herdr again and resumes instead of focusing a pane that is gone.
        i.host_mut().agents.clear();
        i.host_mut().effects.clear();
        assert_eq!(s.prioritized, 1);
        enter(&mut s, &db, &mut i);
        assert_eq!(i.host().effects, ["list", "focus", "resume"]);
        assert_eq!(
            i.host().session.as_ref().map(|s| &s.id),
            Some(&sessions[0].id)
        );
        assert!(s.error.is_none());
        assert!(s.notice.as_deref().is_some_and(|n| n.contains("Resumed")));
    }

    #[test]
    fn enter_on_a_conversation_written_since_the_scan_asks_for_one_first() {
        let t = Temp::new();
        let (db, source) = fixture(&t, &t.0);
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(running(&db, &t.0));
        search(&mut s, &db);
        // A running agent appends to its transcript after the index read it.
        let mut grown = fs::read_to_string(&source).unwrap();
        grown.push_str("{\"type\":\"user\",\"message\":{\"content\":\"one more turn\"}}\n");
        fs::write(&source, grown).unwrap();
        enter(&mut s, &db, &mut i);
        assert!(s.reindex_wanted);
        assert!(s.error.is_none());
        assert!(s
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("press Enter")));
        assert!(
            i.host().effects.is_empty(),
            "no host effect before the scan"
        );
        // After the scan, Enter acts.
        let adapters: Vec<Box<dyn AgentAdapter>> =
            vec![Box::new(ClaudeAdapter::with_root(t.0.join("histories")))];
        let mut writer = SqliteStore::open(t.0.join("private/index.sqlite")).unwrap();
        index_all(&mut writer, &adapters).unwrap();
        s.refresh_in_place(&db);
        enter(&mut s, &db, &mut i);
        assert!(s.error.is_none());
        assert!(i.host().effects.contains(&"agent focus".to_string()));
    }

    #[test]
    fn only_a_plugin_pane_leaves_the_title_to_herdr() {
        let manual = HerdrIntegration::new(Host::default());
        assert!(
            !manual.host_draws_title(),
            "an ordinary pane has no Herdr title"
        );
        let plugin = HerdrIntegration::new(Host::default()).with_host_title(true);
        assert!(plugin.host_draws_title());
        assert!(
            manual.host().effects.is_empty(),
            "asking needs no host call"
        );
    }

    #[test]
    fn search_preview_resume_uses_original_source_and_preserves_query() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0);
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        s.handle(Key::Down, &db).unwrap();
        s.handle(Key::Space, &db).unwrap();
        assert_eq!(s.mode, Mode::Preview);
        assert!(s.preview.contains("User: portfolio"));
        s.handle(Key::Esc, &db).unwrap();
        enter(&mut s, &db, &mut i);
        // Resuming leaves the browser open so one search can resume more than
        // one session; the notice is what the user sees on returning to it.
        assert!(!s.closed);
        assert!(s.notice.as_deref().is_some_and(|n| n.contains("Resumed")));
        assert_eq!(s.query, "portfolio visibility");
    }
    #[test]
    fn replacement_blocks_resume_before_any_host_effect() {
        let t = Temp::new();
        let (db, source) = fixture(&t, &t.0);
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        fs::write(source, "replacement\n").unwrap();
        // Not an error: the index is behind the file, so a scan is asked for
        // and nothing reaches the host until it has caught up.
        assert!(i.handle(Key::Enter, &mut s, &db).unwrap());
        assert!(s.reindex_wanted);
        assert!(!s.closed);
        assert!(i.host().effects.is_empty());
        assert_ne!(s.mode, Mode::Action);
    }
    #[test]
    fn missing_workspace_view_and_cancel_have_no_host_effects() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0.join("missing"));
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        enter(&mut s, &db, &mut i);
        assert_eq!(s.mode, Mode::Action);
        i.handle(Key::Char('v'), &mut s, &db).unwrap();
        assert_eq!(s.mode, Mode::Preview);
        s.handle(Key::Esc, &db).unwrap();
        i.handle(Key::Char('c'), &mut s, &db).unwrap();
        assert_eq!(s.mode, Mode::Results);
        assert!(i.host().effects.is_empty());
    }
    #[test]
    fn declining_confirmation_never_creates_a_target() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0.join("missing"));
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        enter(&mut s, &db, &mut i);
        i.confirmation_text = Some("confirm".into());
        i.handle(Key::Char('n'), &mut s, &db).unwrap();
        assert_eq!(s.mode, Mode::Action);
        assert!(!t.0.join("missing").exists());
    }
    #[test]
    fn confirmation_ignores_recovery_keys_until_decided() {
        let t = Temp::new();
        let (db, _) = fixture(&t, &t.0.join("missing"));
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        enter(&mut s, &db, &mut i);
        i.confirmation_text = Some("confirm".into());
        i.handle(Key::Char('r'), &mut s, &db).unwrap();
        i.handle(Key::Char('v'), &mut s, &db).unwrap();
        assert_eq!(s.mode, Mode::Action);
        assert!(i.host().effects.is_empty());
    }
    fn linked(t: &Temp) -> (PathBuf, PathBuf) {
        let root = t.0.join("repo");
        fs::create_dir(&root).unwrap();
        // Fixtures use the same isolation as production: a suite run from a
        // Git hook inherits GIT_DIR, which overrides `-C` and would point these
        // commands at the surrounding repository.
        let git = |a: &[&str]| {
            assert!(git_command(&root).args(a).status().unwrap().success());
        };
        git(&["init", "--quiet"]);
        fs::write(root.join("tracked"), "preserved").unwrap();
        git(&["add", "tracked"]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
            "--quiet",
        ]);
        let target = t.0.join("linked");
        assert!(git_command(&root)
            .args([
                "worktree",
                "add",
                "--detach",
                target.to_str().unwrap(),
                "HEAD"
            ])
            .status()
            .unwrap()
            .success());
        (root, target)
    }
    #[test]
    fn missing_workspace_can_resume_in_recorded_existing_repository() {
        let t = Temp::new();
        let (root, target) = linked(&t);
        let (db, _) = fixture(&t, &target);
        fs::remove_dir_all(&target).unwrap();
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        enter(&mut s, &db, &mut i);
        i.handle(Key::Char('r'), &mut s, &db).unwrap();
        assert!(!s.closed);
        assert_eq!(
            s.mode,
            Mode::Results,
            "recovery returns to the results list"
        );
        assert!(s.notice.as_deref().is_some_and(|n| n.contains("Resumed")));
        assert_eq!(i.host().effects, ["list", "open", "resume"]);
        assert_eq!(i.host().session.clone().unwrap().cwd, Some(root));
    }
    #[test]
    fn deleted_registered_worktree_requires_yes_then_resumes_without_changing_main() {
        let t = Temp::new();
        let (root, target) = linked(&t);
        let before = String::from_utf8(
            git_command(&root)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let (db, _) = fixture(&t, &target);
        fs::remove_dir_all(&target).unwrap();
        let mut s = BrowserState::default();
        let mut i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        enter(&mut s, &db, &mut i);
        assert!(i
            .recovery
            .contains(&restore::RecoveryChoice::RecreateWorktree));
        i.handle(Key::Char('w'), &mut s, &db).unwrap();
        assert!(i.confirmation_text.is_some());
        assert!(i
            .confirmation_text
            .as_ref()
            .unwrap()
            .contains(target.to_str().unwrap()));
        assert!(!target.exists());
        i.handle(Key::Char('n'), &mut s, &db).unwrap();
        assert!(!target.exists());
        assert!(i.host().effects.is_empty());
        i.handle(Key::Char('w'), &mut s, &db).unwrap();
        i.handle(Key::Char('y'), &mut s, &db).unwrap();
        assert!(!s.closed);
        assert!(s.notice.as_deref().is_some_and(|n| n.contains("Resumed")));
        assert_eq!(i.host().effects, ["list", "open", "resume"]);
        assert_eq!(
            fs::read_to_string(target.join("tracked")).unwrap(),
            "preserved"
        );
        let after = String::from_utf8(
            git_command(&root)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(before, after);
        assert_eq!(
            fs::read_to_string(root.join("tracked")).unwrap(),
            "preserved"
        );
        let recreated = git_command(&target)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(recreated.status.success());
        assert_eq!(String::from_utf8(recreated.stdout).unwrap(), before);
    }
    #[test]
    fn locked_registration_existing_target_and_missing_commit_are_not_mutated() {
        let t = Temp::new();
        let (root, target) = linked(&t);
        let (db, _) = fixture(&t, &target);
        let mut s = BrowserState::default();
        let i = HerdrIntegration::new(Host::default());
        search(&mut s, &db);
        let session = i.session(&s, &db).unwrap();
        let plan = restore::plan_recreate(&session).unwrap();
        assert!(restore::execute_recreate(&plan, restore::Confirmation::confirmed()).is_err());
        assert_eq!(
            fs::read_to_string(target.join("tracked")).unwrap(),
            "preserved"
        );
        assert!(git_command(&root)
            .args(["worktree", "lock", target.to_str().unwrap()])
            .status()
            .unwrap()
            .success());
        fs::remove_dir_all(&target).unwrap();
        assert!(
            restore::execute_recreate(&plan, restore::Confirmation::confirmed())
                .unwrap_err()
                .to_string()
                .contains("locked")
        );
        assert!(!target.exists());
        assert!(git_command(&root)
            .args(["worktree", "unlock", target.to_str().unwrap()])
            .status()
            .unwrap()
            .success());
        let mut invalid = session.clone();
        invalid.commit = Some("f".repeat(40));
        assert!(restore::execute_recreate(
            &restore::plan_recreate(&invalid).unwrap(),
            restore::Confirmation::confirmed()
        )
        .is_err());
        assert!(!target.exists());
        std::os::unix::fs::symlink(&root, &target).unwrap();
        assert!(restore::execute_recreate(&plan, restore::Confirmation::confirmed()).is_err());
        assert_eq!(
            fs::read_to_string(root.join("tracked")).unwrap(),
            "preserved"
        );
    }
}
