//! The project a resumed conversation belongs to. Rex is laid out with one
//! session per project and one tab per task, so a resume opens as a tab of
//! the project's session: the one already working in any checkout of the
//! conversation's repository, or the one named after it.
use agent_history_core::{git_command, Session};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Project {
    /// The Rex session label the project goes by: its repository's directory
    /// name, or the conversation directory's name outside a repository.
    pub name: String,
    /// The directories that belong to the project: the repository's main
    /// checkout and every worktree, or the conversation's directory alone.
    pub roots: Vec<PathBuf>,
}

impl Project {
    /// `worktrees` lists every checkout of the repository rooted at its
    /// argument; [`checkouts`] does that with Git.
    pub fn for_session<W>(session: &Session, cwd: &Path, worktrees: W) -> Self
    where
        W: FnOnce(&Path) -> Vec<PathBuf>,
    {
        let repository = session.repository_root.as_deref();
        let mut roots: Vec<PathBuf> = repository.map(worktrees).unwrap_or_default();
        let known = [repository, session.worktree.as_deref(), Some(cwd)];
        roots.extend(known.into_iter().flatten().map(Path::to_path_buf));
        let mut unique: Vec<PathBuf> = Vec::new();
        for root in roots.iter().map(|root| canonical(root)) {
            if !unique.contains(&root) {
                unique.push(root);
            }
        }
        Self {
            name: label(repository.unwrap_or(cwd)),
            roots: unique,
        }
    }

    /// Whether `dir` is one of the project's directories or inside one.
    pub fn contains(&self, dir: &Path) -> bool {
        let dir = canonical(dir);
        self.roots.iter().any(|root| dir.starts_with(root))
    }
}

/// A path with symlinks resolved, so `/tmp` and `/private/tmp` agree; the
/// path as given when it cannot be resolved.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Every checkout of the repository at `root`, main checkout first. A
/// repository Git cannot read has none beyond what the session recorded.
pub fn checkouts(root: &Path) -> Vec<PathBuf> {
    let Ok(output) = git_command(root)
        .args(["worktree", "list", "--porcelain", "-z"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_worktree_list(&output.stdout)
}

/// The `worktree <path>` records of `git worktree list --porcelain -z`.
fn parse_worktree_list(stdout: &[u8]) -> Vec<PathBuf> {
    stdout
        .split(|byte| *byte == 0)
        .filter_map(|record| record.strip_prefix(b"worktree "))
        .map(|path| PathBuf::from(String::from_utf8_lossy(path).into_owned()))
        .collect()
}

/// A Rex label for a directory: its name, without control characters, and
/// without leading dashes, which `rex` would read as an option.
pub fn label(dir: &Path) -> String {
    let name: String = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let name = name.trim_start_matches('-');
    if name.is_empty() {
        "agent".into()
    } else {
        name.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_history_core::{test_support::TempDir, Agent, SessionId, SourceRef};

    fn session(cwd: &str, root: Option<&str>, worktree: Option<&str>) -> Session {
        Session {
            id: SessionId::new(Agent::Claude, "00000000-0000-4000-8000-000000000001"),
            source: SourceRef::new("/h/s.jsonl", 1, 1, 0..1).unwrap(),
            cwd: Some(cwd.into()),
            repository: Some("owner/web".into()),
            repository_root: root.map(PathBuf::from),
            worktree: worktree.map(PathBuf::from),
            branch: None,
            commit: None,
            started_at: None,
            ended_at: None,
            git_observed_at: None,
        }
    }

    #[test]
    fn a_repository_project_is_named_for_its_root_and_holds_every_checkout() {
        let s = session("/w/web-fix/app", Some("/w/web"), Some("/w/web-fix"));
        let project = Project::for_session(&s, Path::new("/w/web-fix/app"), |root| {
            assert_eq!(root, Path::new("/w/web"));
            vec!["/w/web".into(), "/t/web/other".into()]
        });
        assert_eq!(project.name, "web");
        for inside in ["/w/web", "/w/web/src", "/t/web/other/x", "/w/web-fix"] {
            assert!(project.contains(Path::new(inside)), "{inside}");
        }
        for outside in ["/w", "/w/webapp", "/t/web"] {
            assert!(!project.contains(Path::new(outside)), "{outside}");
        }
    }

    #[test]
    fn a_directory_outside_a_repository_is_its_own_project() {
        let s = session("/w/notes", None, None);
        let project = Project::for_session(&s, Path::new("/w/notes"), |_| {
            panic!("no repository to list")
        });
        assert_eq!(project.name, "notes");
        assert_eq!(project.roots, [PathBuf::from("/w/notes")]);
    }

    #[test]
    fn labels_are_the_directory_name_without_control_characters_or_leading_dashes() {
        assert_eq!(label(Path::new("/w/my repo")), "my repo");
        assert_eq!(label(Path::new("/w/a\u{1b}[31mb")), "a[31mb");
        assert_eq!(label(Path::new("/w/--help")), "help");
        assert_eq!(label(Path::new("/w/--")), "agent");
        assert_eq!(label(Path::new("/")), "agent");
    }

    #[test]
    fn checkouts_lists_the_main_checkout_and_linked_worktrees() {
        let temp = TempDir::new("rex-checkouts").unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let linked = root.join("linked; [x]");
        std::fs::create_dir(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let status = agent_history_core::test_support::git_command(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        assert_eq!(checkouts(&repo), [repo.clone(), linked]);
        assert!(checkouts(&root.join("absent")).is_empty());
    }
}
