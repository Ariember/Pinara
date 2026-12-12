pub mod ai_commit;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pinara_core::{
    GitBlameLine, GitCommitDetail, GitCommitFileChange, GitCommitInfo, GitCommitSide, GitGraphRow,
    GitLogBranchScope, GitLogQuery, GitOperationKind, GitRepoSnapshot, GitSelectionHistoryEntry,
    OutputStream, PinaraError, TaskId, build_commit_graph, parse_git_blame_porcelain,
    parse_git_branches, parse_git_commit_files, parse_git_log_records, parse_git_numstat_z,
    parse_git_remotes, parse_git_selection_history, parse_git_stash_list,
    parse_git_status_porcelain_v2_z, parse_git_tags, parse_git_worktree_list_porcelain,
    strip_windows_verbatim_prefix,
};
use tokio::process::Command;

#[cfg(windows)]
use crate::platform::windows::{CHILD_CREATION_FLAGS, WindowsJobGroup, resume_process_threads};
use crate::process::{CancelToken, drain_pipe};

const DEFAULT_GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(12);
const DEFAULT_GIT_REMOTE_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_GIT_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

const ENRICHED_LOG_FORMAT: &str =
    "--format=%h%x1f%H%x1f%P%x1f%an%x1f%ae%x1f%ar%x1f%ad%x1f%at%x1f%s%x1f%D%x1e";

#[derive(Debug)]
struct GitCmdOutput {
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

impl GitCmdOutput {
    fn checked_stdout(&self) -> Result<&[u8], PinaraError> {
        if self.exit_code != Some(0) {
            return Err(PinaraError::GitFailed(git_err_detail(self)));
        }
        self.complete_stdout()
    }

    fn complete_stdout(&self) -> Result<&[u8], PinaraError> {
        if self.stdout_truncated {
            return Err(PinaraError::GitFailed(pinara_core::tr!(
                "engine.git.stdout_truncated",
                max = MAX_GIT_OUTPUT_BYTES
            )));
        }
        Ok(&self.stdout)
    }
}

/// Options for committing changes (supports both Changelist and Staging Area modes).
#[derive(Debug, Clone)]
pub struct GitCommitOptions {
    pub message: String,
    pub amend: bool,
    pub sign_off: bool,
    pub no_verify: bool,
    /// In Changelist mode: `Some(paths)` commits only these paths.
    /// In Staging mode: `None` commits the index (optionally staging all if index is empty).
    pub selected_paths: Option<Vec<String>>,
    pub stage_all_if_none_staged: bool,
}

/// Reset mode for `git reset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitResetMode {
    Soft,
    Mixed,
    Hard,
}

impl GitResetMode {
    pub const fn flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Soft => pinara_core::tr!("engine.git.reset_soft"),
            Self::Mixed => pinara_core::tr!("engine.git.reset_mixed"),
            Self::Hard => pinara_core::tr!("engine.git.reset_hard"),
        }
    }
}

/// Pull strategy for remote pulls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitPullMode {
    FfOnly,
    Rebase,
    Merge,
}

/// Result returned by `git_load_log`.
#[derive(Debug, Clone)]
pub struct GitLogPage {
    pub commits: Vec<GitCommitInfo>,
    pub graph: Vec<GitGraphRow>,
    pub has_more: bool,
}

/// Discovers the local `git` executable (explicit override > PATH > common Windows install dirs).
pub fn resolve_git_executable(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(explicit) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(strip_windows_verbatim_prefix(&p));
        }
        return None;
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        #[cfg(windows)]
        let names = ["git.exe", "git.cmd"];
        #[cfg(not(windows))]
        let names = ["git"];
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(strip_windows_verbatim_prefix(&candidate));
                }
            }
        }
    }

    #[cfg(windows)]
    {
        for candidate in [
            r"C:\Program Files\Git\cmd\git.exe",
            r"C:\Program Files\Git\bin\git.exe",
            r"C:\Program Files (x86)\Git\cmd\git.exe",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

async fn run_git_raw(
    git_exe: &Path,
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<GitCmdOutput, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.git.cancelled").to_string(),
        ));
    }

    let mut cmd = Command::new(git_exe);
    crate::network::proxy().configure_git(&mut cmd);
    cmd.arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(CHILD_CREATION_FLAGS);
    }

    let mut child = cmd.spawn().map_err(|err| PinaraError::FileIo {
        path: git_exe.to_path_buf(),
        source: err,
    })?;

    #[cfg(windows)]
    let job = {
        let job = WindowsJobGroup::create().map_err(|err| PinaraError::FileIo {
            path: git_exe.to_path_buf(),
            source: err,
        })?;
        if let Some(raw) = child.raw_handle() {
            job.assign_process(raw).map_err(|err| PinaraError::FileIo {
                path: git_exe.to_path_buf(),
                source: err,
            })?;
        }
        if let Some(pid) = child.id() {
            resume_process_threads(pid).map_err(|err| PinaraError::FileIo {
                path: git_exe.to_path_buf(),
                source: err,
            })?;
        }
        job
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut stdout_task = tokio::spawn(drain_pipe(
        stdout,
        TaskId(0),
        OutputStream::Stdout,
        MAX_GIT_OUTPUT_BYTES,
        None,
    ));
    let mut stderr_task = tokio::spawn(drain_pipe(
        stderr,
        TaskId(0),
        OutputStream::Stderr,
        256 * 1024,
        None,
    ));

    let status_res = tokio::select! {
        res = child.wait() => Ok(res),
        _ = cancel.cancelled() => {
            #[cfg(windows)]
            let _ = job.terminate();
            let _ = child.kill().await;
            Err(PinaraError::Cancelled(pinara_core::tr!("engine.git.cancelled").to_string()))
        }
        _ = tokio::time::sleep(timeout) => {
            #[cfg(windows)]
            let _ = job.terminate();
            let _ = child.kill().await;
            Err(PinaraError::GitFailed(pinara_core::tr!(
                "engine.git.command_timeout",
                secs = timeout.as_secs()
            )))
        }
    };

    #[cfg(windows)]
    drop(job);

    let drain_grace = Duration::from_secs(2);
    let (out, stdout_truncated) = match tokio::time::timeout(drain_grace, &mut stdout_task).await {
        Ok(Ok(data)) => data,
        _ => {
            stdout_task.abort();
            (Vec::new(), true)
        }
    };
    let (err, stderr_truncated) = match tokio::time::timeout(drain_grace, &mut stderr_task).await {
        Ok(Ok(data)) => data,
        _ => {
            stderr_task.abort();
            (Vec::new(), true)
        }
    };

    let status = match status_res {
        Ok(Ok(s)) => s,
        Ok(Err(err)) => {
            return Err(PinaraError::FileIo {
                path: git_exe.to_path_buf(),
                source: err,
            });
        }
        Err(err) => return Err(err),
    };

    Ok(GitCmdOutput {
        exit_code: status.code(),
        stdout: out,
        stderr: err,
        stdout_truncated,
        stderr_truncated,
    })
}

fn require_git(configured: Option<&str>) -> Result<PathBuf, PinaraError> {
    resolve_git_executable(configured).ok_or_else(|| {
        PinaraError::GitFailed(pinara_core::tr!("engine.git.git_not_found").to_string())
    })
}

