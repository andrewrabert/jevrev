use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::diff::Diff;
use crate::error::Error;
use crate::id::GitObjectId;
use crate::memgit;
use crate::packed::PackedCommits;
use crate::path::RepoPath;
use crate::revision::{DiffBase, GitDiff, GitDiffSpec, GitRev, GitRevision, ResolvedDiff};

fn is_executable(path: &Path) -> Result<bool, Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let metadata = std::fs::metadata(path).map_err(Error::io(path))?;
        Ok(metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(false)
    }
}

pub struct WorkingTree {
    pub tracked: Vec<RepoPath>,
    pub untracked: Vec<RepoPath>,
}

/// A path git gives, relative to the work tree's top.
fn repo_path(raw: &[u8]) -> Result<RepoPath, Error> {
    let invalid = |source| Error::Path {
        path: String::from_utf8_lossy(raw).into_owned(),
        source,
    };
    let text = std::str::from_utf8(raw).map_err(|_| {
        invalid(crate::path::InvalidRepoPath::NotUtf8(
            String::from_utf8_lossy(raw).into_owned(),
        ))
    })?;
    RepoPath::from_path(Path::new(text)).map_err(invalid)
}

#[derive(Debug)]
pub struct WorkingTreePack {
    pub commits: PackedCommits,
    pub tree: GitObjectId,
    pub diff: Diff,
    pub untracked: Vec<RepoPath>,
}

/// A git repository with a work tree; every path it gives is relative to the work tree's top.
#[derive(Debug, Clone)]
pub struct GitRepo {
    repo: gix::Repository,
    root: PathBuf,
}

impl GitRepo {
    /// The repository `start` is in, found as git finds it: from `start` up through its parents.
    pub fn discover(start: &Path) -> Result<Option<GitRepo>, Error> {
        let repo = match gix::discover(start) {
            Ok(repo) => repo,
            Err(e) if e.is_not_found() => return Ok(None),
            Err(e) => return Err(Error::git(e)),
        };
        let workdir = repo
            .workdir()
            .ok_or_else(|| Error::Bare(start.to_path_buf()))?;
        let root = std::fs::canonicalize(workdir).map_err(Error::io(workdir))?;
        Ok(Some(GitRepo { repo, root }))
    }

    pub fn open(start: &Path) -> Result<GitRepo, Error> {
        GitRepo::discover(start)?.ok_or_else(|| Error::NotARepository(start.to_path_buf()))
    }

