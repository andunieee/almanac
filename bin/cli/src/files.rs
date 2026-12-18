//! The ledger's files written as its config says, each config committed with git by who made it.

use crate::here::{Here, STORE};
use almanac::{Config, MdbxStore};
use almanac_common::entry::to_hex;
use almanac_node::Ledger;
use almanac_write::project::{self, Dir};
use anyhow::anyhow;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Makes `root` a git repository, if it isn't in one that keeps its files.
pub fn init_git(root: &Path) -> anyhow::Result<()> {
    if Git::of(root).is_some_and(|git| !git.ignores(project::LEDGER_FILE)) {
        return Ok(());
    }
    match Command::new("git").args(["init", "-q"]).current_dir(root).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => Err(anyhow!("git couldn't make a repository in {}", root.display())),
        Err(_) => {
            writeln!(
                std::io::stderr(),
                "git isn't installed: the ledger's files will have no history"
            )?;
            Ok(())
        }
    }
}

/// Where the hash of the config the files were last written as is kept: two configs of one
/// version may differ.
const WRITTEN: &str = "written";

/// Whether the files are of the config the ledger has now.
pub fn current(here: &Here, ledger: &Ledger<MdbxStore>) -> anyhow::Result<bool> {
    let written = std::fs::read_to_string(here.store().join(WRITTEN)).unwrap_or_default();
    Ok(written == to_hex(&ledger.lineage().latest().hash()))
}

/// [`record`]s the ledger's config if the files aren't of it yet, merging what was changed here.
pub fn catch_up(here: &Here, ledger: &Ledger<MdbxStore>) -> anyhow::Result<()> {
    if !current(here, ledger)? {
        record(here, ledger, true, None)?;
    }
    Ok(())
}

/// Writes the files of the config `ledger` has, and commits them as who made it's. With `merge`,
/// what was changed here in files the config doesn't change stays, and changes to the same file
/// are merged; else the files are the config's.
pub fn record(
    here: &Here,
    ledger: &Ledger<MdbxStore>,
    merge: bool,
    message: Option<&str>,
) -> anyhow::Result<()> {
    let config = ledger.config();
    let (files, missing) = project::export(ledger);
    let git = Git::of(&here.root);
    let working = project::read_dir(&here.root)?;
    let mut names: BTreeSet<String> = files.keys().chain(working.keys()).cloned().collect();
    if let Some(git) = &git {
        names.extend(git.head_files()?.into_iter().filter(|n| project::is_ours(n)));
    }
    let mut changed: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    let mut stderr = std::io::stderr();
    for name in names.into_iter().filter(|n| !missing.contains(n)) {
        let theirs = files.get(&name);
        let ours = working.get(&name);
        let base = git.as_ref().and_then(|g| g.head_file(&name));
        let known = git.is_some();
        if theirs != base.as_ref() {
            changed.push((name.clone(), theirs.cloned()));
        }
        if ours == theirs || (merge && known && theirs == base.as_ref()) {
            continue;
        }
        let path = here.root.join(&name);
        if !merge || !known || ours == base.as_ref() {
            put(&path, theirs)?;
            continue;
        }
        match (ours, &base, theirs) {
            (Some(ours), Some(base), Some(theirs)) if !name.ends_with(".wasm") => {
                let version = format!("v{}", config.version);
                let (merged, conflicts) = git.as_ref().unwrap().merge(ours, base, theirs, &version)?;
                std::fs::write(&path, merged)?;
                if conflicts > 0 {
                    writeln!(
                        stderr,
                        "{name}: what was changed here conflicts with {version}'s: see the markers in it"
                    )?;
                }
            }
            _ => {
                put(&path, theirs)?;
                writeln!(stderr, "{name}: what was changed here gave way to v{}'s", config.version)?;
            }
        }
    }
    let head = to_hex(&ledger.lineage().latest().hash());
    std::fs::write(here.store().join(WRITTEN), head)?;
    let Some(git) = git else {
        return Ok(());
    };
    changed.retain(|(name, _)| !git.ignores(name));
    if changed.is_empty() {
        return Ok(());
    }
    if git.head_file(".gitignore").is_none()
        && !git.ignores(".gitignore")
        && let Ok(ignore) = std::fs::read(here.root.join(".gitignore"))
    {
        changed.push((".gitignore".into(), Some(ignore)));
    }
    let message = match message {
        Some(message) => message.to_string(),
        None => describe(&config, &changed),
    };
    git.commit(&changed, &signer(&config), &message)
}