async fn git_head_is_unborn(
    git_exe: &Path,
    repo_root: &Path,
    cancel: &CancelToken,
) -> Result<bool, PinaraError> {
    let head = run_git_raw(
        git_exe,
        repo_root,
        &["symbolic-ref", "--quiet", "HEAD"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        cancel,
    )
    .await?;
    if head.exit_code == Some(1) {
        return Ok(false);
    }
    let reference = String::from_utf8_lossy(head.checked_stdout()?);
    let out = run_git_raw(
        git_exe,
        repo_root,
        &["show-ref", "--verify", "--quiet", reference.trim()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        cancel,
    )
    .await?;
    match out.exit_code {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(PinaraError::GitFailed(git_err_detail(&out))),
    }
}

fn git_err_detail(out: &GitCmdOutput) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let mut detail = if !stderr.is_empty() {
        stderr.lines().take(5).collect::<Vec<_>>().join(" | ")
    } else if !stdout.is_empty() {
        stdout.lines().take(5).collect::<Vec<_>>().join(" | ")
    } else {
        pinara_core::tr!(
            "engine.git.exit_code",
            code = format!("{:?}", out.exit_code)
        )
    };
    if out.stdout_truncated || out.stderr_truncated {
        detail.push_str(pinara_core::tr!("engine.git.output_truncated_suffix"));
    }
    detail
}

// Git may echo credentials separately from the original URL (e.g. a username).
fn remote_error_detail(out: &GitCmdOutput, url: &str) -> String {
    if url.contains(['@', '?', '#']) {
        return pinara_core::tr!(
            "engine.git.exit_code",
            code = format!("{:?}", out.exit_code)
        );
    }
    git_err_detail(out).replace(url, "[remote]")
}

fn remote_operation_error_detail(out: &GitCmdOutput) -> String {
    pinara_core::tr!(
        "engine.git.exit_code",
        code = format!("{:?}", out.exit_code)
    )
}

async fn include_rename_sources(
    git: &Path,
    repo: &Path,
    paths: &mut Vec<String>,
    cancel: &CancelToken,
) -> Result<(), PinaraError> {
    let out = run_git_raw(
        git,
        repo,
        &["status", "--porcelain=v2", "-z", "--untracked-files=no"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        cancel,
    )
    .await?;
    let mut selected: HashSet<String> = paths.iter().cloned().collect();
    for entry in parse_git_status_porcelain_v2_z(out.checked_stdout()?).entries {
        if selected.contains(&entry.rel_path)
            && (entry.index_status == Some(pinara_core::GitChangeKind::Renamed)
                || entry.worktree_status == Some(pinara_core::GitChangeKind::Renamed))
            && let Some(old) = entry.orig_path
            && !selected.contains(&old)
        {
            // A newly created file at the source belongs to a separate change.
            match tokio::fs::symlink_metadata(repo.join(&old)).await {
                Ok(_) => {
                    return Err(PinaraError::GitFailed(pinara_core::tr!(
                        "engine.git.rename_source_occupied",
                        path = old
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(PinaraError::FileIo {
                        path: repo.join(&old),
                        source,
                    });
                }
            }
            selected.insert(old.clone());
            paths.push(old);
        }
    }
    Ok(())
}

fn detect_git_operation(git_dir: &Path) -> Option<GitOperationKind> {
    let rebase_merge = git_dir.join("rebase-merge");
    if rebase_merge.is_dir() {
        let current = std::fs::read_to_string(rebase_merge.join("msgnum"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let total = std::fs::read_to_string(rebase_merge.join("end"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        return Some(GitOperationKind::Rebase { current, total });
    }
    let rebase_apply = git_dir.join("rebase-apply");
    if rebase_apply.is_dir() {
        let current = std::fs::read_to_string(rebase_apply.join("next"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let total = std::fs::read_to_string(rebase_apply.join("last"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        return Some(GitOperationKind::Rebase { current, total });
    }
    if git_dir.join("MERGE_HEAD").is_file() {
        return Some(GitOperationKind::Merge);
    }
    if git_dir.join("CHERRY_PICK_HEAD").is_file() {
        return Some(GitOperationKind::CherryPick);
    }
    if git_dir.join("REVERT_HEAD").is_file() {
        return Some(GitOperationKind::Revert);
    }
    None
}

/// Loads a snapshot only when `workspace_root` is itself a Git worktree root. Includes status, line stats,
/// branches, tags, remotes, stashes, worktrees, active operations, and recent commits concurrently.
pub async fn refresh_repo_snapshot(
    workspace_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<Option<GitRepoSnapshot>, PinaraError> {
    if !workspace_root.join(".git").exists() {
        return Ok(None);
    }
    let git_exe = require_git(configured_git.as_deref())?;

    let top = run_git_raw(
        &git_exe,
        &workspace_root,
        &["rev-parse", "--show-prefix", "--show-toplevel", "--git-dir"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if top.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(git_err_detail(&top)));
    }

    let top_text = String::from_utf8_lossy(top.complete_stdout()?);
    let mut lines = top_text.lines();
    // Git may skip an incomplete local .git directory and discover a repository above it.
    if lines.next() != Some("") {
        return Ok(None);
    }
    let repo_root_raw = lines.next().unwrap_or_default().trim().to_string();
    let git_dir_raw = lines.next().unwrap_or(".git").trim().to_string();
    if repo_root_raw.is_empty() {
        return Ok(None);
    }
    let repo_root = strip_windows_verbatim_prefix(Path::new(&repo_root_raw));
    let git_dir = {
        let p = PathBuf::from(&git_dir_raw);
        if p.is_absolute() {
            strip_windows_verbatim_prefix(&p)
        } else {
            repo_root.join(p)
        }
    };
    let operation = detect_git_operation(&git_dir);

    let (
        status_res,
        unstaged_numstat_res,
        staged_numstat_res,
        whole_numstat_res,
        worktree_res,
        branch_res,
        tag_res,
        remote_res,
        stash_res,
        log_res,
    ) = tokio::join!(
        run_git_raw(
            &git_exe,
            &repo_root,
            &["status", "--porcelain=v2", "--branch", "-z", "-uall"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &["diff", "--numstat", "-z"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &["diff", "--cached", "--numstat", "-z"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &["diff", "HEAD", "--numstat", "-z"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &["worktree", "list", "--porcelain"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &[
                "for-each-ref",
                "--sort=-committerdate",
                "--format=%(HEAD)\t%(refname:short)\t%(refname)\t%(upstream:short)\t%(upstream:track)\t%(committerdate:relative)\t%(contents:subject)",
                "refs/heads",
                "refs/remotes",
            ],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &[
                "for-each-ref",
                "--sort=-creatordate",
                "--format=%(refname:short)\t%(objectname:short)\t%(creatordate:relative)",
                "refs/tags",
            ],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &["remote", "-v"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &["stash", "list", "--format=%H%x1f%gs%x1f%ar%x1f%at%x1e"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &[
                "log",
                "-n",
                "40",
                "--date-order",
                "--date=format:%Y-%m-%d %H:%M",
                ENRICHED_LOG_FORMAT,
            ],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
    );

    let status_out = status_res?;
    if status_out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.status_failed",
            detail = git_err_detail(&status_out)
        )));
    }
    let mut parsed_status = parse_git_status_porcelain_v2_z(status_out.complete_stdout()?);

    let unstaged_stats = parse_git_numstat_z(unstaged_numstat_res?.checked_stdout()?);
    let staged_stats = parse_git_numstat_z(staged_numstat_res?.checked_stdout()?);
    let unborn = parsed_status.head_oid.is_empty()
        && git_head_is_unborn(&git_exe, &repo_root, &cancel).await?;
    let whole_out = whole_numstat_res?;
    let whole_stats = if unborn {
        Default::default()
    } else {
        parse_git_numstat_z(whole_out.checked_stdout()?)
    };

    for entry in &mut parsed_status.entries {
        if cancel.is_cancelled() {
            return Err(PinaraError::Cancelled(
                pinara_core::tr!("engine.git.cancelled").to_string(),
            ));
        }
        entry.unstaged_stat = unstaged_stats.get(&entry.rel_path).copied();
        entry.staged_stat = staged_stats.get(&entry.rel_path).copied();
        entry.whole_stat = whole_stats.get(&entry.rel_path).copied();
    }

    let worktree_out = worktree_res?;
    let worktrees = parse_git_worktree_list_porcelain(
        &String::from_utf8_lossy(worktree_out.checked_stdout()?),
        &repo_root,
    );
    let branch_out = branch_res?;
    let branches = parse_git_branches(&String::from_utf8_lossy(branch_out.checked_stdout()?));
    let tag_out = tag_res?;
    let tags = parse_git_tags(&String::from_utf8_lossy(tag_out.checked_stdout()?));
    let remote_out = remote_res?;
    let remotes = parse_git_remotes(&String::from_utf8_lossy(remote_out.checked_stdout()?));
    let stash_out = stash_res?;
    let stashes = parse_git_stash_list(&String::from_utf8_lossy(stash_out.checked_stdout()?));
    let log_out = log_res?;
    let mut recent_commits = if unborn {
        Vec::new()
    } else {
        parse_git_log_records(&String::from_utf8_lossy(log_out.checked_stdout()?))
    };

    // Mark outgoing commits when upstream exists and ahead > 0.
    if parsed_status.ahead > 0
        && let Some(ref upstream) = parsed_status.upstream
    {
        let range = format!("{upstream}..HEAD");
        let out = run_git_raw(
            &git_exe,
            &repo_root,
            &["rev-list", range.as_str()],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await?;
        let outgoing: HashSet<String> = String::from_utf8_lossy(out.checked_stdout()?)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        for c in &mut recent_commits {
            if outgoing.contains(&c.full_hash) {
                c.side = GitCommitSide::Outgoing;
            }
        }
    }

    let head_is_unpushed = !parsed_status.head_oid.is_empty()
        && (parsed_status.ahead > 0 || parsed_status.upstream.is_none());
    let recent_graph = build_commit_graph(&recent_commits);

    Ok(Some(GitRepoSnapshot {
        repo_root,
        head_branch: parsed_status.head_branch,
        head_oid: parsed_status.head_oid,
        detached: parsed_status.detached,
        upstream: parsed_status.upstream,
        ahead: parsed_status.ahead,
        behind: parsed_status.behind,
        remotes,
        operation,
        entries: parsed_status.entries,
        worktrees,
        branches,
        tags,
        stashes,
        recent_commits,
        recent_graph,
        head_is_unpushed,
    }))
}

pub async fn git_init_repo(
    dir: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &dir,
        &["init"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.init_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.init_done").to_string())
}

pub async fn git_clone_repo(
    url: String,
    target_dir: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<PathBuf, PinaraError> {
    let url_trimmed = url.trim();
    if url_trimmed.is_empty() {
        return Err(PinaraError::GitFailed(
            pinara_core::tr!("engine.git.clone_url_empty").to_string(),
        ));
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let parent = target_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let target_str = target_dir.to_string_lossy().into_owned();
    let out = run_git_raw(
        &git_exe,
        &parent,
        &["clone", url_trimmed, target_str.as_str()],
        Duration::from_secs(120),
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.clone_failed",
            detail = remote_error_detail(&out, url_trimmed)
        )));
    }
    Ok(target_dir)
}

pub async fn git_stage_paths(
    repo_root: PathBuf,
    rel_paths: Vec<String>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    if rel_paths.is_empty() {
        return Ok(());
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let mut args = vec!["--literal-pathspecs", "add", "--"];
    let path_refs: Vec<&str> = rel_paths.iter().map(String::as_str).collect();
    args.extend(path_refs);
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stage_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(())
}

pub async fn git_stage_all(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["add", "-A"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stage_all_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(())
}

pub async fn git_unstage_paths(
    repo_root: PathBuf,
    rel_paths: Vec<String>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    if rel_paths.is_empty() {
        return Ok(());
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let mut args = vec!["--literal-pathspecs", "restore", "--staged", "--"];
    let path_refs: Vec<&str> = rel_paths.iter().map(String::as_str).collect();
    args.extend(path_refs.iter().copied());
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code == Some(0) {
        return Ok(());
    }
    if !git_head_is_unborn(&git_exe, &repo_root, &cancel).await? {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.unstage_failed",
            detail = git_err_detail(&out)
        )));
    }
    let mut fallback = vec!["--literal-pathspecs", "rm", "--cached", "-q", "--"];
    fallback.extend(path_refs);
    let out2 = run_git_raw(
        &git_exe,
        &repo_root,
        &fallback,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out2.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.unstage_failed",
            detail = git_err_detail(&out2)
        )));
    }
    Ok(())
}

pub async fn git_unstage_all(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["reset", "HEAD"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        // Initial commit fallback when HEAD does not exist
        if !git_head_is_unborn(&git_exe, &repo_root, &cancel).await? {
            return Err(PinaraError::GitFailed(pinara_core::tr!(
                "engine.git.unstage_all_failed",
                detail = git_err_detail(&out)
            )));
        }
        let out2 = run_git_raw(
            &git_exe,
            &repo_root,
            &["rm", "-r", "--cached", "-q", "."],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await?;
        if out2.exit_code != Some(0) {
            return Err(PinaraError::GitFailed(pinara_core::tr!(
                "engine.git.unstage_all_failed",
                detail = git_err_detail(&out2)
            )));
        }
    }
    Ok(())
}

pub async fn git_discard_path(
    repo_root: PathBuf,
    rel_path: String,
    untracked: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    if untracked {
        return git_discard_paths(repo_root, vec![(rel_path, true)], configured_git, cancel)
            .await
            .map(|_| ());
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["--literal-pathspecs", "checkout", "--", rel_path.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.discard_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(())
}

/// Discards a batch of `(rel_path, is_untracked)` entries (for dir/group/multi rollback).
pub async fn git_discard_paths(
    repo_root: PathBuf,
    items: Vec<(String, bool)>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<usize, PinaraError> {
    if cancel.is_cancelled() {
        return Err(PinaraError::Cancelled(
            pinara_core::tr!("engine.git.cancelled").to_string(),
        ));
    }
    // Validate the entire selection before the first deletion. Compare raw bytes so
    // a lossy display path cannot authorize deletion of a different file.
    if items.iter().any(|(_, untracked)| *untracked) {
        let git = require_git(configured_git.as_deref())?;
        let listing = run_git_raw(
            &git,
            &repo_root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await?;
        let untracked: HashSet<_> = listing
            .checked_stdout()?
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .collect();
        for (path, expected_untracked) in &items {
            if untracked.contains(path.as_bytes()) == *expected_untracked {
                continue;
            }
            // A single already-removed file is a no-op. A stale batch must be
            // reviewed as a whole, including any paths that became untracked.
            if items.len() == 1
                && *expected_untracked
                && matches!(tokio::fs::symlink_metadata(repo_root.join(path)).await, Err(err) if err.kind() == std::io::ErrorKind::NotFound)
            {
                return Ok(0);
            }
            return Err(stale_selection());
        }
    }
    let mut tracked = Vec::new();
    let mut count = 0usize;
    for (path, untracked) in items {
        if cancel.is_cancelled() {
            return Err(PinaraError::Cancelled(
                pinara_core::tr!("engine.git.cancelled").to_string(),
            ));
        }
        if untracked {
            let target = repo_root.join(path);
            match tokio::fs::remove_file(&target).await {
                Ok(()) => count += 1,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => {
                    return Err(PinaraError::FileIo {
                        path: target,
                        source,
                    });
                }
            }
        } else {
            tracked.push(path);
        }
    }
    if !tracked.is_empty() {
        let selected_count = tracked.len();
        let git_exe = require_git(configured_git.as_deref())?;
        include_rename_sources(&git_exe, &repo_root, &mut tracked, &cancel).await?;
        let mut additions = vec![
            "--literal-pathspecs",
            "diff",
            "--cached",
            "--no-renames",
            "--diff-filter=A",
            "--name-only",
            "-z",
            "--",
        ];
        additions.extend(tracked.iter().map(String::as_str));
        let list = run_git_raw(
            &git_exe,
            &repo_root,
            &additions,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await?;
        if list.exit_code != Some(0) {
            return Err(PinaraError::GitFailed(pinara_core::tr!(
                "engine.git.rollback_failed",
                detail = git_err_detail(&list)
            )));
        }
        let added: std::collections::HashSet<&[u8]> =
            list.complete_stdout()?.split(|&b| b == 0).collect();
        let (new_paths, existing): (Vec<_>, Vec<_>) = tracked
            .iter()
            .map(String::as_str)
            .partition(|path| added.contains(path.as_bytes()));
        for (mut args, paths) in [
            (
                vec!["--literal-pathspecs", "checkout", "HEAD", "--"],
                existing,
            ),
            (vec!["--literal-pathspecs", "reset", "-q", "--"], new_paths),
        ] {
            if paths.is_empty() {
                continue;
            }
            args.extend(paths);
            let out = run_git_raw(
                &git_exe,
                &repo_root,
                &args,
                DEFAULT_GIT_LOCAL_TIMEOUT,
                &cancel,
            )
            .await?;
            if out.exit_code != Some(0) {
                return Err(PinaraError::GitFailed(pinara_core::tr!(
                    "engine.git.rollback_failed",
                    detail = git_err_detail(&out)
                )));
            }
        }
        count += selected_count;
    }
    Ok(count)
}

pub async fn git_commit(
    repo_root: PathBuf,
    message: String,
    stage_all_if_none_staged: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    git_commit_ex(
        repo_root,
        GitCommitOptions {
            message,
            amend: false,
            sign_off: false,
            no_verify: false,
            selected_paths: None,
            stage_all_if_none_staged,
        },
        configured_git,
        cancel,
    )
    .await
}

pub async fn git_commit_ex(
    repo_root: PathBuf,
    mut opts: GitCommitOptions,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let trimmed = opts.message.trim();
    if trimmed.is_empty() {
        return Err(PinaraError::GitFailed(
            pinara_core::tr!("engine.git.commit_message_empty").to_string(),
        ));
    }
    let git_exe = require_git(configured_git.as_deref())?;

    let mut args: Vec<&str> = Vec::new();
    let path_refs: Vec<&str>;

    if let Some(ref mut paths) = opts.selected_paths {
        if paths.is_empty() && !opts.amend {
            return Err(PinaraError::GitFailed(
                pinara_core::tr!("engine.git.commit_paths_empty").to_string(),
            ));
        }
        if !paths.is_empty() {
            include_rename_sources(&git_exe, &repo_root, paths, &cancel).await?;
            // Staged deletions have no index entry and must not be added again.
            let mut list_args = vec![
                "--literal-pathspecs",
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
            ];
            list_args.extend(paths.iter().map(String::as_str));
            let listed = run_git_raw(
                &git_exe,
                &repo_root,
                &list_args,
                DEFAULT_GIT_LOCAL_TIMEOUT,
                &cancel,
            )
            .await?;
            let listed = listed.checked_stdout()?;
            let indexed: HashSet<&[u8]> = listed.split(|&b| b == 0).collect();
            let stage_paths = paths
                .iter()
                .filter(|path| repo_root.join(path).exists() || indexed.contains(path.as_bytes()))
                .cloned()
                .collect();
            git_stage_paths(
                repo_root.clone(),
                stage_paths,
                configured_git.clone(),
                cancel.clone(),
            )
            .await?;
        }
        args.push("--literal-pathspecs");
        args.push("commit");
        args.push("--only");
        if opts.amend {
            args.push("--amend");
        }
        if opts.sign_off {
            args.push("-s");
        }
        if opts.no_verify {
            args.push("--no-verify");
        }
        args.push("-m");
        args.push(trimmed);
        if !paths.is_empty() {
            args.push("--");
            path_refs = paths.iter().map(String::as_str).collect();
            args.extend(path_refs.iter().copied());
        }
    } else {
        if opts.stage_all_if_none_staged && !opts.amend {
            git_stage_all(repo_root.clone(), configured_git.clone(), cancel.clone()).await?;
        }
        args.push("commit");
        if opts.amend {
            args.push("--amend");
        }
        if opts.sign_off {
            args.push("-s");
        }
        if opts.no_verify {
            args.push("--no-verify");
        }
        args.push("-m");
        args.push(trimmed);
    }

    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.commit_failed",
            detail = git_err_detail(&out)
        )));
    }
    let first_line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or(pinara_core::tr!("engine.git.commit_done"))
        .trim()
        .to_string();
    Ok(first_line)
}

/// Reads the full commit message of HEAD (used when toggling "修改上次提交" / Amend).
pub async fn git_head_commit_message(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["log", "-1", "--format=%B"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.read_head_message_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(String::from_utf8_lossy(out.complete_stdout()?)
        .trim_end()
        .to_string())
}

/// Soft-resets `HEAD~1` and returns the undone commit's full message so UI can restore it into the input.
pub async fn git_undo_last_commit(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let msg =
        git_head_commit_message(repo_root.clone(), configured_git.clone(), cancel.clone()).await?;
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["reset", "--soft", "HEAD~1"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.undo_commit_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(msg)
}

pub async fn git_checkout_branch(
    repo_root: PathBuf,
    branch: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["switch", branch.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        // Fallback for remote branch or commit checkout via `git checkout`
        let out2 = run_git_raw(
            &git_exe,
            &repo_root,
            &["checkout", branch.as_str(), "--"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await?;
        if out2.exit_code != Some(0) {
            return Err(PinaraError::GitFailed(pinara_core::tr!(
                "engine.git.checkout_failed",
                branch = branch,
                detail = git_err_detail(&out2)
            )));
        }
    }
    Ok(())
}

pub async fn git_create_branch(
    repo_root: PathBuf,
    branch: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    git_create_branch_from(repo_root, branch, None, configured_git, cancel).await
}

pub async fn git_create_branch_from(
    repo_root: PathBuf,
    branch: String,
    base: Option<String>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    let trimmed = branch.trim();
    if trimmed.is_empty() {
        return Err(PinaraError::GitFailed(
            pinara_core::tr!("engine.git.branch_name_empty").to_string(),
        ));
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let mut args = vec!["switch", "-c", trimmed];
    if let Some(ref b) = base {
        let b = b.trim();
        if !b.is_empty() {
            args.push(b);
        }
    }
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.create_branch_failed",
            branch = trimmed,
            detail = git_err_detail(&out)
        )));
    }
    Ok(())
}

pub async fn git_delete_branch(
    repo_root: PathBuf,
    branch: String,
    force: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let flag = if force { "-D" } else { "-d" };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["branch", flag, branch.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.delete_branch_failed",
            branch = branch,
            detail = git_err_detail(&out)
        )));
    }
    Ok(())
}

pub async fn git_rename_branch(
    repo_root: PathBuf,
    old_name: String,
    new_name: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(), PinaraError> {
    let new_trimmed = new_name.trim();
    if new_trimmed.is_empty() {
        return Err(PinaraError::GitFailed(
            pinara_core::tr!("engine.git.new_branch_name_empty").to_string(),
        ));
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["branch", "-m", old_name.as_str(), new_trimmed],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.rename_branch_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(())
}

pub async fn git_merge_branch(
    repo_root: PathBuf,
    branch: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["merge", branch.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.merge_failed",
            branch = branch,
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.merge_done", branch = branch))
}

pub async fn git_rebase_onto(
    repo_root: PathBuf,
    target: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["rebase", target.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.rebase_failed",
            target = target,
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.rebase_done", target = target))
}

pub async fn git_operation_continue(
    repo_root: PathBuf,
    op: GitOperationKind,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let args: &[&str] = match op {
        GitOperationKind::Merge => &["merge", "--continue"],
        GitOperationKind::Rebase { .. } => &["rebase", "--continue"],
        GitOperationKind::CherryPick => &["cherry-pick", "--continue"],
        GitOperationKind::Revert => &["revert", "--continue"],
    };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.op_continue_failed",
            op = op.short_name(),
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.op_continue_done",
        op = op.short_name()
    ))
}

pub async fn git_operation_abort(
    repo_root: PathBuf,
    op: GitOperationKind,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let args: &[&str] = match op {
        GitOperationKind::Merge => &["merge", "--abort"],
        GitOperationKind::Rebase { .. } => &["rebase", "--abort"],
        GitOperationKind::CherryPick => &["cherry-pick", "--abort"],
        GitOperationKind::Revert => &["revert", "--abort"],
    };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.op_abort_failed",
            op = op.short_name(),
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.op_abort_done",
        op = op.short_name()
    ))
}

pub async fn git_operation_skip(
    repo_root: PathBuf,
    op: GitOperationKind,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let args: &[&str] = match op {
        GitOperationKind::Rebase { .. } => &["rebase", "--skip"],
        GitOperationKind::CherryPick => &["cherry-pick", "--skip"],
        GitOperationKind::Revert => &["revert", "--skip"],
        GitOperationKind::Merge => {
            return Err(PinaraError::GitFailed(
                pinara_core::tr!("engine.git.merge_skip_unsupported").to_string(),
            ));
        }
    };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.op_skip_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.op_skip_done").to_string())
}

// ---------------------------------------------------------------------------
// Stash Operations
// ---------------------------------------------------------------------------

pub async fn git_stash_push(
    repo_root: PathBuf,
    message: Option<String>,
    paths: Option<Vec<String>>,
    include_untracked: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    let msg_owned = message
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    if let Some(ref m) = msg_owned {
        args.push("-m");
        args.push(m.as_str());
    }
    let path_refs: Vec<&str>;
    if let Some(ref ps) = paths
        && !ps.is_empty()
    {
        args.push("--");
        path_refs = ps.iter().map(String::as_str).collect();
        args.extend(path_refs.iter().copied());
    }
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stash_push_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.stash_push_done").to_string())
}

fn stale_selection() -> PinaraError {
    PinaraError::GitFailed(pinara_core::tr!("engine.git.selection_changed").to_string())
}

async fn stash_ids(
    git: &Path,
    repo: &Path,
    cancel: &CancelToken,
) -> Result<Vec<String>, PinaraError> {
    let out = run_git_raw(
        git,
        repo,
        &["stash", "list", "--format=%H"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        cancel,
    )
    .await?;
    Ok(String::from_utf8_lossy(out.checked_stdout()?)
        .lines()
        .map(str::to_owned)
        .collect())
}

async fn checked_stash_spec(
    git: &Path,
    repo: &Path,
    index: usize,
    oid: &str,
    cancel: &CancelToken,
) -> Result<String, PinaraError> {
    if stash_ids(git, repo, cancel)
        .await?
        .get(index)
        .is_none_or(|current| current != oid)
    {
        return Err(stale_selection());
    }
    Ok(format!("stash@{{{index}}}"))
}

pub async fn git_stash_apply(
    repo_root: PathBuf,
    index: usize,
    oid: String,
    pop: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let spec = checked_stash_spec(&git_exe, &repo_root, index, &oid, &cancel).await?;
    let sub = if pop { "pop" } else { "apply" };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["stash", sub, spec.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stash_apply_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(if pop {
        pinara_core::tr!("engine.git.stash_pop_done").to_string()
    } else {
        pinara_core::tr!("engine.git.stash_apply_done").to_string()
    })
}

pub async fn git_stash_drop(
    repo_root: PathBuf,
    index: usize,
    oid: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let spec = checked_stash_spec(&git_exe, &repo_root, index, &oid, &cancel).await?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["stash", "drop", spec.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stash_drop_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.stash_drop_done").to_string())
}

pub async fn git_stash_clear(
    repo_root: PathBuf,
    expected: Vec<String>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    if stash_ids(&git_exe, &repo_root, &cancel).await? != expected {
        return Err(stale_selection());
    }
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["stash", "clear"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stash_clear_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.stash_clear_done").to_string())
}

pub async fn git_stash_show_files(
    repo_root: PathBuf,
    index: usize,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<Vec<GitCommitFileChange>, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let spec = format!("stash@{{{index}}}");
    let ns_args = [
        "stash",
        "show",
        "--include-untracked",
        "--name-status",
        "-z",
        spec.as_str(),
    ];
    let num_args = [
        "stash",
        "show",
        "--include-untracked",
        "--numstat",
        "-z",
        spec.as_str(),
    ];
    let (ns, num) = tokio::join!(
        run_git_raw(
            &git_exe,
            &repo_root,
            &ns_args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &num_args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
    );
    let ns_out = ns?;
    if ns_out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.stash_files_failed",
            detail = git_err_detail(&ns_out)
        )));
    }
    let num_bytes = num
        .ok()
        .filter(|o| o.exit_code == Some(0))
        .and_then(|o| o.complete_stdout().ok().map(|b| b.to_vec()))
        .unwrap_or_default();
    Ok(parse_git_commit_files(
        ns_out.complete_stdout()?,
        &num_bytes,
    ))
}

// ---------------------------------------------------------------------------
// Tags, Worktrees, Remotes & Ignore
// ---------------------------------------------------------------------------

pub async fn git_create_tag(
    repo_root: PathBuf,
    tag: String,
    target_oid: Option<String>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let tag_t = tag.trim();
    if tag_t.is_empty() {
        return Err(PinaraError::GitFailed(
            pinara_core::tr!("engine.git.tag_name_empty").to_string(),
        ));
    }
    let git_exe = require_git(configured_git.as_deref())?;
    let mut args = vec!["tag", tag_t];
    if let Some(ref oid) = target_oid {
        let oid = oid.trim();
        if !oid.is_empty() {
            args.push(oid);
        }
    }
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.create_tag_failed",
            tag = tag_t,
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.create_tag_done", tag = tag_t))
}

pub async fn git_delete_tag(
    repo_root: PathBuf,
    tag: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["tag", "-d", tag.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.delete_tag_failed",
            tag = tag,
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.delete_tag_done", tag = tag))
}

pub async fn git_worktree_add(
    repo_root: PathBuf,
    path: PathBuf,
    branch: String,
    create_branch: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<PathBuf, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let path_str = path.to_string_lossy().into_owned();
    let args: Vec<&str> = if create_branch {
        vec!["worktree", "add", "-b", branch.as_str(), path_str.as_str()]
    } else {
        vec!["worktree", "add", path_str.as_str(), branch.as_str()]
    };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.worktree_add_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(path)
}

pub async fn git_worktree_remove(
    repo_root: PathBuf,
    path: PathBuf,
    force: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let path_str = path.to_string_lossy().into_owned();
    let args: Vec<&str> = if force {
        vec!["worktree", "remove", "--force", path_str.as_str()]
    } else {
        vec!["worktree", "remove", path_str.as_str()]
    };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.worktree_remove_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.worktree_remove_done").to_string())
}

pub async fn git_worktree_prune(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["worktree", "prune"],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.worktree_prune_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.worktree_prune_done").to_string())
}

pub async fn git_remote_add(
    repo_root: PathBuf,
    name: String,
    url: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["remote", "add", name.trim(), url.trim()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.remote_add_failed",
            detail = remote_error_detail(&out, url.trim())
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.remote_add_done",
        name = name.trim()
    ))
}

pub async fn git_remote_remove(
    repo_root: PathBuf,
    name: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["remote", "remove", name.trim()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.remote_remove_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.remote_remove_done",
        name = name.trim()
    ))
}

pub async fn git_append_ignore_pattern(
    repo_root: PathBuf,
    pattern: String,
    local_exclude: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    if pattern.is_empty() || pattern.contains(['\r', '\n', '\0']) {
        return Err(PinaraError::GitFailed(
            pinara_core::tr!("engine.git.invalid_ignore_pattern").into(),
        ));
    }
    let target = if local_exclude {
        let git = require_git(configured_git.as_deref())?;
        let out = run_git_raw(
            &git,
            &repo_root,
            &["rev-parse", "--git-path", "info/exclude"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await?;
        let path = String::from_utf8_lossy(out.checked_stdout()?);
        repo_root.join(path.trim_end_matches(['\r', '\n']))
    } else {
        repo_root.join(".gitignore")
    };
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|source| PinaraError::FileIo {
                path: parent.to_path_buf(),
                source,
            })?;
    }
    let existing = match tokio::fs::read(&target).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(source) => {
            return Err(PinaraError::FileIo {
                path: target,
                source,
            });
        }
    };
    let mut addition = Vec::new();
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        addition.push(b'\n');
    }
    addition.extend_from_slice(pattern.as_bytes());
    addition.push(b'\n');
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&target)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: target.clone(),
            source,
        })?;
    file.write_all(&addition)
        .await
        .map_err(|source| PinaraError::FileIo {
            path: target.clone(),
            source,
        })?;
    file.flush().await.map_err(|source| PinaraError::FileIo {
        path: target.clone(),
        source,
    })?;
    Ok(pinara_core::tr!(
        "engine.git.ignore_added",
        pattern = pattern,
        target = target.display()
    ))
}

/// Anchors a repository-relative path and escapes Git ignore metacharacters.
pub fn git_ignore_exact_path(path: &str) -> String {
    let mut pattern = String::from("/");
    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']' | '!' | '#' | ' ') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

// ---------------------------------------------------------------------------
// Diff, Remote Sync & History Operations
// ---------------------------------------------------------------------------

/// Reads the `HEAD` (or staged `:0:`) blob content of `rel_path` as UTF-8 text for side-by-side diff.
pub async fn git_show_file_revision(
    repo_root: PathBuf,
    rel_path: String,
    from_index: bool,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<Option<String>, PinaraError> {
    let spec = if from_index {
        format!(":{rel_path}")
    } else {
        format!("HEAD:{rel_path}")
    };
    git_show_spec(repo_root, spec, configured_git, cancel).await
}

pub async fn git_show_spec(
    repo_root: PathBuf,
    spec: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<Option<String>, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["cat-file", "blob", spec.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        if let Some((revision, path)) = spec.split_once(':')
            && !path.is_empty()
        {
            if revision == "HEAD" && git_head_is_unborn(&git_exe, &repo_root, &cancel).await? {
                return Ok(None);
            }
            let args = if revision.is_empty() {
                vec![
                    "--literal-pathspecs",
                    "ls-files",
                    "--stage",
                    "-z",
                    "--",
                    path,
                ]
            } else {
                vec![
                    "--literal-pathspecs",
                    "ls-tree",
                    "--full-tree",
                    "-z",
                    revision,
                    "--",
                    path,
                ]
            };
            let listed = run_git_raw(
                &git_exe,
                &repo_root,
                &args,
                DEFAULT_GIT_LOCAL_TIMEOUT,
                &cancel,
            )
            .await?;
            // Only a successful listing can establish that this path is absent.
            let exists = listed
                .checked_stdout()?
                .split(|&b| b == 0)
                .any(|entry| entry.splitn(2, |&b| b == b'\t').nth(1) == Some(path.as_bytes()));
            if !exists {
                return Ok(None);
            }
        }
        return Err(PinaraError::GitFailed(git_err_detail(&out)));
    }
    Ok(Some(
        String::from_utf8_lossy(out.complete_stdout()?).replace("\r\n", "\n"),
    ))
}

/// Reads `(parent_text, commit_text)` for a file in a historical commit.
pub async fn git_show_commit_file_pair(
    repo_root: PathBuf,
    commit_oid: String,
    parent_oid: Option<String>,
    rel_path: String,
    orig_path: Option<String>,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(Option<String>, Option<String>), PinaraError> {
    let old_path = orig_path.as_deref().unwrap_or(rel_path.as_str());
    let new_spec = format!("{commit_oid}:{rel_path}");
    let old_spec = parent_oid.map(|p| format!("{p}:{old_path}"));
    let new_fut = git_show_spec(
        repo_root.clone(),
        new_spec,
        configured_git.clone(),
        cancel.clone(),
    );
    let old_fut = async {
        match old_spec {
            Some(s) => git_show_spec(repo_root, s, configured_git, cancel).await,
            None => Ok(None),
        }
    };
    let (old_res, new_res) = tokio::join!(old_fut, new_fut);
    Ok((old_res?, new_res?))
}

pub async fn git_fetch(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["fetch", "--prune"],
        DEFAULT_GIT_REMOTE_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.fetch_failed",
            detail = remote_operation_error_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.fetch_done").to_string())
}

pub async fn git_pull(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    git_pull_with_mode(repo_root, GitPullMode::FfOnly, configured_git, cancel).await
}

pub async fn git_pull_with_mode(
    repo_root: PathBuf,
    mode: GitPullMode,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let args: &[&str] = match mode {
        GitPullMode::FfOnly => &["pull", "--ff-only"],
        GitPullMode::Rebase => &["pull", "--rebase"],
        GitPullMode::Merge => &["pull", "--no-rebase"],
    };
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        args,
        DEFAULT_GIT_REMOTE_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.pull_failed",
            detail = remote_operation_error_detail(&out)
        )));
    }
    let summary = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or(pinara_core::tr!("engine.git.pull_done"))
        .trim()
        .to_string();
    Ok(summary)
}

pub async fn git_push(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["push"],
        DEFAULT_GIT_REMOTE_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.push_failed",
            detail = remote_operation_error_detail(&out)
        )));
    }
    Ok(pinara_core::tr!("engine.git.push_done").to_string())
}

pub async fn git_publish_branch(
    repo_root: PathBuf,
    remote: String,
    branch: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["push", "-u", remote.as_str(), branch.as_str()],
        DEFAULT_GIT_REMOTE_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.publish_branch_failed",
            detail = remote_operation_error_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.publish_branch_done",
        branch = branch,
        remote = remote
    ))
}

pub async fn git_sync_pull_and_push(
    repo_root: PathBuf,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    git_pull_with_mode(
        repo_root.clone(),
        GitPullMode::Rebase,
        configured_git.clone(),
        cancel.clone(),
    )
    .await?;
    git_push(repo_root, configured_git, cancel).await?;
    Ok(pinara_core::tr!("engine.git.sync_done").to_string())
}

// ---------------------------------------------------------------------------
// 3-Pane Git Log Queries & Commit Operations
// ---------------------------------------------------------------------------

pub async fn git_load_log(
    repo_root: PathBuf,
    query: GitLogQuery,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<GitLogPage, PinaraError> {
    let filtered = query.has_active_filter();
    let (commits, has_more) = git_log_commits(repo_root, query, configured_git, cancel).await?;
    let graph = if filtered {
        pinara_core::git::build_filtered_commit_graph(
            commits
                .iter()
                .map(|c| (c.full_hash.as_str(), c.parents.as_slice())),
        )
    } else {
        build_commit_graph(&commits)
    };
    Ok(GitLogPage {
        commits,
        graph,
        has_more,
    })
}

/// Fetch a page without laying it out in isolation when continuing an existing graph.
pub async fn git_log_commits(
    repo_root: PathBuf,
    query: GitLogQuery,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<(Vec<GitCommitInfo>, bool), PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let fetch_count = query.limit.saturating_add(1);
    let count_arg = format!("-n{fetch_count}");
    let skip_arg = format!("--skip={}", query.skip);
    let mut owned_args: Vec<String> = vec![
        "log".to_string(),
        "--date-order".to_string(),
        "--date=format:%Y-%m-%d %H:%M".to_string(),
        ENRICHED_LOG_FORMAT.to_string(),
        count_arg,
        skip_arg,
    ];

    if !query.branches.is_empty() {
        for br in &query.branches {
            owned_args.push(br.clone());
        }
    } else {
        match query.branch_scope {
            GitLogBranchScope::All => owned_args.push("--all".to_string()),
            GitLogBranchScope::Local => owned_args.push("--branches".to_string()),
            GitLogBranchScope::Remote => owned_args.push("--remotes".to_string()),
        }
    }

    let search_trimmed = query.search.trim();
    if !search_trimmed.is_empty() {
        // If user typed a hex commit prefix (>= 4 hex chars), allow matching by hash or grep.
        let is_hex = search_trimmed.len() >= 4
            && search_trimmed.len() <= 40
            && search_trimmed.chars().all(|c| c.is_ascii_hexdigit());
        if is_hex {
            let verify = run_git_raw(
                &git_exe,
                &repo_root,
                &["rev-parse", "--verify", "-q", search_trimmed],
                DEFAULT_GIT_LOCAL_TIMEOUT,
                &cancel,
            )
            .await;
            if let Ok(out) = verify
                && out.exit_code == Some(0)
            {
                owned_args.retain(|a| a != "--all" && a != "--branches" && a != "--remotes");
                owned_args.push("-n1".to_string());
                owned_args.push(search_trimmed.to_string());
            } else {
                owned_args.push("--regexp-ignore-case".to_string());
                owned_args.push("--fixed-strings".to_string());
                owned_args.push(format!("--grep={search_trimmed}"));
            }
        } else {
            owned_args.push("--regexp-ignore-case".to_string());
            owned_args.push("--fixed-strings".to_string());
            owned_args.push(format!("--grep={search_trimmed}"));
        }
    }

    if let Some(ref author) = query.author
        && !author.trim().is_empty()
    {
        owned_args.push(format!("--author={}", author.trim()));
    }
    if let Some(since) = query.date.git_since_arg() {
        owned_args.push(format!("--since={since}"));
    }
    if let Some(ref path) = query.path
        && !path.trim().is_empty()
    {
        owned_args.push("--".to_string());
        owned_args.push(path.trim().to_string());
    }

    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &arg_refs,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("does not have any commits yet") {
            return Ok((Vec::new(), false));
        }
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.log_failed",
            detail = git_err_detail(&out)
        )));
    }
    let mut commits = parse_git_log_records(&String::from_utf8_lossy(out.complete_stdout()?));
    let has_more = commits.len() > query.limit;
    if has_more {
        commits.truncate(query.limit);
    }
    Ok((commits, has_more))
}

