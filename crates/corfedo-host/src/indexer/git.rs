//! Exact-revision Git acquisition with private credentials and joined child processes.
use anyhow::{Result, ensure};
use corfedo_model::SourceRevision;
use std::{path::Path, process::Stdio, time::Duration};
use tokio_util::sync::CancellationToken;

/// Git transport policy. Custom roots retain certificate and hostname verification.
#[derive(Clone, Copy)]
pub struct GitOptions<'a> {
    pub timeout: Duration,
    pub ca_bundle: Option<&'a Path>,
}

impl From<Duration> for GitOptions<'_> {
    fn from(timeout: Duration) -> Self {
        Self {
            timeout,
            ca_bundle: None,
        }
    }
}

/// HTTP Basic credential answered by the isolated credential helper. Values contain no control characters.
#[derive(Clone, Copy)]
pub struct BasicCredential<'a> {
    pub username: &'a str,
    pub password: &'a str,
}

impl std::fmt::Debug for BasicCredential<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BasicCredential { [redacted] }")
    }
}

pub struct GitCheckout {
    workspace: tempfile::TempDir,
    cached: bool,
    committed_at: i64,
}

impl GitCheckout {
    /// Committer date of the checked-out revision, in Unix seconds.
    pub fn committed_at(&self) -> i64 {
        self.committed_at
    }

    pub fn root(&self) -> std::path::PathBuf {
        self.workspace.path().join("checkout")
    }

    pub fn output(&self) -> std::path::PathBuf {
        self.workspace.path().join("artifacts")
    }

    /// Whether the checkout came from the cache entry, which then holds the revision as `refs/corfedo/next`.
    pub fn cached(&self) -> bool {
        self.cached
    }

    /// Fetches the exact revision into a new private repository inside the checkout.
    pub async fn acquire(
        parent: &Path,
        url: &str,
        fetch_ref: Option<&str>,
        revision: &SourceRevision,
        credential: Option<BasicCredential<'_>>,
        options: GitOptions<'_>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        Self::open(
            parent, None, url, fetch_ref, revision, credential, options, cancel,
        )
        .await
    }

    /// Fetches the exact revision into the kept shallow repository at `entry`, creating it when absent, and checks it out
    /// with a private index. The repository's `HEAD` and index are never written, and the checkout holds no `.git`.
    /// The fetch keeps `--depth=1`, so it contacts the remote with the assignment's credential even when the revision
    /// is already cached. When the direct fetch fails and `fetch_ref` is given, the build falls back to a private
    /// repository and the entry is left unchanged. The caller holds the entry's lock until this returns.
    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_cached(
        parent: &Path,
        entry: &Path,
        url: &str,
        fetch_ref: Option<&str>,
        revision: &SourceRevision,
        credential: Option<BasicCredential<'_>>,
        options: GitOptions<'_>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        Self::open(
            parent,
            Some(entry),
            url,
            fetch_ref,
            revision,
            credential,
            options,
            cancel,
        )
        .await
    }

    /// Records a successfully built revision as the entry's `refs/corfedo/last`, drops `refs/corfedo/next` when it still
    /// names that revision, and prunes objects no ref reaches, including the previous revision's shallow root. The caller
    /// holds the entry's lock.
    pub async fn commit_cached(
        entry: &Path,
        revision: &SourceRevision,
        options: GitOptions<'_>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let args = GitArgs {
            root: entry,
            helper: None,
            secret: entry,
            index: None,
            ca_bundle: None,
            deadline: tokio::time::Instant::now() + options.timeout,
            cancel,
        };
        args.run(&["update-ref", LAST, revision.as_str()], false)
            .await?;
        // A later build of the repository may have fetched its own revision into `next` meanwhile; that one stays.
        let next = args
            .run(&["for-each-ref", "--format=%(objectname)", NEXT], true)
            .await?;
        if next.trim() == revision.as_str() {
            args.run(&["update-ref", "-d", NEXT, revision.as_str()], false)
                .await?;
        }
        args.run(&["gc", "--quiet", "--prune=now"], false).await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn open(
        parent: &Path,
        entry: Option<&Path>,
        url: &str,
        fetch_ref: Option<&str>,
        revision: &SourceRevision,
        credential: Option<BasicCredential<'_>>,
        options: GitOptions<'_>,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let parent = parent.to_owned();
        let workspace = tokio::task::spawn_blocking(move || tempfile::tempdir_in(parent)).await??;
        let mut checkout = Self {
            workspace,
            cached: false,
            committed_at: 0,
        };
        let result: Result<(bool, i64)> = async {
            let root = checkout.root();
            tokio::fs::create_dir(&root).await?;
            let secret = checkout.workspace.path().join("credential");
            let helper = checkout.workspace.path().join("credential-helper");
            if let Some(value) = credential {
                write_credential(&secret, &helper, value).await?;
            }
            let deadline = tokio::time::Instant::now() + options.timeout;
            let args = GitArgs {
                root: &root,
                helper: credential.map(|_| helper.as_path()),
                secret: &secret,
                index: None,
                ca_bundle: options.ca_bundle,
                deadline,
                cancel,
            };
            let (cached, committed_at) = match entry {
                Some(entry) => {
                    let index = checkout.workspace.path().join("index");
                    let fetched = fetch_cached(&args, entry, &index, url, revision).await;
                    match fetched {
                        Ok(committed_at) => (true, committed_at),
                        Err(error) => {
                            if fetch_ref.is_none()
                                || cancel.is_cancelled()
                                || tokio::time::Instant::now() >= deadline
                            {
                                return Err(error);
                            }
                            (false, fetch_private(&args, url, fetch_ref, revision).await?)
                        }
                    }
                }
                None => (false, fetch_private(&args, url, fetch_ref, revision).await?),
            };
            if credential.is_some() {
                tokio::fs::remove_file(secret).await?;
                tokio::fs::remove_file(helper).await?;
            }
            Ok((cached, committed_at))
        }
        .await;
        match result {
            Ok((cached, committed_at)) => {
                checkout.cached = cached;
                checkout.committed_at = committed_at;
                Ok(checkout)
            }
            Err(error) => {
                checkout.close().await?;
                Err(error)
            }
        }
    }

    pub async fn close(self) -> Result<()> {
        tokio::task::spawn_blocking(move || self.workspace.close()).await??;
        Ok(())
    }
}