fn put(path: &Path, contents: Option<&Vec<u8>>) -> std::io::Result<()> {
    match contents {
        Some(contents) => std::fs::write(path, contents),
        None => match std::fs::remove_file(path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        },
    }
}

fn describe(config: &Config, changed: &[(String, Option<Vec<u8>>)]) -> String {
    let files: Vec<&str> = changed.iter().map(|(name, _)| name.as_str()).collect();
    format!("v{}: {}", config.version, files.join(", "))
}

/// Commits the files of a ledger that isn't founded yet, as `me`'s, whose key is `key`.
pub fn commit_new(here: &Here, dir: &Dir, me: &str, key: &[u8; 32]) -> anyhow::Result<()> {
    let Some(git) = Git::of(&here.root) else {
        return Ok(());
    };
    let mut changed: Vec<(String, Option<Vec<u8>>)> = (dir.iter())
        .filter(|(name, _)| !git.ignores(name))
        .map(|(name, contents)| (name.clone(), Some(contents.clone())))
        .collect();
    if !git.ignores(".gitignore")
        && let Ok(ignore) = std::fs::read(here.root.join(".gitignore"))
    {
        changed.push((".gitignore".into(), Some(ignore)));
    }
    git.commit(&changed, &author(me, key), "a new ledger")
}

fn signer(config: &Config) -> (String, String) {
    author(config.name_of(&config.signer).unwrap_or(""), &config.signer)
}

/// A member's name and an address made of its key, as git has its commits' authors.
fn author(name: &str, key: &[u8; 32]) -> (String, String) {
    let key = to_hex(key);
    let name = match name.trim() {
        "" => key[..8].to_string(),
        name => name.to_string(),
    };
    (name, format!("{}@almanac", &key[..16]))
}

/// The git repository a ledger's directory is in.
struct Git {
    root: PathBuf,
    /// the repository's top directory
    top: PathBuf,
    /// where the ledger's directory is in it, ending in `/` (or empty, at the top)
    prefix: String,
    head: bool,
}

impl Git {
    fn of(root: &Path) -> Option<Git> {
        let out = Command::new("git")
            .args(["rev-parse", "--show-toplevel", "--show-prefix"])
            .current_dir(root)
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let out = String::from_utf8(out.stdout).ok()?;
        let mut lines = out.lines();
        let top = PathBuf::from(lines.next()?);
        let prefix = lines.next().unwrap_or_default().to_string();
        let mut git = Git {
            root: root.to_path_buf(),
            top,
            prefix,
            head: false,
        };
        git.head = git.run(&["rev-parse", "-q", "--verify", "HEAD"]).is_ok();
        Some(git)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command.args(args).current_dir(&self.root);
        command
    }