pub async fn git_load_commit_detail(
    repo_root: PathBuf,
    full_hash: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<GitCommitDetail, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let msg_args = ["show", "-s", "--format=%B", full_hash.as_str()];
    let ns_args = [
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--root",
        "-m",
        "--first-parent",
        "-M",
        "--name-status",
        "-z",
        full_hash.as_str(),
    ];
    let num_args = [
        "diff-tree",
        "--no-commit-id",
        "-r",
        "--root",
        "-m",
        "--first-parent",
        "-M",
        "--numstat",
        "-z",
        full_hash.as_str(),
    ];
    let br_args = [
        "branch",
        "-a",
        "--contains",
        full_hash.as_str(),
        "--format=%(refname:short)",
    ];
    let (msg_res, ns_res, num_res, br_res) = tokio::join!(
        run_git_raw(
            &git_exe,
            &repo_root,
            &msg_args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &ns_args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &num_args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
        run_git_raw(
            &git_exe,
            &repo_root,
            &br_args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        ),
    );

    let msg_out = msg_res?;
    let message = String::from_utf8_lossy(msg_out.checked_stdout()?)
        .trim_end()
        .to_string();
    let ns = ns_res?;
    let num = num_res?;
    let files = parse_git_commit_files(ns.checked_stdout()?, num.checked_stdout()?);
    let branches_out = br_res?;
    let branches = String::from_utf8_lossy(branches_out.checked_stdout()?)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.ends_with("/HEAD") && !l.starts_with("(HEAD"))
        .collect();

    Ok(GitCommitDetail {
        full_hash,
        message,
        files,
        branches,
    })
}