const LAST: &str = "refs/corfedo/last";
const NEXT: &str = "refs/corfedo/next";
/// Initializes a private repository in the checkout, fetches the exact commit and checks it out detached. Returns the
/// commit's committer date in Unix seconds.
async fn fetch_private(
    args: &GitArgs<'_>,
    url: &str,
    fetch_ref: Option<&str>,
    revision: &SourceRevision,
) -> Result<i64> {
    args.run(&["init", "--quiet"], false).await?;
    let fetch = args
        .run(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--depth=1",
                "--",
                url,
                revision.as_str(),
            ],
            false,
        )
        .await;
    if fetch.is_err() && !args.cancel.is_cancelled() && tokio::time::Instant::now() < args.deadline
    {
        // An advertised ref can make an older reachable commit available when direct SHA fetch is refused.
        if let Some(hint) = fetch_ref {
            args.run(&["fetch", "--quiet", "--no-tags", "--", url, hint], false)
                .await?;
        } else {
            fetch?;
        }
    } else {
        fetch?;
    }
    args.run(
        &["checkout", "--quiet", "--detach", revision.as_str(), "--"],
        false,
    )
    .await?;
    let head = args.run(&["rev-parse", "--verify", "HEAD"], true).await?;
    ensure!(head.trim() == revision.as_str(), "Git revision mismatch");
    Ok(args
        .run(&["show", "--no-patch", "--format=%ct", "HEAD"], true)
        .await?
        .trim()
        .parse()?)
}

/// Fetches into the cache entry, creating it beside its final path and renaming it into place once it holds the revision,
/// then writes the revision's tree into the checkout through the private index file. Returns the commit's committer date
/// in Unix seconds, read from the entry since the checkout has no repository.
async fn fetch_cached(
    args: &GitArgs<'_>,
    entry: &Path,
    index: &Path,
    url: &str,
    revision: &SourceRevision,
) -> Result<i64> {
    let created = if tokio::fs::try_exists(entry).await? {
        None
    } else {
        let name = entry
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow::anyhow!("cache entry path"))?;
        let path = entry.with_file_name(format!("{name}.new-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&path).await?;
        Some(path)
    };
    let result = async {
        let repository = created.as_deref().unwrap_or(entry);
        let git = GitArgs {
            root: repository,
            ..*args
        };
        if created.is_some() {
            git.run(&["init", "--quiet", "--bare"], false).await?;
            git.run(&["config", "gc.auto", "0"], false).await?;
            git.run(&["config", "core.logAllRefUpdates", "false"], false)
                .await?;
        }
        let refspec = format!("+{}:{NEXT}", revision.as_str());
        git.run(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--depth=1",
                "--",
                url,
                &refspec,
            ],
            false,
        )
        .await?;
        let commit = git
            .run(
                &["rev-parse", "--verify", &format!("{NEXT}^{{commit}}")],
                true,
            )
            .await?;
        ensure!(commit.trim() == revision.as_str(), "Git revision mismatch");
        let committed_at: i64 = git
            .run(
                &["show", "--no-patch", "--format=%ct", revision.as_str()],
                true,
            )
            .await?
            .trim()
            .parse()?;
        let work_tree = format!("--work-tree={}", args.root.display());
        let checkout = GitArgs {
            index: Some(index),
            helper: None,
            ..git
        };
        checkout
            .run(&["read-tree", revision.as_str()], false)
            .await?;
        checkout
            .run(&[&work_tree, "checkout-index", "--all", "--force"], false)
            .await?;
        if let Some(path) = &created {
            tokio::fs::rename(path, entry).await?;
        }
        Ok(committed_at)
    }
    .await;
    if let (Err(_), Some(path)) = (&result, &created) {
        let path = path.clone();
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(path)).await??;
    }
    result
}

