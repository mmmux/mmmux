//! Apply unified text diffs through the host's descriptor-relative workspace executor.

use super::{
    HostV2Runtime, SensitivePathGuard, commit_atomic_temp_in_dir, open_dir_chain_nofollow,
    open_leaf_file_nofollow, resolve_workspace_root_and_rel_segments, stat_dev_u64, stat_ino_u64,
    workspace_command_dir,
};
use rustix::fs::{AtFlags, Stat, fstat, statat, unlinkat};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use tokio::sync::watch;

type PatchError = (&'static str, String);
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 32;

pub(super) struct FilePatch {
    pub(super) path: PathBuf,
    operation: Operation,
    hunks: Vec<Hunk>,
}

#[derive(Clone, Copy)]
enum Operation {
    Edit,
    Create,
    Delete,
}

struct Hunk {
    old_start: usize,
    new_start: usize,
    lines: Vec<(u8, String)>,
}

pub(super) fn parse(args: &Value, runtime: &HostV2Runtime) -> Result<Vec<FilePatch>, PatchError> {
    let patch = args["patch"]
        .as_str()
        .filter(|patch| !patch.is_empty() && !patch.contains('\0') && patch.len() <= MAX_FILE_BYTES)
        .ok_or((
            "invalid_params",
            "patch must be a non-empty unified diff of at most 1 MiB".into(),
        ))?;
    let cwd = workspace_command_dir(args, runtime)?;
    let mut lines = patch.split_inclusive('\n').peekable();
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    let mut git_file = None;
    while let Some(line) = lines.next() {
        let line = header(line);
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix("diff --git ") {
            if let Some(previous) = git_file {
                return Err((
                    "patch_invalid",
                    format!("{previous}: missing unified file headers"),
                ));
            }
            git_file = Some(name);
            continue;
        }
        if git_file.is_some()
            && (line.starts_with("index ")
                || line == "new file mode 100644"
                || matches!(
                    line,
                    "deleted file mode 100644" | "deleted file mode 100755"
                ))
        {
            continue;
        }
        let invalid = |message: &str| {
            (
                "patch_invalid",
                format!("{}: {message}", git_file.unwrap_or(line)),
            )
        };
        let old = line.strip_prefix("--- ").ok_or_else(|| invalid("expected a unified file header (binary, rename and mode-only changes are unsupported)"))?;
        let new = lines
            .next()
            .map(header)
            .and_then(|line| line.strip_prefix("+++ "))
            .ok_or_else(|| invalid("missing +++ file header"))?;
        let old = old.split('\t').next().unwrap_or(old);
        let new = new.split('\t').next().unwrap_or(new);
        let git_style = git_file.is_some() || old.starts_with("a/") && new.starts_with("b/");
        let old = if git_style {
            old.strip_prefix("a/").unwrap_or(old)
        } else {
            old
        };
        let new = if git_style {
            new.strip_prefix("b/").unwrap_or(new)
        } else {
            new
        };
        let (relative, operation) = match (old, new) {
            ("/dev/null", "/dev/null") => return Err(invalid("both file names are /dev/null")),
            ("/dev/null", path) => (path, Operation::Create),
            (path, "/dev/null") => (path, Operation::Delete),
            (old, new) if old == new => (old, Operation::Edit),
            _ => return Err(invalid("renames and copies are unsupported")),
        };
        let relative_path = Path::new(relative);
        if relative.is_empty()
            || relative.trim() != relative
            || relative.contains(['\0', '\\', '"'])
            || !relative_path
                .components()
                .all(|part| matches!(part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")))
        {
            return Err((
                "path_denied",
                format!(
                    "{relative}: expected an unquoted workspace-relative file path without traversal or Git metadata"
                ),
            ));
        }
        let path = cwd.join(relative_path);
        let full_access = runtime.is_full_host_access_active(super::unix_now());
        if !full_access {
            let reject_path = |message| ("path_denied", format!("{}: {message}", path.display()));
            let (root, _) =
                resolve_workspace_root_and_rel_segments(&path.to_string_lossy(), runtime)
                    .map_err(reject_path)?;
            let canonical = SensitivePathGuard::check_path(&path).map_err(reject_path)?;
            if !canonical.starts_with(&root.canonical_path) {
                return Err(reject_path(
                    "resolves outside authorized workspace".to_owned(),
                ));
            }
        }
        if !seen.insert(path.clone()) || files.len() >= MAX_FILES {
            return Err((
                "patch_invalid",
                format!(
                    "{}: duplicate file or more than {MAX_FILES} files",
                    path.display()
                ),
            ));
        }
        let mut hunks = Vec::new();
        while let Some(line) = lines.next_if(|line| line.starts_with("@@ ")) {
            let malformed = || {
                (
                    "patch_invalid",
                    format!("{}: invalid hunk {}", path.display(), hunks.len() + 1),
                )
            };
            let (old_start, mut old_count, new_start, mut new_count) =
                hunk_header(header(line)).ok_or_else(malformed)?;
            let mut body = Vec::new();
            while old_count != 0 || new_count != 0 {
                let line = lines.next().ok_or_else(malformed)?;
                let (tag, text) = match line.as_bytes().first() {
                    Some(tag @ (b' ' | b'+' | b'-')) => (*tag, &line[1..]),
                    _ => return Err(malformed()),
                };
                if tag != b'+' {
                    old_count = old_count.checked_sub(1).ok_or_else(malformed)?;
                }
                if tag != b'-' {
                    new_count = new_count.checked_sub(1).ok_or_else(malformed)?;
                }
                let line = if lines
                    .next_if(|line| header(line) == "\\ No newline at end of file")
                    .is_some()
                {
                    text.trim_end_matches('\n')
                } else {
                    text
                };
                body.push((tag, line.to_owned()));
            }
            hunks.push(Hunk {
                old_start,
                new_start,
                lines: body,
            });
        }
        if hunks.is_empty() {
            return Err((
                "patch_invalid",
                format!("{}: missing text hunks", path.display()),
            ));
        }
        files.push(FilePatch {
            path,
            operation,
            hunks,
        });
        git_file = None;
    }
    if files.is_empty() || git_file.is_some() {
        return Err((
            "patch_invalid",
            "patch must contain complete unified file diffs".into(),
        ));
    }
    Ok(files)
}

fn header(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

fn hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    fn range(field: &str, prefix: char) -> Option<(usize, usize)> {
        let field = field.strip_prefix(prefix)?;
        let (start, count) = field.split_once(',').unwrap_or((field, "1"));
        let start: usize = start.parse().ok()?;
        let count = count.parse().ok()?;
        Some((
            if count == 0 {
                start
            } else {
                start.checked_sub(1)?
            },
            count,
        ))
    }
    let (coordinates, _) = line.strip_prefix("@@ ")?.split_once(" @@")?;
    let (old, new) = coordinates.split_once(' ')?;
    let (old_start, old_count) = range(old, '-')?;
    let (new_start, new_count) = range(new, '+')?;
    Some((old_start, old_count, new_start, new_count))
}

fn apply_text(hunks: &[Hunk], original: &str) -> Result<String, String> {
    let original: Vec<_> = original.split_inclusive('\n').collect();
    let mut cursor = 0;
    let mut updated = String::new();
    let mut written_lines = 0;
    for (index, hunk) in hunks.iter().enumerate() {
        if hunk.old_start < cursor
            || hunk.old_start > original.len()
            || hunk.new_start != written_lines + (hunk.old_start - cursor)
        {
            return Err(format!(
                "hunk {} has conflicting line coordinates",
                index + 1
            ));
        }
        if hunk.old_start > cursor && written_lines != 0 && !updated.ends_with('\n') {
            return Err("patch places text after a line without a newline".into());
        }
        for line in &original[cursor..hunk.old_start] {
            updated.push_str(line);
        }
        cursor = hunk.old_start;
        written_lines = hunk.new_start;
        for (tag, line) in &hunk.lines {
            if *tag != b'+' {
                if original.get(cursor).copied() != Some(line.as_str()) {
                    return Err(format!(
                        "hunk {} does not match original line {}",
                        index + 1,
                        cursor + 1
                    ));
                }
                cursor += 1;
            }
            if *tag != b'-' {
                if written_lines != 0 && !updated.ends_with('\n') {
                    return Err(format!(
                        "hunk {} adds content after the end of a line without a newline",
                        index + 1
                    ));
                }
                updated.push_str(line);
                written_lines += 1;
            }
        }
    }
    if cursor < original.len() && written_lines != 0 && !updated.ends_with('\n') {
        return Err("patch places text after a line without a newline".into());
    }
    for line in &original[cursor..] {
        updated.push_str(line);
    }
    if updated.len() > MAX_FILE_BYTES {
        return Err("patched file exceeds 1 MiB".into());
    }
    Ok(updated)
}

struct Target {
    file: FilePatch,
    parent: File,
    leaf: OsString,
}

struct ValidatedFile {
    target: Target,
    original: Option<Stat>,
    updated: String,
}

impl Target {
    fn validate(self) -> Result<ValidatedFile, String> {
        let (original, stat) = match self.file.operation {
            Operation::Create => {
                match statat(&self.parent, &self.leaf, AtFlags::SYMLINK_NOFOLLOW) {
                    Err(rustix::io::Errno::NOENT) => {}
                    Ok(_) => return Err("new file already exists".into()),
                    Err(error) => return Err(format!("check new file: {error}")),
                }
                (String::new(), None)
            }
            _ => {
                let (file, stat) =
                    open_leaf_file_nofollow(&self.parent, &self.leaf).map_err(|(_, msg)| msg)?;
                let mut original = String::new();
                file.take(MAX_FILE_BYTES as u64 + 1)
                    .read_to_string(&mut original)
                    .map_err(|error| format!("read original: {error}"))?;
                if original.len() > MAX_FILE_BYTES {
                    return Err("original exceeds 1 MiB".into());
                }
                (original, Some(stat))
            }
        };
        let updated = apply_text(&self.file.hunks, &original)?;
        if matches!(self.file.operation, Operation::Delete) && !updated.is_empty() {
            return Err("delete patch must remove the entire file".into());
        }
        Ok(ValidatedFile {
            target: self,
            original: stat,
            updated,
        })
    }
}

impl ValidatedFile {
    fn commit(&self) -> Result<(), String> {
        let Target { file, parent, leaf } = &self.target;
        if matches!(file.operation, Operation::Delete) {
            let expected = self.original.as_ref().ok_or("missing original file")?;
            let current = statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|e| format!("check deletion: {e}"))?;
            if (
                current.st_dev,
                current.st_ino,
                current.st_size,
                current.st_mtime,
                current.st_mtime_nsec,
            ) != (
                expected.st_dev,
                expected.st_ino,
                expected.st_size,
                expected.st_mtime,
                expected.st_mtime_nsec,
            ) {
                return Err("file changed after patch validation".into());
            }
            unlinkat(parent, leaf, AtFlags::empty())
                .map_err(|e| format!("delete patched file: {e}"))?;
            let _ = parent.sync_all();
            Ok(())
        } else {
            commit_atomic_temp_in_dir(
                parent,
                leaf,
                self.updated.as_bytes(),
                self.original.as_ref(),
                matches!(file.operation, Operation::Create),
            )
            .map_err(|(_, msg)| msg)
        }
    }
}

pub(super) async fn apply(
    args: &Value,
    runtime: &HostV2Runtime,
    cancel: watch::Receiver<bool>,
) -> Result<Vec<PathBuf>, PatchError> {
    let files = parse(args, runtime)?;
    if runtime.is_full_host_access_active(super::unix_now()) {
        let mut updates = Vec::with_capacity(files.len());
        for file in files {
            if runtime.guard.kill_switch.is_engaged() || *cancel.borrow() {
                return Err((
                    "kill_switch_engaged",
                    format!("{}: patch aborted", file.path.display()),
                ));
            }
            let fail = |code, message| (code, format!("{}: {message}", file.path.display()));
            let updated = match file.operation {
                Operation::Delete => {
                    if !file.path.exists() {
                        return Err(fail("not_found", "file does not exist".into()));
                    }
                    let old_bytes = std::fs::read(&file.path)
                        .map_err(|e| fail("io_error", format!("read failed: {e}")))?;
                    let old_text = String::from_utf8(old_bytes)
                        .map_err(|_| fail("patch_invalid", "file is not valid UTF-8".into()))?;
                    let _ = apply_text(&file.hunks, &old_text).map_err(|m| ("patch_invalid", m))?;
                    None
                }
                Operation::Create => {
                    if file.path.exists() {
                        return Err(fail("already_exists", "file already exists".into()));
                    }
                    let new_text = apply_text(&file.hunks, "").map_err(|m| ("patch_invalid", m))?;
                    Some(new_text.into_bytes())
                }
                Operation::Edit => {
                    let old_bytes = std::fs::read(&file.path)
                        .map_err(|e| fail("io_error", format!("read failed: {e}")))?;
                    let old_text = String::from_utf8(old_bytes)
                        .map_err(|_| fail("patch_invalid", "file is not valid UTF-8".into()))?;
                    let new_text =
                        apply_text(&file.hunks, &old_text).map_err(|m| ("patch_invalid", m))?;
                    Some(new_text.into_bytes())
                }
            };
            updates.push((file.path, updated));
        }
        let mut paths = Vec::with_capacity(updates.len());
        for (path, content) in updates {
            if let Some(bytes) = content {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        (
                            "io_error",
                            format!("{}: create parent dir: {e}", path.display()),
                        )
                    })?;
                }
                std::fs::write(&path, &bytes)
                    .map_err(|e| ("io_error", format!("{}: write failed: {e}", path.display())))?;
            } else {
                std::fs::remove_file(&path).map_err(|e| {
                    (
                        "io_error",
                        format!("{}: delete failed: {e}", path.display()),
                    )
                })?;
            }
            paths.push(path);
        }
        return Ok(paths);
    }
    let mut leases = BTreeMap::new();
    let mut dir_locks = BTreeMap::new();
    let mut targets = Vec::new();
    for file in files {
        let fail = |code, message| (code, format!("{}: {message}", file.path.display()));
        let (pinned, segments) =
            resolve_workspace_root_and_rel_segments(&file.path.to_string_lossy(), runtime)
                .map_err(|msg| fail("path_denied", msg))?;
        if let std::collections::btree_map::Entry::Vacant(entry) =
            leases.entry(pinned.canonical_path.clone())
        {
            let lease = runtime
                .guard
                .acquire_root_write_lease_pinned(&pinned)
                .map_err(|msg| fail("workspace_root_revoked", msg))?;
            entry.insert(lease);
        }
        let (leaf, parent_segments) = segments
            .split_last()
            .ok_or_else(|| fail("path_not_file", "expected a file".into()))?;
        let parent = open_dir_chain_nofollow(&pinned, parent_segments, false)
            .map_err(|(_, msg)| fail("patch_invalid", msg))?;
        let stat = fstat(&parent).map_err(|e| fail("io_error", format!("stat parent: {e}")))?;
        let key = (stat_dev_u64(&stat), stat_ino_u64(&stat));
        dir_locks
            .entry(key)
            .or_insert_with(|| runtime.dir_mutation_lock_for(key.0, key.1));
        targets.push(Target {
            file,
            parent,
            leaf: leaf.clone(),
        });
    }
    let mut locks = Vec::new();
    for lock in dir_locks.into_values() {
        locks.push(lock.lock_owned().await);
    }
    let guard = runtime.guard.clone();
    tokio::task::spawn_blocking(move || {
        let (_leases, _locks) = (leases, locks);
        let mut validated = Vec::new();
        for target in targets {
            let path = target.file.path.clone();
            validated.push(
                target
                    .validate()
                    .map_err(|msg| ("patch_invalid", format!("{}: {msg}", path.display())))?,
            );
        }
        let mut applied = Vec::new();
        for file in validated {
            let path = &file.target.file.path;
            if *cancel.borrow() || guard.kill_switch.is_engaged() {
                return Err((
                    "patch_cancelled",
                    format!(
                        "{}: stopped after applying {} files",
                        path.display(),
                        applied.len()
                    ),
                ));
            }
            file.commit().map_err(|msg| {
                (
                    "patch_write_failed",
                    format!(
                        "{}: {msg} after applying {} files",
                        path.display(),
                        applied.len()
                    ),
                )
            })?;
            applied.push(file.target.file.path);
        }
        Ok(applied)
    })
    .await
    .map_err(|e| ("io_error", format!("join patch: {e}")))?
}