pub async fn git_cherry_pick(
    repo_root: PathBuf,
    oid: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["cherry-pick", oid.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.cherry_pick_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.cherry_pick_done",
        hash = &oid[..oid.len().min(7)]
    ))
}

pub async fn git_revert_commit(
    repo_root: PathBuf,
    oid: String,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["revert", "--no-edit", oid.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.revert_failed",
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.revert_done",
        hash = &oid[..oid.len().min(7)]
    ))
}

pub async fn git_reset_to(
    repo_root: PathBuf,
    oid: String,
    mode: GitResetMode,
    configured_git: Option<String>,
    cancel: CancelToken,
) -> Result<String, PinaraError> {
    let git_exe = require_git(configured_git.as_deref())?;
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &["reset", mode.flag(), oid.as_str()],
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.reset_failed",
            mode = mode.label(),
            detail = git_err_detail(&out)
        )));
    }
    Ok(pinara_core::tr!(
        "engine.git.reset_done",
        mode = mode.label(),
        hash = &oid[..oid.len().min(7)]
    ))
}

/// Runs `git blame --porcelain` for a repository-relative file path asynchronously.
pub async fn git_blame_file(
    repo_root: PathBuf,
    rel_path: String,
    git_exe_override: Option<String>,
    cancel: CancelToken,
) -> Result<Vec<GitBlameLine>, PinaraError> {
    let git_exe = require_git(git_exe_override.as_deref())?;
    let args = [
        "-c",
        "core.quotepath=false",
        "blame",
        "--porcelain",
        "--",
        rel_path.as_str(),
    ];
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.blame_failed",
            detail = git_err_detail(&out)
        )));
    }
    let stdout = out.complete_stdout()?;
    let raw = String::from_utf8_lossy(stdout);
    Ok(parse_git_blame_porcelain(&raw))
}