/// Writes the helper's complete answer to a file created private before any byte is written, and the helper that prints it.
async fn write_credential(secret: &Path, helper: &Path, value: BasicCredential<'_>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::AsyncWriteExt;
    ensure!(
        [value.username, value.password]
            .iter()
            .all(|v| !v.is_empty() && !v.chars().any(char::is_control)),
        "credential value"
    );
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(secret)
        .await?;
    file.write_all(
        format!("username={}\npassword={}\n", value.username, value.password).as_bytes(),
    )
    .await?;
    drop(file);
    tokio::fs::write(
        helper,
        b"#!/bin/sh\nif [ \"$1\" = get ]; then\n cat \"$CORFEDO_GIT_SECRET_FILE\"\nfi\n",
    )
    .await?;
    tokio::fs::set_permissions(helper, std::fs::Permissions::from_mode(0o700)).await?;
    Ok(())
}

#[derive(Clone, Copy)]
struct GitArgs<'a> {
    root: &'a Path,
    helper: Option<&'a Path>,
    secret: &'a Path,
    /// Private index file for commands that write a tree into the checkout.
    index: Option<&'a Path>,
    ca_bundle: Option<&'a Path>,
    deadline: tokio::time::Instant,
    cancel: &'a CancellationToken,
}

impl GitArgs<'_> {
    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("git");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https:file")
            .env("GIT_CONFIG_COUNT", "3")
            .env("GIT_CONFIG_KEY_0", "credential.helper")
            .env("GIT_CONFIG_VALUE_0", "")
            .env("GIT_CONFIG_KEY_1", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_1", "/dev/null")
            .env("GIT_CONFIG_KEY_2", "credential.helper");
        if let Some(helper) = self.helper {
            let quoted = helper.to_string_lossy().replace('\'', "'\\''");
            command
                .env("GIT_CONFIG_VALUE_2", format!("!'{}'", quoted))
                .env("CORFEDO_GIT_SECRET_FILE", self.secret);
        } else {
            command.env("GIT_CONFIG_VALUE_2", "");
        }
        if let Some(ca) = self.ca_bundle {
            command.env("GIT_SSL_CAINFO", ca);
        }
        if let Some(index) = self.index {
            command.env("GIT_INDEX_FILE", index);
        }
        command
    }

    async fn run(&self, args: &[&str], capture: bool) -> Result<String> {
        use std::os::unix::process::CommandExt;
        ensure!(!self.cancel.is_cancelled(), "Git cancelled");
        let (output, stdout) = if capture {
            tokio::task::spawn_blocking(|| -> Result<_> {
                let file = tempfile::tempfile()?;
                let stdout = Stdio::from(file.try_clone()?);
                Ok((Some(file), stdout))
            })
            .await??
        } else {
            (None, Stdio::null())
        };
        let mut command = self.command();
        command
            .current_dir(self.root)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(stdout)
            .kill_on_drop(true);
        command.as_std_mut().process_group(0);
        let mut child = command.spawn()?;
        let pid = child.id();
        let status = tokio::select! {
            result = child.wait() => result?,
            _ = self.cancel.cancelled() => {
                kill_group(pid);
                let _ = child.kill().await;
                let _ = child.wait().await;
                anyhow::bail!("Git cancelled");
            }
            _ = tokio::time::sleep_until(self.deadline) => {
                kill_group(pid);
                let _ = child.kill().await;
                let _ = child.wait().await;
                anyhow::bail!("Git timeout");
            }
        };
        ensure!(status.success(), "Git command failed");
        if let Some(mut output) = output {
            tokio::task::spawn_blocking(move || {
                use std::io::{Read, Seek};
                output.rewind()?;
                let mut text = String::new();
                output.take(128).read_to_string(&mut text)?;
                Ok(text)
            })
            .await?
        } else {
            Ok(String::new())
        }
    }
}

fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[cfg(test)]
#[path = "../../tests/unit/indexer_git.rs"]
mod git_tests;