    /// The top of the work tree, canonicalized.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn commit(&self, revision: &GitRevision) -> Result<gix::Commit<'_>, Error> {
        let not_a_commit = |source: Box<dyn std::error::Error + Send + Sync>| Error::NotACommit {
            revision: revision.clone(),
            source,
        };
        self.repo
            .rev_parse_single(revision.as_str())
            .map_err(|e| not_a_commit(e.into()))?
            .object()
            .map_err(|e| not_a_commit(e.into()))?
            .peel_to_commit()
            .map_err(|e| not_a_commit(e.into()))
    }

    pub fn resolve_rev(&self, rev: &GitRevision) -> Result<GitRev, Error> {
        Ok(GitRev {
            commit: GitObjectId::from_gix(self.commit(rev)?.id),
        })
    }

    pub fn resolve_diff(&self, spec: &GitDiffSpec) -> Result<ResolvedDiff, Error> {
        let spec = match spec {
            GitDiffSpec::ToDisk { base } => {
                return Ok(ResolvedDiff::ToDisk {
                    base: GitObjectId::from_gix(self.commit(base)?.id),
                });
            }
            GitDiffSpec::Range(range) => range,
        };
        let base = self.commit(&spec.base)?.id;
        let head = self.commit(&spec.head)?.id;
        let base = match spec.from {
            DiffBase::Base => base,
            DiffBase::MergeBase => self
                .repo
                .merge_base(base, head)
                .ok()
                .flatten()
                .map(|id| id.detach())
                .ok_or_else(|| Error::NoMergeBase {
                    base: spec.base.clone(),
                    head: spec.head.clone(),
                })?,
        };
        Ok(ResolvedDiff::Commits(GitDiff {
            base: GitObjectId::from_gix(base),
            head: GitObjectId::from_gix(head),
        }))
    }

    pub fn working_tree(&self) -> Result<WorkingTree, Error> {
        let index = self.repo.index_or_empty().map_err(Error::git)?;
        let mut tracked = Vec::new();
        for entry in index.entries() {
            let path = repo_path(entry.path(&index))?;
            let file = path.on_disk(&self.root);
            match std::fs::symlink_metadata(&file) {
                Ok(metadata) if metadata.is_file() => tracked.push(path),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io(file)(e)),
            }
        }
        let options = self
            .repo
            .dirwalk_options()
            .map_err(Error::git)?
            .emit_untracked(gix::dir::walk::EmissionMode::Matching)
            .emit_ignored(None)
            .emit_tracked(false);
        let mut collect = gix::dir::walk::delegate::Collect::default();
        self.repo
            .dirwalk(
                &index,
                std::iter::empty::<&gix::bstr::BStr>(),
                &AtomicBool::new(false),
                options,
                &mut collect,
            )
            .map_err(Error::git)?;
        let mut untracked = Vec::new();
        for (entry, _) in collect.into_entries_by_path() {
            if !matches!(entry.status, gix::dir::entry::Status::Untracked)
                || !matches!(entry.disk_kind, Some(gix::dir::entry::Kind::File))
            {
                continue;
            }
            untracked.push(repo_path(&entry.rela_path)?);
        }
        tracked.sort();
        untracked.sort();
        Ok(WorkingTree { tracked, untracked })
    }

    pub fn pack(&self, commits: &[&GitObjectId]) -> Result<PackedCommits, Error> {
        let ids: Vec<gix::hash::ObjectId> = commits.iter().map(|c| c.to_gix()).collect();
        let pack = memgit::pack(&self.repo, &ids)?;
        PackedCommits::new(pack)
    }

    pub fn pack_working_tree(
        &self,
        base: &GitObjectId,
        context: u32,
    ) -> Result<WorkingTreePack, Error> {
        let WorkingTree { tracked, untracked } = self.working_tree()?;
        let mut kept = Vec::new();
        for path in untracked {
            let joined = path.on_disk(&self.root);
            match std::fs::canonicalize(&joined) {
                Ok(real) if real == joined => kept.push(path),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io(joined)(e)),
            }
        }
        let repo = self.repo.clone().with_object_memory();
        let mut editor = repo.edit_tree(repo.empty_tree().id).map_err(Error::git)?;
        for path in tracked.iter().chain(&kept) {
            let file = path.on_disk(&self.root);
            let contents = std::fs::read(&file).map_err(Error::io(&file))?;
            let blob = repo.write_blob(contents).map_err(Error::git)?;
            let kind = if is_executable(&file)? {
                gix::object::tree::EntryKind::BlobExecutable
            } else {
                gix::object::tree::EntryKind::Blob
            };
            editor
                .upsert(path.as_str(), kind, blob)
                .map_err(Error::git)?;
        }
        let snapshot = editor.write().map_err(Error::git)?.detach();
        let pack = memgit::pack(&repo, &[base.to_gix(), snapshot])?;
        let commits = PackedCommits::new(pack)?;
        let tree = GitObjectId::from_gix(snapshot);
        let mut diff = commits.changes_between_commits(base, &tree, context, 0)?;
        diff.files.retain(|file| !kept.contains(&file.path));
        Ok(WorkingTreePack {
            commits,
            tree,
            diff,
            untracked: kept,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::GitRepo;
    use crate::id::GitObjectId;
    use crate::path::RepoPath;

    fn committed(dir: &Path, files: &[(&str, &str)]) -> GitObjectId {
        let repo = gix::init(dir).unwrap();
        let mut editor = repo.edit_tree(repo.empty_tree().id).unwrap();
        for (path, text) in files {
            let on_disk = dir.join(path);
            std::fs::create_dir_all(on_disk.parent().unwrap()).unwrap();
            std::fs::write(&on_disk, text).unwrap();
            let blob = repo.write_blob(text).unwrap();
            editor
                .upsert(*path, gix::object::tree::EntryKind::Blob, blob)
                .unwrap();
        }
        let tree = editor.write().unwrap().detach();
        repo.index_from_tree(&tree)
            .unwrap()
            .write(Default::default(), Default::default())
            .unwrap();
        let signature = gix::actor::SignatureRef {
            name: "t".into(),
            email: "t@t".into(),
            time: "0 +0000",
        };
        GitObjectId::from_gix(
            repo.commit_as(
                signature,
                signature,
                "HEAD",
                "commit",
                tree,
                std::iter::empty::<gix::hash::ObjectId>(),
            )
            .unwrap()
            .detach(),
        )
    }

    fn path(text: &str) -> RepoPath {
        RepoPath::new(text).unwrap()
    }

    fn names(paths: &[RepoPath]) -> Vec<&str> {
        paths.iter().map(RepoPath::as_str).collect()
    }

    fn object_files(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![dir.join(".git/objects")];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap().path();
                if entry.is_dir() {
                    pending.push(entry);
                } else {
                    found.push(entry);
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn a_repository_opened_from_a_subdirectory_is_read_from_its_top() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let commit = committed(&root, &[("top.txt", "top\n"), ("sub/a.txt", "a\n")]);
        let repo = GitRepo::open(&root.join("sub")).unwrap();
        assert_eq!(repo.root(), root);
        let commits = repo.pack(&[&commit]).unwrap();
        drop(dir);

        assert_eq!(
            names(&commits.files(&commit).unwrap()),
            ["sub/a.txt", "top.txt"]
        );
        assert_eq!(
            commits.read_file(&commit, &path("sub/a.txt")).unwrap(),
            b"a\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_checkout_writes_every_entry_of_the_tree() {
        use gix::object::tree::EntryKind;
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let repo = gix::init(&root).unwrap();
        let mut editor = repo.edit_tree(repo.empty_tree().id).unwrap();
        for (path, kind, data) in [
            ("sub/a.txt", EntryKind::Blob, "a\n"),
            ("run.sh", EntryKind::BlobExecutable, "#!/bin/sh\n"),
            ("link", EntryKind::Link, "sub/a.txt"),
        ] {
            let blob = repo.write_blob(data).unwrap();
            editor.upsert(path, kind, blob).unwrap();
        }
        let tree = editor.write().unwrap().detach();
        let signature = gix::actor::SignatureRef {
            name: "t".into(),
            email: "t@t".into(),
            time: "0 +0000",
        };
        let commit = GitObjectId::from_gix(
            repo.commit_as(
                signature,
                signature,
                "HEAD",
                "commit",
                tree,
                std::iter::empty::<gix::hash::ObjectId>(),
            )
            .unwrap()
            .detach(),
        );
        let commits = GitRepo::open(&root).unwrap().pack(&[&commit]).unwrap();
        drop(dir);
        let out = tempfile::tempdir().unwrap();

        commits.checkout(&commit, out.path()).unwrap();

        let out = out.path();
        let mode = |path: &str| {
            std::fs::symlink_metadata(out.join(path))
                .unwrap()
                .permissions()
                .mode()
        };
        assert_eq!(std::fs::read(out.join("sub/a.txt")).unwrap(), b"a\n");
        assert_eq!(mode("sub/a.txt") & 0o111, 0);
        assert_eq!(std::fs::read(out.join("run.sh")).unwrap(), b"#!/bin/sh\n");
        assert_ne!(mode("run.sh") & 0o111, 0);
        assert_eq!(
            std::fs::read_link(out.join("link")).unwrap(),
            Path::new("sub/a.txt")
        );
        let mut names: Vec<_> = std::fs::read_dir(out)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["link", "run.sh", "sub"]);
    }

    #[test]
    fn the_working_tree_is_snapshotted_into_the_pack_without_writing_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let base = committed(
            &root,
            &[
                ("same.txt", "same\n"),
                ("edited.txt", "old\n"),
                ("gone.txt", "gone\n"),
            ],
        );
        std::fs::write(root.join("edited.txt"), "new\n").unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::write(root.join("added.txt"), "added\n").unwrap();
        let before = object_files(&root);

        let snapshot = GitRepo::open(&root)
            .unwrap()
            .pack_working_tree(&base, 3)
            .unwrap();

        assert_eq!(object_files(&root), before);
        drop(dir);
        let commits = &snapshot.commits;
        assert_eq!(
            names(&commits.files(&snapshot.tree).unwrap()),
            ["added.txt", "edited.txt", "same.txt"]
        );
        assert_eq!(
            commits
                .read_file(&snapshot.tree, &path("edited.txt"))
                .unwrap(),
            b"new\n"
        );
        assert_eq!(
            commits.read_file(&base, &path("edited.txt")).unwrap(),
            b"old\n"
        );
        let changed: Vec<&str> = snapshot
            .diff
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(changed, ["edited.txt"]);
        assert_eq!(snapshot.untracked, [path("added.txt")]);
    }

    #[test]
    fn a_binary_file_is_left_out_of_the_diff() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let base = committed(&root, &[("image.jpg", "\u{0}old\n"), ("text.txt", "old\n")]);
        std::fs::write(root.join("image.jpg"), "\u{0}new\n").unwrap();
        std::fs::write(root.join("text.txt"), "new\n").unwrap();

        let snapshot = GitRepo::open(&root)
            .unwrap()
            .pack_working_tree(&base, 3)
            .unwrap();

        let changed: Vec<&str> = snapshot
            .diff
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(changed, ["text.txt"]);
    }

    #[test]
    fn a_snapshot_taken_from_a_subdirectory_holds_the_whole_work_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let base = committed(&root, &[("top.txt", "top\n"), ("sub/a.txt", "a\n")]);
        std::fs::write(root.join("sub/a.txt"), "edited\n").unwrap();
        std::fs::write(root.join("top.txt"), "edited\n").unwrap();

        let snapshot = GitRepo::open(&root.join("sub"))
            .unwrap()
            .pack_working_tree(&base, 3)
            .unwrap();

        assert_eq!(
            names(&snapshot.commits.files(&snapshot.tree).unwrap()),
            ["sub/a.txt", "top.txt"]
        );
        let changed: Vec<&str> = snapshot
            .diff
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(changed, ["sub/a.txt", "top.txt"]);
    }
}