/// Runs `git log -L <start>,<end>:<rel_path>` to retrieve line-range commit history + diffs.
pub async fn git_selection_history(
    repo_root: PathBuf,
    rel_path: String,
    start_line_1based: u32,
    end_line_1based: u32,
    max_count: usize,
    git_exe_override: Option<String>,
    cancel: CancelToken,
) -> Result<Vec<GitSelectionHistoryEntry>, PinaraError> {
    let git_exe = require_git(git_exe_override.as_deref())?;
    let start = start_line_1based.max(1);
    let end = end_line_1based.max(start);
    let limit_arg = format!("-n{}", max_count.clamp(1, 200));
    let range_spec = format!("{start},{end}:{rel_path}");
    let args = [
        "-c",
        "core.quotepath=false",
        "log",
        limit_arg.as_str(),
        "-L",
        range_spec.as_str(),
        "--date=short",
        "--format=%x1e%H%x1f%h%x1f%an%x1f%ar%x1f%ad%x1f%s%x1f",
    ];
    let out = run_git_raw(
        &git_exe,
        &repo_root,
        &args,
        DEFAULT_GIT_LOCAL_TIMEOUT,
        &cancel,
    )
    .await?;
    if out.exit_code != Some(0) {
        return Err(PinaraError::GitFailed(pinara_core::tr!(
            "engine.git.selection_history_failed",
            detail = git_err_detail(&out)
        )));
    }
    let stdout = out.complete_stdout()?;
    let raw = String::from_utf8_lossy(stdout);
    Ok(parse_git_selection_history(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    async fn audit_git(git: &Path, repo: &Path, args: &[&str]) -> Vec<u8> {
        let out = run_git_raw(
            git,
            repo,
            args,
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &CancelToken::new(),
        )
        .await
        .unwrap();
        out.checked_stdout().unwrap().to_vec()
    }

    async fn audit_commit(repo: &Path, paths: Vec<String>, amend: bool) {
        git_commit_ex(
            repo.to_owned(),
            GitCommitOptions {
                message: "audit regression".into(),
                amend,
                sign_off: false,
                no_verify: false,
                selected_paths: Some(paths),
                stage_all_if_none_staged: false,
            },
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn audit_selected_amend_deletion_and_rename_preserve_unselected_index() {
        for case in ["amend", "delete", "rename"] {
            let (git, repo) = init_test_repo(case).await;
            std::fs::write(repo.join("old.c"), "original\n").unwrap();
            audit_commit(&repo, vec!["old.c".into()], false).await;
            std::fs::write(repo.join("extra.c"), "extra\n").unwrap();
            audit_git(&git, &repo, &["add", "extra.c"]).await;
            let paths = match case {
                "amend" => vec![],
                "delete" => {
                    audit_git(&git, &repo, &["rm", "old.c"]).await;
                    vec!["old.c".into()]
                }
                _ => {
                    audit_git(&git, &repo, &["mv", "old.c", "new.c"]).await;
                    vec!["new.c".into()]
                }
            };
            audit_commit(&repo, paths, case == "amend").await;
            let tree = audit_git(&git, &repo, &["ls-tree", "--name-only", "HEAD"]).await;
            assert_eq!(
                tree,
                match case {
                    "amend" => b"old.c\n".as_slice(),
                    "rename" => b"new.c\n",
                    _ => b"",
                }
            );
            assert_eq!(
                audit_git(&git, &repo, &["diff", "--cached", "--name-only"]).await,
                b"extra.c\n"
            );
            std::fs::remove_dir_all(repo).unwrap();
        }
    }

    #[tokio::test]
    async fn audit_rename_rollback_restores_source_and_preserves_destination_edits() {
        let (git, repo) = init_test_repo("rename_rollback").await;
        std::fs::write(repo.join("old.c"), "original\n").unwrap();
        audit_commit(&repo, vec!["old.c".into()], false).await;
        audit_git(&git, &repo, &["mv", "old.c", "new.c"]).await;
        std::fs::write(repo.join("new.c"), "later edits\n").unwrap();
        assert_eq!(
            git_discard_paths(
                repo.clone(),
                vec![("new.c".into(), false)],
                None,
                CancelToken::new()
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(std::fs::read(repo.join("old.c")).unwrap(), b"original\n");
        assert_eq!(std::fs::read(repo.join("new.c")).unwrap(), b"later edits\n");
        assert!(
            audit_git(&git, &repo, &["diff", "--cached", "--name-only"])
                .await
                .is_empty()
        );
        assert_eq!(
            audit_git(&git, &repo, &["ls-files", "--others", "--exclude-standard"]).await,
            b"new.c\n"
        );
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn audit_ignore_preserves_bytes_and_rejects_read_errors() {
        let (_, repo) = init_test_repo("ignore_bytes").await;
        let target = repo.join(".gitignore");
        std::fs::write(&target, b"# legacy \xff\xfe\nexisting").unwrap();
        git_append_ignore_pattern(repo.clone(), "/new".into(), false, None, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"# legacy \xff\xfe\nexisting\n/new\n"
        );
        std::fs::remove_file(&target).unwrap();
        std::fs::create_dir(&target).unwrap();
        assert!(
            git_append_ignore_pattern(repo.clone(), "/new".into(), false, None, CancelToken::new())
                .await
                .is_err()
        );
        assert!(target.is_dir());
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn audit_rename_recreated_source_blocks_commit_and_rollback_without_changes() {
        let (git, repo) = init_test_repo("rename_occupied").await;
        std::fs::write(repo.join("old.c"), "original\n").unwrap();
        audit_commit(&repo, vec!["old.c".into()], false).await;
        audit_git(&git, &repo, &["mv", "old.c", "new.c"]).await;
        std::fs::write(repo.join("old.c"), "new unrelated source\n").unwrap();
        std::fs::write(repo.join("new.c"), "destination edits\n").unwrap();
        let head = audit_git(&git, &repo, &["rev-parse", "HEAD"]).await;
        let status = audit_git(&git, &repo, &["status", "--porcelain=v2", "-z"]).await;
        let index = audit_git(&git, &repo, &["ls-files", "--stage", "-z"]).await;
        let committed = git_commit_ex(
            repo.clone(),
            GitCommitOptions {
                message: "must refuse".into(),
                amend: false,
                sign_off: false,
                no_verify: false,
                selected_paths: Some(vec!["new.c".into()]),
                stage_all_if_none_staged: false,
            },
            None,
            CancelToken::new(),
        )
        .await;
        assert!(committed.is_err());
        assert!(
            git_discard_paths(
                repo.clone(),
                vec![("new.c".into(), false)],
                None,
                CancelToken::new()
            )
            .await
            .is_err()
        );
        assert_eq!(audit_git(&git, &repo, &["rev-parse", "HEAD"]).await, head);
        assert_eq!(
            audit_git(&git, &repo, &["status", "--porcelain=v2", "-z"]).await,
            status
        );
        assert_eq!(
            audit_git(&git, &repo, &["ls-files", "--stage", "-z"]).await,
            index
        );
        assert_eq!(
            std::fs::read(repo.join("old.c")).unwrap(),
            b"new unrelated source\n"
        );
        assert_eq!(
            std::fs::read(repo.join("new.c")).unwrap(),
            b"destination edits\n"
        );
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn audit_status_stdout_truncation_is_rejected_before_parsing() {
        let out = GitCmdOutput {
            exit_code: Some(0),
            stdout: b"2 R. incomplete".to_vec(),
            stderr: Vec::new(),
            stdout_truncated: true,
            stderr_truncated: false,
        };
        assert!(out.checked_stdout().is_err());
    }

    #[tokio::test]
    async fn audit_ignore_exact_paths_and_extension_patterns() {
        let (git, repo) = init_test_repo("ignore_literal").await;
        for path in ["config.h", "x[1].log", "space ", "dir[1]/"] {
            git_append_ignore_pattern(
                repo.clone(),
                git_ignore_exact_path(path),
                false,
                None,
                CancelToken::new(),
            )
            .await
            .unwrap();
        }
        git_append_ignore_pattern(
            repo.clone(),
            "*.tmp".into(),
            false,
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        let ignored = audit_git(
            &git,
            &repo,
            &[
                "check-ignore",
                "--",
                "config.h",
                "sub/config.h",
                "x[1].log",
                "x1.log",
                "space ",
                "dir[1]/a",
                "dir1/a",
                "sub/a.tmp",
            ],
        )
        .await;
        assert_eq!(
            ignored,
            b"config.h\nx[1].log\nspace \ndir[1]/a\nsub/a.tmp\n"
        );
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn audit_local_ignore_uses_configured_git_and_shared_worktree_exclude() {
        let (git, repo) = init_test_repo("ignore_worktree").await;
        std::fs::write(repo.join("old.c"), "original\n").unwrap();
        audit_commit(&repo, vec!["old.c".into()], false).await;
        audit_git(&git, &repo, &["worktree", "add", "--detach", "linked"]).await;
        let linked = repo.join("linked");
        assert!(linked.join(".git").is_file());
        git_append_ignore_pattern(
            linked.clone(),
            "/private.log".into(),
            true,
            Some(git.to_string_lossy().into_owned()),
            CancelToken::new(),
        )
        .await
        .unwrap();
        for root in [&repo, &linked] {
            assert_eq!(
                audit_git(&git, root, &["check-ignore", "private.log"]).await,
                b"private.log\n"
            );
        }
        assert!(
            git_append_ignore_pattern(
                linked,
                "/other".into(),
                true,
                Some(repo.join("missing-git").to_string_lossy().into_owned()),
                CancelToken::new()
            )
            .await
            .is_err()
        );
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn audit_remote_failures_do_not_expose_private_output() {
        let (git, repo) = init_test_repo("remote_private").await;
        std::fs::write(repo.join("main.c"), "original\n").unwrap();
        audit_commit(&repo, vec!["main.c".into()], false).await;
        // A local URL fails immediately without contacting a remote service.
        let secret = "made-up-private-token";
        let url = repo.join(secret).to_string_lossy().into_owned();
        audit_git(&git, &repo, &["remote", "add", "origin", &url]).await;
        for result in [
            git_fetch(repo.clone(), None, CancelToken::new()).await,
            git_pull(repo.clone(), None, CancelToken::new()).await,
            git_push(repo.clone(), None, CancelToken::new()).await,
            git_publish_branch(
                repo.clone(),
                "origin".into(),
                "main".into(),
                None,
                CancelToken::new(),
            )
            .await,
        ] {
            let notice = result.unwrap_err().to_string();
            assert!(!notice.contains(secret));
            let log = pinara_core::tr!(
                "git.panel.log_error_line",
                cmd = "remote operation",
                msg = notice.as_str()
            );
            assert!(!log.contains(secret));
            assert!(!log.contains(&url));
        }
        let output = GitCmdOutput {
            exit_code: Some(128),
            stdout: b"https://user:made-up-private-token@example.invalid/repo".to_vec(),
            stderr: b"token made-up-private-token".to_vec(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        assert!(!remote_operation_error_detail(&output).contains(secret));
        std::fs::remove_dir_all(repo).unwrap();
    }

    fn unique_temp_repo(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("pinara_git_{label}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn init_test_repo(label: &str) -> (PathBuf, PathBuf) {
        let git = resolve_git_executable(None).expect("Git must be installed for this test");
        let repo = unique_temp_repo(label);
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.name", "Pinara Test"],
            vec!["config", "user.email", "test@pinara.local"],
            vec!["config", "core.autocrlf", "false"],
        ] {
            let out = run_git_raw(
                &git,
                &repo,
                &args,
                DEFAULT_GIT_LOCAL_TIMEOUT,
                &CancelToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(out.exit_code, Some(0), "{}", git_err_detail(&out));
        }
        (git, repo)
    }

    #[tokio::test]
    async fn selected_folder_requires_its_own_repository_and_can_be_initialized() {
        let (_, parent) = init_test_repo("selected_folder").await;
        let folder = parent.join("firmware");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(parent.join("outside.c"), "outside\n").unwrap();
        std::fs::write(folder.join("main.c"), "inside\n").unwrap();
        let snapshot = |dir: &Path| refresh_repo_snapshot(dir.to_owned(), None, CancelToken::new());
        assert!(snapshot(&parent).await.unwrap().is_some());
        assert!(snapshot(&folder).await.unwrap().is_none());
        std::fs::create_dir(folder.join(".git")).unwrap();
        assert!(snapshot(&folder).await.unwrap().is_none());

        git_init_repo(folder.clone(), None, CancelToken::new())
            .await
            .unwrap();
        let repo = snapshot(&folder).await.unwrap().unwrap();
        assert_eq!(repo.repo_root, folder);
        assert_eq!(repo.entries.len(), 1);
        assert_eq!(repo.entries[0].rel_path, "main.c");

        // Linked worktrees and submodules use a .git file pointing to their metadata.
        let metadata = parent.join("firmware.git");
        std::fs::rename(folder.join(".git"), &metadata).unwrap();
        std::fs::write(folder.join(".git"), "gitdir: ../firmware.git\n").unwrap();
        assert_eq!(snapshot(&folder).await.unwrap().unwrap().repo_root, folder);
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn credentialed_remote_errors_hide_both_url_and_echoed_userinfo() {
        let url = "https://user:sample@example.invalid/repo";
        let output = GitCmdOutput {
            exit_code: Some(128),
            stderr: format!("remote {url}: rejected user:sample").into_bytes(),
            stdout: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let detail = remote_error_detail(&output, url);
        assert!(detail.contains("128"));
        assert!(!detail.contains("sample"));
    }

    #[tokio::test]
    async fn historical_file_pairs_use_committed_add_delete_and_rename_contents() {
        let (_, repo) = init_test_repo("historical_pairs").await;
        std::fs::write(repo.join("old[1].c"), "before\n").unwrap();
        std::fs::write(repo.join("deleted.c"), "deleted\n").unwrap();
        git_commit(repo.clone(), "first".into(), true, None, CancelToken::new())
            .await
            .unwrap();
        let parent = refresh_repo_snapshot(repo.clone(), None, CancelToken::new())
            .await
            .unwrap()
            .unwrap()
            .head_oid;
        let root = git_show_commit_file_pair(
            repo.clone(),
            parent.clone(),
            None,
            "old[1].c".into(),
            None,
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(root, (None, Some("before\n".into())));

        std::fs::rename(repo.join("old[1].c"), repo.join("new[1].c")).unwrap();
        std::fs::write(repo.join("added.c"), "added\n").unwrap();
        std::fs::remove_file(repo.join("deleted.c")).unwrap();
        git_commit(
            repo.clone(),
            "second".into(),
            true,
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        let commit = refresh_repo_snapshot(repo.clone(), None, CancelToken::new())
            .await
            .unwrap()
            .unwrap()
            .head_oid;
        std::fs::remove_file(repo.join("new[1].c")).unwrap();
        std::fs::write(repo.join("added.c"), "local edits\n").unwrap();

        for (path, original, left, right) in [
            (
                "new[1].c",
                Some("old[1].c"),
                Some("before\n"),
                Some("before\n"),
            ),
            ("added.c", None, None, Some("added\n")),
            ("deleted.c", None, Some("deleted\n"), None),
        ] {
            let pair = git_show_commit_file_pair(
                repo.clone(),
                commit.clone(),
                Some(parent.clone()),
                path.into(),
                original.map(str::to_string),
                None,
                CancelToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(pair, (left.map(str::to_string), right.map(str::to_string)));
        }
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn revision_reads_distinguish_missing_paths_from_git_failures() {
        let (git, repo) = init_test_repo("revision_errors").await;
        assert!(
            git_show_file_revision(
                repo.clone(),
                "new.c".into(),
                false,
                None,
                CancelToken::new()
            )
            .await
            .unwrap()
            .is_none()
        );
        std::fs::write(repo.join("new.c"), "content\n").unwrap();
        git_commit(repo.clone(), "first".into(), true, None, CancelToken::new())
            .await
            .unwrap();
        for from_index in [false, true] {
            assert!(
                git_show_file_revision(
                    repo.clone(),
                    "missing.c".into(),
                    from_index,
                    None,
                    CancelToken::new()
                )
                .await
                .unwrap()
                .is_none()
            );
        }
        assert!(
            git_show_spec(
                repo.clone(),
                "invalid-revision:new.c".into(),
                None,
                CancelToken::new()
            )
            .await
            .is_err()
        );
        assert!(
            git_load_commit_detail(
                repo.clone(),
                "invalid-revision".into(),
                None,
                CancelToken::new()
            )
            .await
            .is_err()
        );
        assert!(
            refresh_repo_snapshot(
                repo.clone(),
                Some(repo.join("missing-git").display().to_string()),
                CancelToken::new()
            )
            .await
            .is_err()
        );

        let blob = run_git_raw(
            &git,
            &repo,
            &["rev-parse", "HEAD:new.c"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &CancelToken::new(),
        )
        .await
        .unwrap();
        let blob = String::from_utf8_lossy(blob.checked_stdout().unwrap())
            .trim()
            .to_string();
        let object = repo.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        std::fs::remove_file(object).unwrap();
        for from_index in [false, true] {
            assert!(
                git_show_file_revision(
                    repo.clone(),
                    "new.c".into(),
                    from_index,
                    None,
                    CancelToken::new()
                )
                .await
                .is_err()
            );
        }
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn git_fallbacks_preserve_files_and_index_after_command_failures() {
        let (_, repo) = init_test_repo("fallback_errors").await;
        std::fs::write(repo.join("tracked.c"), "original\n").unwrap();
        git_stage_all(repo.clone(), None, CancelToken::new())
            .await
            .unwrap();
        git_unstage_paths(
            repo.clone(),
            vec!["tracked.c".into()],
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        git_stage_all(repo.clone(), None, CancelToken::new())
            .await
            .unwrap();
        git_unstage_all(repo.clone(), None, CancelToken::new())
            .await
            .unwrap();
        git_commit(repo.clone(), "first".into(), true, None, CancelToken::new())
            .await
            .unwrap();
        std::fs::write(repo.join("tracked.c"), "unsaved work\n").unwrap();
        assert!(
            git_checkout_branch(repo.clone(), "tracked.c".into(), None, CancelToken::new())
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.c")).unwrap(),
            "unsaved work\n"
        );
        git_stage_all(repo.clone(), None, CancelToken::new())
            .await
            .unwrap();
        let index = std::fs::read(repo.join(".git/index")).unwrap();
        let head = repo.join(".git/refs/heads/main");
        let original_head = std::fs::read(&head).unwrap();
        std::fs::write(&head, "1111111111111111111111111111111111111111\n").unwrap();
        assert!(
            git_unstage_paths(
                repo.clone(),
                vec!["tracked.c".into()],
                None,
                CancelToken::new()
            )
            .await
            .is_err()
        );
        assert!(
            git_unstage_all(repo.clone(), None, CancelToken::new())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.c")).unwrap(),
            "unsaved work\n"
        );
        std::fs::write(head, original_head).unwrap();
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn initial_commit_and_rollback_respect_selected_paths() {
        let (_, repo) = init_test_repo("selected_initial").await;
        let cancel = CancelToken::new();
        for name in ["one", "two"] {
            std::fs::write(repo.join(name), name).unwrap();
        }
        git_stage_all(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        git_commit_ex(
            repo.clone(),
            GitCommitOptions {
                message: "first".into(),
                amend: false,
                sign_off: false,
                no_verify: false,
                selected_paths: Some(vec!["one".into()]),
                stage_all_if_none_staged: false,
            },
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
        let snap = refresh_repo_snapshot(repo.clone(), None, cancel.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snap.entries.len(), 1);
        assert_eq!(snap.entries[0].rel_path, "two");
        assert!(snap.entries[0].is_staged());
        std::fs::write(repo.join("one"), "edit").unwrap();
        std::fs::write(repo.join("two"), "later edit").unwrap();
        git_discard_paths(
            repo.clone(),
            vec![("one".into(), false), ("two".into(), false)],
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
        let snap = refresh_repo_snapshot(repo.clone(), None, cancel)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snap.entries.len(), 1);
        assert!(snap.entries[0].is_untracked());
        assert!(snap.entries[0].whole_stat.is_none());
        assert_eq!(std::fs::read_to_string(repo.join("one")).unwrap(), "one");
        assert_eq!(
            std::fs::read_to_string(repo.join("two")).unwrap(),
            "later edit"
        );
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn per_file_actions_keep_bracket_paths_literal() {
        let (_, repo) = init_test_repo("literal_paths").await;
        let selected = "file[1].c";
        let sibling = "file1.c";
        let cancel = CancelToken::new();
        for name in [selected, sibling] {
            std::fs::write(repo.join(name), "original\n").unwrap();
        }

        git_stage_paths(repo.clone(), vec![selected.into()], None, cancel.clone())
            .await
            .unwrap();
        let snapshot = refresh_repo_snapshot(repo.clone(), None, cancel.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.entries.len(), 2);
        for entry in &snapshot.entries {
            assert_eq!(entry.is_staged(), entry.rel_path == selected);
        }

        git_stage_all(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        git_unstage_paths(repo.clone(), vec![selected.into()], None, cancel.clone())
            .await
            .unwrap();
        let snapshot = refresh_repo_snapshot(repo.clone(), None, cancel.clone())
            .await
            .unwrap()
            .unwrap();
        for entry in &snapshot.entries {
            assert_eq!(entry.is_staged(), entry.rel_path == sibling);
        }

        git_stage_paths(repo.clone(), vec![selected.into()], None, cancel.clone())
            .await
            .unwrap();
        git_commit(repo.clone(), "initial".into(), false, None, cancel.clone())
            .await
            .unwrap();
        for name in [selected, sibling] {
            std::fs::write(repo.join(name), "changed\n").unwrap();
        }
        git_discard_path(repo.clone(), selected.into(), false, None, cancel.clone())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join(selected)).unwrap(),
            "original\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join(sibling)).unwrap(),
            "changed\n"
        );

        std::fs::write(repo.join(selected), "changed\n").unwrap();
        git_stage_all(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        git_unstage_paths(repo.clone(), vec![selected.into()], None, cancel.clone())
            .await
            .unwrap();
        let snapshot = refresh_repo_snapshot(repo.clone(), None, cancel)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.entries.len(), 2);
        for entry in &snapshot.entries {
            assert_eq!(entry.is_staged(), entry.rel_path == sibling);
        }
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn untracked_discard_preserves_a_replacement_directory() {
        let (_, repo) = init_test_repo("discard_directory").await;
        let target = repo.join("new.c");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("unsaved.c"), "only copy").unwrap();

        let err = git_discard_path(repo.clone(), "new.c".into(), true, None, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, PinaraError::GitFailed(_)));
        assert_eq!(
            std::fs::read_to_string(target.join("unsaved.c")).unwrap(),
            "only copy"
        );

        std::fs::write(repo.join("file.c"), "temporary").unwrap();
        for _ in 0..2 {
            git_discard_path(
                repo.clone(),
                "file.c".into(),
                true,
                None,
                CancelToken::new(),
            )
            .await
            .unwrap();
        }
        assert!(!repo.join("file.c").exists());
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn audit_changed_git_selection_aborts_before_mutation() {
        let (git, repo) = init_test_repo("stale-selection").await;
        let cancel = CancelToken::new();
        std::fs::write(repo.join("keep.c"), "first").unwrap();
        std::fs::write(repo.join("staged.c"), "staged").unwrap();
        audit_git(&git, &repo, &["add", "staged.c"]).await;
        std::fs::write(repo.join("staged.c"), "later").unwrap();
        let result = git_discard_paths(
            repo.clone(),
            vec![("keep.c".into(), true), ("staged.c".into(), true)],
            None,
            cancel.clone(),
        )
        .await;
        assert!(matches!(result, Err(PinaraError::GitFailed(_))));
        assert_eq!(std::fs::read(repo.join("keep.c")).unwrap(), b"first");
        assert_eq!(std::fs::read(repo.join("staged.c")).unwrap(), b"later");
        audit_git(&git, &repo, &["commit", "-m", "base"]).await;
        audit_git(&git, &repo, &["stash", "push", "-m", "first"]).await;
        let selected = stash_ids(&git, &repo, &cancel).await.unwrap();
        std::fs::write(repo.join("staged.c"), "newer").unwrap();
        audit_git(&git, &repo, &["stash", "push", "-m", "second"]).await;
        let current = stash_ids(&git, &repo, &cancel).await.unwrap();
        assert_eq!(current.len(), 2);
        assert!(
            git_stash_drop(repo.clone(), 0, selected[0].clone(), None, cancel.clone())
                .await
                .is_err()
        );
        assert!(
            git_stash_apply(
                repo.clone(),
                0,
                selected[0].clone(),
                true,
                None,
                cancel.clone()
            )
            .await
            .is_err()
        );
        assert!(
            git_stash_clear(repo.clone(), selected, None, cancel.clone())
                .await
                .is_err()
        );
        assert_eq!(stash_ids(&git, &repo, &cancel).await.unwrap(), current);
        assert_eq!(std::fs::read(repo.join("staged.c")).unwrap(), b"staged");
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn discard_paths_deletes_all_untracked_and_respects_cancellation() {
        let (_, repo) = init_test_repo("discard_all_untracked").await;
        std::fs::write(repo.join("keep.c"), "int main(void) { return 0; }\n").unwrap();
        std::fs::create_dir_all(repo.join("cmake")).unwrap();
        std::fs::write(repo.join("cmake/arm-none-eabi.cmake"), "set(a 1)\n").unwrap();
        std::fs::write(repo.join("extra.tmp"), "temp\n").unwrap();

        let cancelled = CancelToken::new();
        cancelled.cancel();
        let err = git_discard_paths(
            repo.clone(),
            vec![
                ("cmake/arm-none-eabi.cmake".into(), true),
                ("extra.tmp".into(), true),
            ],
            None,
            cancelled,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, PinaraError::Cancelled(_)));
        assert!(repo.join("cmake/arm-none-eabi.cmake").exists());
        assert!(repo.join("extra.tmp").exists());

        let removed = git_discard_paths(
            repo.clone(),
            vec![
                ("cmake/arm-none-eabi.cmake".into(), true),
                ("extra.tmp".into(), true),
            ],
            None,
            CancelToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(removed, 2);
        assert!(!repo.join("cmake/arm-none-eabi.cmake").exists());
        assert!(!repo.join("extra.tmp").exists());
        assert!(repo.join("keep.c").exists());

        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn oversized_revision_is_drained_and_reported_as_incomplete() {
        let (git, repo) = init_test_repo("large_revision").await;
        let cancel = CancelToken::new();
        let contents = vec![b'x'; MAX_GIT_OUTPUT_BYTES + 128 * 1024];
        std::fs::write(repo.join("large.c"), &contents).unwrap();
        git_stage_paths(repo.clone(), vec!["large.c".into()], None, cancel.clone())
            .await
            .unwrap();
        let out = run_git_raw(
            &git,
            &repo,
            &["show", ":large.c"],
            DEFAULT_GIT_LOCAL_TIMEOUT,
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!(out.exit_code, Some(0), "{}", git_err_detail(&out));
        assert_eq!(out.stdout, contents[..MAX_GIT_OUTPUT_BYTES]);
        assert!(out.stdout_truncated);
        assert!(!out.stderr_truncated);
        assert!(out.complete_stdout().is_err());

        let err = git_show_file_revision(repo.clone(), "large.c".into(), true, None, cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, PinaraError::GitFailed(_)));
        assert!(err.to_string().contains(&MAX_GIT_OUTPUT_BYTES.to_string()));
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[tokio::test]
    async fn end_to_end_real_git_changelist_undo_stash_and_log() {
        let Some(_) = resolve_git_executable(None) else {
            return;
        };
        let (_, repo) = init_test_repo("changelist_e2e").await;
        let cancel = CancelToken::new();

        std::fs::write(repo.join("a.c"), "int a = 1;\nint b = 2;\n").unwrap();
        std::fs::write(repo.join("b.c"), "int c = 3;\n").unwrap();

        // Status refresh leaves untracked file content unread.
        let snap1 = refresh_repo_snapshot(repo.clone(), None, cancel.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snap1.entries.len(), 2);
        let a_entry = snap1.entries.iter().find(|e| e.rel_path == "a.c").unwrap();
        assert!(a_entry.whole_stat.is_none());

        // Changelist commit of only a.c (initial commit)
        git_commit_ex(
            repo.clone(),
            GitCommitOptions {
                message: "feat: add a.c".into(),
                amend: false,
                sign_off: false,
                no_verify: false,
                selected_paths: Some(vec!["a.c".into()]),
                stage_all_if_none_staged: false,
            },
            None,
            cancel.clone(),
        )
        .await
        .unwrap();

        // Second commit with only b.c, then undo it and verify message is restored
        git_commit_ex(
            repo.clone(),
            GitCommitOptions {
                message: "feat: add b.c".into(),
                amend: false,
                sign_off: false,
                no_verify: false,
                selected_paths: Some(vec!["b.c".into()]),
                stage_all_if_none_staged: false,
            },
            None,
            cancel.clone(),
        )
        .await
        .unwrap();

        let log_page = git_load_log(repo.clone(), GitLogQuery::default(), None, cancel.clone())
            .await
            .unwrap();
        assert_eq!(log_page.commits.len(), 2);
        assert_eq!(log_page.graph.len(), 2);
        let filtered = git_load_log(
            repo.clone(),
            GitLogQuery {
                search: "feat: add b.c".into(),
                ..GitLogQuery::default()
            },
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
        assert_eq!(filtered.commits.len(), 1);
        assert_eq!(filtered.commits[0].parents, log_page.commits[0].parents);
        assert!(filtered.graph[0].down.is_empty());

        let detail = git_load_commit_detail(
            repo.clone(),
            log_page.commits[0].full_hash.clone(),
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
        assert_eq!(detail.message, "feat: add b.c");
        assert_eq!(detail.files.len(), 1);
        assert_eq!(detail.files[0].rel_path, "b.c");
        assert_eq!(detail.files[0].added, 1);

        let restored_msg = git_undo_last_commit(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        assert_eq!(restored_msg, "feat: add b.c");

        // Stash push + list + show files + pop
        git_stash_push(
            repo.clone(),
            Some("wip-b".into()),
            None,
            true,
            None,
            cancel.clone(),
        )
        .await
        .unwrap();
        let snap_stashed = refresh_repo_snapshot(repo.clone(), None, cancel.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snap_stashed.stashes.len(), 1);
        let stash_files = git_stash_show_files(repo.clone(), 0, None, cancel.clone())
            .await
            .unwrap();
        assert!(!stash_files.is_empty());
        git_stash_apply(
            repo.clone(),
            0,
            snap_stashed.stashes[0].oid.clone(),
            true,
            None,
            cancel.clone(),
        )
        .await
        .unwrap();

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn git_blame_and_selection_history_return_real_commits() {
        let Some(_) = resolve_git_executable(None) else {
            return;
        };
        let repo = unique_temp_repo("blame_history");
        let cancel = CancelToken::new();
        git_init_repo(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        let git_exe = resolve_git_executable(None).unwrap();
        let _ = run_git_raw(
            &git_exe,
            &repo,
            &["config", "user.name", "Pinara Test"],
            Duration::from_secs(5),
            &cancel,
        )
        .await;
        let _ = run_git_raw(
            &git_exe,
            &repo,
            &["config", "user.email", "test@pinara.local"],
            Duration::from_secs(5),
            &cancel,
        )
        .await;

        let main_c = repo.join("main.c");
        std::fs::write(
            &main_c,
            "int main(void) {\n    int v = 1;\n    return v;\n}\n",
        )
        .unwrap();
        git_stage_all(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        git_commit(
            repo.clone(),
            "feat: initial main".into(),
            false,
            None,
            cancel.clone(),
        )
        .await
        .unwrap();

        std::fs::write(
            &main_c,
            "int main(void) {\n    int v = 42;\n    return v;\n}\n",
        )
        .unwrap();
        git_stage_all(repo.clone(), None, cancel.clone())
            .await
            .unwrap();
        git_commit(
            repo.clone(),
            "fix: update value to 42".into(),
            false,
            None,
            cancel.clone(),
        )
        .await
        .unwrap();

        let blame = git_blame_file(repo.clone(), "main.c".into(), None, cancel.clone())
            .await
            .expect("blame should succeed");
        assert_eq!(blame.len(), 4);
        assert_eq!(blame[0].summary, "feat: initial main");
        assert_eq!(blame[1].summary, "fix: update value to 42");
        assert_eq!(blame[1].author, "Pinara Test");

        let history = git_selection_history(
            repo.clone(),
            "main.c".into(),
            2,
            2,
            20,
            None,
            cancel.clone(),
        )
        .await
        .expect("selection history should succeed");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].subject, "fix: update value to 42");
        assert!(history[0].diff_text.contains("+    int v = 42;"));
        assert_eq!(history[1].subject, "feat: initial main");

        let _ = std::fs::remove_dir_all(&repo);
    }
}
