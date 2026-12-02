use std::collections::HashSet;

use std::io::Write as _;
use std::path::Path;

use crate::diff::{Diff, changed_file};
use crate::error::Error;
use crate::id::GitObjectId;
use crate::memgit::{Objects, Pack};
use crate::path::RepoPath;

#[derive(Debug)]
pub struct PackedCommits {
    objects: Objects,
}

impl PackedCommits {
    pub fn new(pack: Pack) -> Result<PackedCommits, Error> {
        Ok(PackedCommits {
            objects: Objects::new(pack)?,
        })
    }

    pub fn pack(&self) -> &Pack {
        self.objects.pack()
    }

    /// The tree of commit `id`, or `id` itself when it is a tree.
    fn root(&self, id: &GitObjectId) -> Result<gix::hash::ObjectId, Error> {
        use gix::objs::Find as _;
        let oid = id.to_gix();
        let mut buffer = Vec::new();
        let data = self
            .objects
            .try_find(&oid, &mut buffer)
            .map_err(Error::git)?
            .ok_or_else(|| Error::NotInPack { id: id.clone() })?;
        match data.kind {
            gix::objs::Kind::Commit => {
                gix::objs::CommitRefIter::from_bytes(data.data, data.object_hash)
                    .tree_id()
                    .map_err(|source| Error::Commit {
                        id: id.clone(),
                        source: source.into(),
                    })
            }
            gix::objs::Kind::Tree => Ok(oid),
            kind => Err(Error::NotCommitOrTree {
                id: id.clone(),
                kind: kind.to_string(),
            }),
        }
    }

    pub fn files(&self, commit: &GitObjectId) -> Result<Vec<RepoPath>, Error> {
        use gix::objs::FindExt as _;
        let root = self.root(commit)?;
        let mut buffer = Vec::new();
        let tree = self
            .objects
            .find_tree_iter(&root, &mut buffer)
            .map_err(Error::git)?;
        let mut recorder = gix::traverse::tree::Recorder::default();
        gix::traverse::tree::breadthfirst(
            tree,
            gix::traverse::tree::breadthfirst::State::default(),
            &self.objects,
            &mut recorder,
        )
        .map_err(Error::git)?;
        let mut raw: Vec<Vec<u8>> = recorder
            .records
            .into_iter()
            .filter(|entry| entry.mode.is_blob())
            .map(|entry| Vec::from(entry.filepath))
            .collect();
        raw.sort();
        raw.iter()
            .map(|bytes| {
                RepoPath::from_bytes(bytes).map_err(|source| Error::Path {
                    path: String::from_utf8_lossy(bytes).into_owned(),
                    source,
                })
            })
            .collect()
    }

    /// Writes every entry of the tree of commit `id` (or of tree `id`) under `out`, an existing
    /// directory: each blob as a file, executable for mode 100755, each symlink as a symlink, and
    /// each tree, and each submodule's commit, as a directory.
    pub fn checkout(&self, id: &GitObjectId, out: &Path) -> Result<(), Error> {
        use gix::objs::FindExt as _;
        use gix::objs::tree::EntryKind;
        let root = self.root(id)?;
        let mut buffer = Vec::new();
        let tree = self
            .objects
            .find_tree_iter(&root, &mut buffer)
            .map_err(Error::git)?;
        let mut recorder = gix::traverse::tree::Recorder::default();
        gix::traverse::tree::breadthfirst(
            tree,
            gix::traverse::tree::breadthfirst::State::default(),
            &self.objects,
            &mut recorder,
        )
        .map_err(Error::git)?;
        let mut blob = Vec::new();
        for entry in recorder.records {
            let path = RepoPath::from_bytes(&entry.filepath)
                .map_err(|source| Error::Path {
                    path: entry.filepath.to_string(),
                    source,
                })?
                .on_disk(out);
            let written = match entry.mode.kind() {
                EntryKind::Tree | EntryKind::Commit => std::fs::create_dir(&path),
                EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link => {
                    let data = &self
                        .objects
                        .find_blob(&entry.oid, &mut blob)
                        .map_err(Error::git)?
                        .data;
                    write_entry(&path, entry.mode.kind(), data)
                }
            };
            written.map_err(Error::io(&path))?;
        }
        Ok(())
    }

    pub fn read_file(&self, commit: &GitObjectId, path: &RepoPath) -> Result<Vec<u8>, Error> {
        use gix::objs::FindExt as _;
        let missing = || Error::NoSuchFile {
            commit: commit.clone(),
        };
        let root = self.root(commit)?;
        let mut buffer = Vec::new();
        let mut lookup = Vec::new();
        let entry = self
            .objects
            .find_tree_iter(&root, &mut buffer)
            .map_err(Error::git)?
            .lookup_entry_by_path(&self.objects, &mut lookup, path.as_str())
            .map_err(Error::git)?
            .ok_or_else(missing)?;
        if !entry.mode.is_blob() {
            return Err(Error::NotAFile {
                kind: entry.mode.as_str().to_string(),
                commit: commit.clone(),
            });
        }
        Ok(self
            .objects
            .find_blob(&entry.oid, &mut lookup)
            .map_err(Error::git)?
            .data
            .to_vec())
    }

    pub fn changes_between_commits(
        &self,
        base: &GitObjectId,
        head: &GitObjectId,
        context: u32,
        inter_hunk_context: u32,
    ) -> Result<Diff, Error> {
        let old: HashSet<RepoPath> = self.files(base)?.into_iter().collect();
        let mut files = Vec::new();
        for path in self.files(head)? {
            let in_file = |source| Error::InFile {
                path: path.clone(),
                source: Box::new(source),
            };
            let old_bytes = if old.contains(&path) {
                self.read_file(base, &path).map_err(in_file)?
            } else {
                Vec::new()
            };
            let old_text = match String::from_utf8(old_bytes) {
                Ok(text) => text,
                Err(e) => {
                    tracing::debug!("skipping {path}: not UTF-8 text: {e}");
                    continue;
                }
            };
            let new_text = match String::from_utf8(self.read_file(head, &path).map_err(in_file)?) {
                Ok(text) => text,
                Err(e) => {
                    tracing::debug!("skipping {path}: not UTF-8 text: {e}");
                    continue;
                }
            };
            files.extend(changed_file(
                &path,
                &old_text,
                &new_text,
                context,
                inter_hunk_context,
            )?);
        }
        Ok(Diff { files })
    }
}

/// Writes blob `data` at `path`, which must not exist, as an entry of `kind`.
fn write_entry(path: &Path, kind: gix::objs::tree::EntryKind, data: &[u8]) -> std::io::Result<()> {
    use gix::objs::tree::EntryKind;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        if kind == EntryKind::Link {
            return std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(data), path);
        }
        let mode = if kind == EntryKind::BlobExecutable {
            0o777
        } else {
            0o666
        };
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(path)?
            .write_all(data)
    }
    #[cfg(not(unix))]
    {
        if kind == EntryKind::Link {
            return Err(std::io::Error::other("symlinks are not supported here"));
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(data)
    }
}