    fn output(mut command: Command, stdin: Option<&[u8]>) -> anyhow::Result<Vec<u8>> {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = command.spawn()?;
        if let Some(stdin) = stdin {
            child.stdin.take().unwrap().write_all(stdin)?;
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(anyhow!(
                "git: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    }

    fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        let out = Self::output(self.command(args), None)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    fn head_files(&self) -> anyhow::Result<Vec<String>> {
        if !self.head {
            return Ok(Vec::new());
        }
        let files = self.run(&["ls-tree", "--name-only", "HEAD"])?;
        Ok(files.lines().map(String::from).collect())
    }

    fn head_file(&self, name: &str) -> Option<Vec<u8>> {
        if !self.head {
            return None;
        }
        Self::output(self.command(&["show", &format!("HEAD:./{name}")]), None).ok()
    }

    fn ignores(&self, name: &str) -> bool {
        (self.command(&["check-ignore", "-q", name]))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// `ours` and `theirs`, both made from `base`, merged, and how many conflicts there are.
    fn merge(
        &self,
        ours: &[u8],
        base: &[u8],
        theirs: &[u8],
        version: &str,
    ) -> anyhow::Result<(Vec<u8>, usize)> {
        let dir = self.root.join(STORE).join("merge");
        std::fs::create_dir_all(&dir)?;
        let files = [("here", ours), ("before", base), (version, theirs)];
        for (name, contents) in files {
            std::fs::write(dir.join(name), contents)?;
        }
        let out = Command::new("git")
            .args(["merge-file", "-p", "-L", "here", "-L", "before", "-L", version])
            .args(files.map(|(name, _)| dir.join(name)))
            .current_dir(&self.root)
            .output()?;
        std::fs::remove_dir_all(&dir)?;
        match out.status.code() {
            Some(conflicts @ 0..=127) => Ok((out.stdout, conflicts as usize)),
            _ => Err(anyhow!(
                "git merge-file: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    /// Commits `changed` files as they are in the config, apart from what's staged and changed
    /// in the working tree.
    fn commit(
        &self,
        changed: &[(String, Option<Vec<u8>>)],
        (name, email): &(String, String),
        message: &str,
    ) -> anyhow::Result<()> {
        let index = self.root.join(STORE).join("git-index");
        let at_top = |args: &[&str]| {
            let mut command = Command::new("git");
            command
                .args(args)
                .current_dir(&self.top)
                .env("GIT_INDEX_FILE", &index);
            command
        };
        if self.head {
            Self::output(at_top(&["read-tree", "HEAD"]), None)?;
        } else {
            Self::output(at_top(&["read-tree", "--empty"]), None)?;
        }
        let paths: Vec<String> = changed
            .iter()
            .map(|(file, _)| format!("{}{file}", self.prefix))
            .collect();
        for ((_, contents), path) in changed.iter().zip(&paths) {
            match contents {
                Some(contents) => {
                    let blob = Self::output(at_top(&["hash-object", "-w", "--stdin"]), Some(contents))?;
                    let blob = String::from_utf8_lossy(&blob).trim().to_string();
                    let info = format!("100644,{blob},{path}");
                    Self::output(at_top(&["update-index", "--add", "--cacheinfo", &info]), None)?;
                }
                None => {
                    Self::output(at_top(&["update-index", "--force-remove", path]), None)?;
                }
            }
        }
        let tree = String::from_utf8(Self::output(at_top(&["write-tree"]), None)?)?;
        let tree = tree.trim();
        std::fs::remove_file(&index)?;
        if self.head && self.run(&["rev-parse", "HEAD^{tree}"])? == tree {
            return Ok(());
        }
        let mut args = vec!["commit-tree", tree, "-m", message];
        if self.head {
            args.extend(["-p", "HEAD"]);
        }
        let mut command = self.command(&args);
        command
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email);
        if self.run(&["var", "GIT_COMMITTER_IDENT"]).is_err() {
            command
                .env("GIT_COMMITTER_NAME", name)
                .env("GIT_COMMITTER_EMAIL", email);
        }
        let commit = String::from_utf8(Self::output(command, None)?)?;
        self.run(&["update-ref", "-m", &format!("alm: {message}"), "HEAD", commit.trim()])?;
        let mut reset = Command::new("git");
        reset.args(["reset", "-q", "--"]).args(&paths).current_dir(&self.top);
        Self::output(reset, None)?;
        Ok(())
    }
}
