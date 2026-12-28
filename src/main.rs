use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const APP_DIR: &str = ".undostack";
const OBJECTS_DIR: &str = "objects";
const SNAPSHOTS_DIR: &str = "snapshots";
const TMP_DIR: &str = "tmp";
const FORMAT_VERSION: u64 = 1;
const MAX_LABEL_CHARS: usize = 120;
const SKIP_NAMES: [&str; 5] = [".git", "node_modules", ".undostack", "dist", "build"];

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

type AppResult<T> = std::result::Result<T, AppError>;

#[derive(Debug)]
enum AppError {
    Usage(String),
    Corrupt(String),
    Failure(String),
}

impl AppError {
    fn message(&self) -> &str {
        match self {
            AppError::Usage(message) | AppError::Corrupt(message) | AppError::Failure(message) => {
                message
            }
        }
    }
}

fn corrupt(message: impl Into<String>) -> AppError {
    AppError::Corrupt(message.into())
}

fn corrupt_snapshot(id: u64, reason: impl AsRef<str>) -> AppError {
    corrupt(format!("snapshot #{} is corrupt: {}", id, reason.as_ref()))
}

fn failure(message: impl Into<String>) -> AppError {
    AppError::Failure(message.into())
}

fn usage_error(message: impl Into<String>) -> AppError {
    AppError::Usage(message.into())
}

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(AppError::Usage(message)) => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "error: {}", message);
            let _ = writeln!(stderr);
            let _ = write!(stderr, "{}", usage());
            2
        }
        Err(AppError::Corrupt(message)) | Err(AppError::Failure(message)) => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "error: {}", message);
            1
        }
    };
    if code != 0 {
        process::exit(code);
    }
}

fn run() -> AppResult<()> {
    let raw: Vec<OsString> = env::args_os().skip(1).collect();
    let mut args: Vec<String> = Vec::with_capacity(raw.len());
    for value in raw {
        match value.into_string() {
            Ok(text) => args.push(text),
            Err(_) => return Err(usage_error("arguments must be valid UTF-8")),
        }
    }

    if args.is_empty() {
        return Err(usage_error("missing command"));
    }
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        return print_stdout(usage());
    }

    let rest = &args[1..];
    match args[0].as_str() {
        "snap" => cli_snap(rest),
        "list" => cli_list(rest),
        "diff" => cli_diff(rest),
        "undo" => cli_undo(rest),
        other => Err(usage_error(format!("unknown command: {}", other))),
    }
}

// Formats an I/O error with English-only text so terminal output stays English
// regardless of the operating system's display language.
fn describe_io(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("{:?} (os error {})", error.kind(), code),
        None => format!("{:?}", error.kind()),
    }
}

// Writes text to stdout and flushes it. A closed pipe (for example, piping into
// `head`) ends output quietly instead of panicking.
fn print_stdout(text: &str) -> AppResult<()> {
    let mut stdout = io::stdout().lock();
    let mut result = stdout.write_all(text.as_bytes());
    if result.is_ok() {
        result = stdout.flush();
    }
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(failure(format!(
            "cannot write to stdout: {}",
            describe_io(&error)
        ))),
    }
}

fn usage() -> &'static str {
    "undostack - local, step-by-step undo for AI coding agents

Usage:
  undostack snap <label> [--json]
  undostack list [--json]
  undostack diff <id> [--json]
  undostack undo <id> [--dry-run | --yes] [--json]
  undostack --help

Commands:
  snap <label>    Snapshot the current directory with a label
  list            List snapshots and changes since the previous snapshot
  diff <id>       List files that differ between snapshot <id> and the current directory
  undo <id>       Print an undo plan; add --yes to apply it

Options:
  --dry-run       Print the undo plan without touching any files
  --yes           Create a safety snapshot, then restore the target snapshot
  --json          Print JSON with exactly these fields:
                  id, label, time, files_changed, action
  -h, --help      Show this help

Behavior:
  undo without --dry-run or --yes only prints the plan and never writes files.
  Snapshot ids are positive integers. Snapshots live in .undostack/ in the
  current directory. Entries named .git, node_modules, .undostack, dist, and
  build are skipped at every depth (case-insensitive).

Exit codes:
  0  success
  1  corrupt snapshot, storage error, or I/O failure
  2  invalid arguments or unknown snapshot id
"
}

fn current_dir() -> AppResult<PathBuf> {
    env::current_dir().map_err(|e| {
        failure(format!(
            "cannot determine current directory: {}",
            describe_io(&e)
        ))
    })
}

fn parse_id(text: &str) -> AppResult<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(usage_error(format!("invalid snapshot id: {}", text)));
    }
    let id: u64 = text
        .parse()
        .map_err(|_| usage_error(format!("invalid snapshot id: {}", text)))?;
    if id == 0 {
        return Err(usage_error(format!("invalid snapshot id: {}", text)));
    }
    Ok(id)
}

fn cli_snap(args: &[String]) -> AppResult<()> {
    let mut json = false;
    let mut label: Option<String> = None;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') && arg.len() > 1 {
            return Err(usage_error(format!("unknown option for snap: {}", arg)));
        } else if label.is_some() {
            return Err(usage_error("snap accepts exactly one label"));
        } else {
            label = Some(arg.clone());
        }
    }
    let label = label.ok_or_else(|| usage_error("snap requires a label"))?;
    validate_label(&label).map_err(|reason| usage_error(format!("invalid label: {}", reason)))?;
    let root = current_dir()?;
    let output = cmd_snap(&root, &label, json)?;
    print_stdout(&output)
}

fn cli_list(args: &[String]) -> AppResult<()> {
    let mut json = false;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') && arg.len() > 1 {
            return Err(usage_error(format!("unknown option for list: {}", arg)));
        } else {
            return Err(usage_error("list takes no arguments"));
        }
    }
    let root = current_dir()?;
    let output = cmd_list(&root, json)?;
    print_stdout(&output)
}

fn cli_diff(args: &[String]) -> AppResult<()> {
    let mut json = false;
    let mut id: Option<u64> = None;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') && arg.len() > 1 {
            return Err(usage_error(format!("unknown option for diff: {}", arg)));
        } else if id.is_some() {
            return Err(usage_error("diff accepts exactly one snapshot id"));
        } else {
            id = Some(parse_id(arg)?);
        }
    }
    let id = id.ok_or_else(|| usage_error("diff requires a snapshot id"))?;
    let root = current_dir()?;
    let output = cmd_diff(&root, id, json)?;
    print_stdout(&output)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UndoMode {
    Plan,
    DryRun,
    Apply,
}

fn cli_undo(args: &[String]) -> AppResult<()> {
    let mut json = false;
    let mut dry_run = false;
    let mut yes = false;
    let mut id: Option<u64> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--dry-run" => dry_run = true,
            "--yes" => yes = true,
            value if value.starts_with('-') && value.len() > 1 => {
                return Err(usage_error(format!("unknown option for undo: {}", value)));
            }
            value => {
                if id.is_some() {
                    return Err(usage_error("undo accepts exactly one snapshot id"));
                }
                id = Some(parse_id(value)?);
            }
        }
    }
    if dry_run && yes {
        return Err(usage_error("--dry-run and --yes cannot be used together"));
    }
    let id = id.ok_or_else(|| usage_error("undo requires a snapshot id"))?;
    let mode = if yes {
        UndoMode::Apply
    } else if dry_run {
        UndoMode::DryRun
    } else {
        UndoMode::Plan
    };
    let root = current_dir()?;
    let output = cmd_undo(&root, id, mode, json)?;
    print_stdout(&output)
}

fn validate_label(label: &str) -> std::result::Result<(), String> {
    if label.trim().is_empty() {
        return Err("label must not be empty".to_string());
    }
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(format!(
            "label must be at most {} characters",
            MAX_LABEL_CHARS
        ));
    }
    if label.chars().any(|c| c.is_control()) {
        return Err("label must not contain control characters".to_string());
    }
    Ok(())
}

fn is_skipped_name(name: &str) -> bool {
    SKIP_NAMES
        .iter()
        .any(|skipped| name.eq_ignore_ascii_case(skipped))
}

fn validate_rel_path(path: &str) -> std::result::Result<(), String> {
    if path.is_empty() {
        return Err("path must not be empty".to_string());
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err("path must be relative and use forward slashes".to_string());
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err("path must not contain empty, '.' or '..' components".to_string());
        }
        if component.contains(':') {
            return Err("path must not contain ':'".to_string());
        }
        if component.chars().any(|c| c.is_control()) {
            return Err("path must not contain control characters".to_string());
        }
        if is_skipped_name(component) {
            return Err(format!(
                "path must not point inside an excluded directory ({})",
                component
            ));
        }
    }
    Ok(())
}

fn validate_hash(hash: &str) -> std::result::Result<(), String> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("hash must be 64 lowercase hexadecimal characters".to_string());
    }
    Ok(())
}

fn is_valid_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 20 {
        return false;
    }
    for index in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18] {
        if !bytes[index].is_ascii_digit() {
            return false;
        }
    }
    bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'Z'
}

fn rel_to_path(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for component in rel.split('/') {
        path.push(component);
    }
    path
}

fn snapshot_path(root: &Path, id: u64) -> PathBuf {
    root.join(APP_DIR)
        .join(SNAPSHOTS_DIR)
        .join(format!("{:08}.json", id))
}

fn object_path(root: &Path, hash: &str) -> std::result::Result<PathBuf, String> {
    validate_hash(hash)?;
    Ok(root
        .join(APP_DIR)
        .join(OBJECTS_DIR)
        .join(&hash[..2])
        .join(hash))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileEntry {
    hash: String,
    size: u64,
}

type FileMap = BTreeMap<String, FileEntry>;

#[derive(Debug)]
struct SnapshotMeta {
    id: u64,
    label: String,
    time: String,
    files: FileMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeKind {
    Restore,
    Overwrite,
    Delete,
}

impl ChangeKind {
    fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Restore => "restore",
            ChangeKind::Overwrite => "overwrite",
            ChangeKind::Delete => "delete",
        }
    }

    fn past_tense(self) -> &'static str {
        match self {
            ChangeKind::Restore => "restored",
            ChangeKind::Overwrite => "overwrote",
            ChangeKind::Delete => "deleted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    path: String,
    kind: ChangeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeltaKind {
    Added,
    Modified,
    Deleted,
}

impl DeltaKind {
    fn as_str(self) -> &'static str {
        match self {
            DeltaKind::Added => "added",
            DeltaKind::Modified => "modified",
            DeltaKind::Deleted => "deleted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Delta {
    path: String,
    kind: DeltaKind,
}

struct Capture {
    files: FileMap,
    unique_sources: BTreeMap<String, (String, u64)>,
}

struct CreatedSnapshot {
    meta: SnapshotMeta,
    deltas: Vec<Delta>,
    new_blobs: u64,
    reused_blobs: u64,
    previous_id: Option<u64>,
}

fn plan_undo(target: &FileMap, current: &FileMap) -> Vec<Change> {
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(target.keys());
    keys.extend(current.keys());
    let mut changes = Vec::new();
    for path in keys {
        match (target.get(path), current.get(path)) {
            (Some(_), None) => changes.push(Change {
                path: path.clone(),
                kind: ChangeKind::Restore,
            }),
            (Some(wanted), Some(have)) => {
                if wanted.hash != have.hash {
                    changes.push(Change {
                        path: path.clone(),
                        kind: ChangeKind::Overwrite,
                    });
                }
            }
            (None, Some(_)) => changes.push(Change {
                path: path.clone(),
                kind: ChangeKind::Delete,
            }),
            (None, None) => {}
        }
    }
    changes
}

fn diff_files(previous: &FileMap, next: &FileMap) -> Vec<Delta> {
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    keys.extend(previous.keys());
    keys.extend(next.keys());
    let mut deltas = Vec::new();
    for path in keys {
        match (previous.get(path), next.get(path)) {
            (None, Some(_)) => deltas.push(Delta {
                path: path.clone(),
                kind: DeltaKind::Added,
            }),
            (Some(before), Some(after)) => {
                if before.hash != after.hash {
                    deltas.push(Delta {
                        path: path.clone(),
                        kind: DeltaKind::Modified,
                    });
                }
            }
            (Some(_), None) => deltas.push(Delta {
                path: path.clone(),
                kind: DeltaKind::Deleted,
            }),
            (None, None) => {}
        }
    }
    deltas
}

fn delta_counts(deltas: &[Delta]) -> (usize, usize, usize) {
    let mut added = 0;
    let mut modified = 0;
    let mut deleted = 0;
    for delta in deltas {
        match delta.kind {
            DeltaKind::Added => added += 1,
            DeltaKind::Modified => modified += 1,
            DeltaKind::Deleted => deleted += 1,
        }
    }
    (added, modified, deleted)
}

fn change_counts(changes: &[Change]) -> (usize, usize, usize) {
    let mut restored = 0;
    let mut overwritten = 0;
    let mut deleted = 0;
    for change in changes {
        match change.kind {
            ChangeKind::Restore => restored += 1,
            ChangeKind::Overwrite => overwritten += 1,
            ChangeKind::Delete => deleted += 1,
        }
    }
    (restored, overwritten, deleted)
}

fn capture_working_tree(root: &Path) -> AppResult<Capture> {
    let mut capture = Capture {
        files: BTreeMap::new(),
        unique_sources: BTreeMap::new(),
    };
    walk_working_tree(root, "", &mut capture)?;
    Ok(capture)
}

fn walk_working_tree(dir: &Path, rel_dir: &str, capture: &mut Capture) -> AppResult<()> {
    let reader = fs::read_dir(dir).map_err(|e| {
        if rel_dir.is_empty() {
            failure(format!(
                "cannot read current directory: {}",
                describe_io(&e)
            ))
        } else {
            failure(format!(
                "cannot read directory {}: {}",
                json_string(rel_dir),
                describe_io(&e)
            ))
        }
    })?;
    let mut entries = Vec::new();
    for entry in reader {
        entries.push(entry.map_err(|e| {
            failure(format!(
                "cannot list directory {}: {}",
                if rel_dir.is_empty() { "." } else { rel_dir },
                describe_io(&e)
            ))
        })?);
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let file_type = entry.file_type().map_err(|e| {
            failure(format!(
                "cannot inspect an entry in {}: {}",
                if rel_dir.is_empty() { "." } else { rel_dir },
                describe_io(&e)
            ))
        })?;
        if file_type.is_symlink() {
            continue;
        }
        let name_os = entry.file_name();
        let name = match name_os.to_str() {
            Some(name) => name,
            None => {
                return Err(failure(format!(
                    "working tree contains a non-UTF-8 file name in {}",
                    if rel_dir.is_empty() { "." } else { rel_dir }
                )));
            }
        };
        if is_skipped_name(name) {
            continue;
        }
        // Names that snapshot metadata cannot represent (for example, names
        // containing a backslash, a colon, or a control character) would make
        // the stored snapshot unreadable, so refuse them before storing anything.
        if let Err(reason) = validate_rel_path(name) {
            return Err(failure(format!(
                "working tree contains an unsupported name {} in {}: {}",
                json_string(name),
                if rel_dir.is_empty() { "." } else { rel_dir },
                reason
            )));
        }
        let rel = if rel_dir.is_empty() {
            name.to_string()
        } else {
            format!("{}/{}", rel_dir, name)
        };
        let path = entry.path();
        if file_type.is_dir() {
            walk_working_tree(&path, &rel, capture)?;
        } else if file_type.is_file() {
            let bytes = fs::read(&path)
                .map_err(|e| failure(format!("failed to read {}: {}", rel, describe_io(&e))))?;
            let hash = sha256_hex(&bytes);
            let size = bytes.len() as u64;
            capture.files.insert(
                rel.clone(),
                FileEntry {
                    hash: hash.clone(),
                    size,
                },
            );
            capture
                .unique_sources
                .entry(hash)
                .or_insert_with(|| (rel, size));
        }
        // Symbolic links and special files are deliberately ignored.
    }
    Ok(())
}

fn ensure_object_blobs(root: &Path, capture: &Capture) -> AppResult<(u64, u64)> {
    let mut new_blobs = 0;
    let mut reused_blobs = 0;
    for (hash, (source_rel, size)) in &capture.unique_sources {
        let object = object_path(root, hash).map_err(|reason| corrupt(reason))?;
        match fs::symlink_metadata(&object) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() {
                    return Err(corrupt(format!(
                        "object store is corrupt: object {} is not a regular file",
                        hash
                    )));
                }
                read_verified_object(root, hash, *size).map_err(|reason| {
                    corrupt(format!("object store is corrupt: {}", reason))
                })?;
                reused_blobs += 1;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let source = rel_to_path(root, source_rel);
                let bytes = fs::read(&source).map_err(|e| {
                    failure(format!(
                        "failed to read {}: {}",
                        source_rel,
                        describe_io(&e)
                    ))
                })?;
                if bytes.len() as u64 != *size || sha256_hex(&bytes) != *hash {
                    return Err(failure(format!(
                        "file changed while creating the snapshot: {}; run the command again",
                        source_rel
                    )));
                }
                write_atomic(root, &object, &bytes).map_err(|reason| {
                    failure(format!("failed to store object {}: {}", hash, reason))
                })?;
                new_blobs += 1;
            }
            Err(e) => {
                return Err(failure(format!(
                    "cannot inspect object {}: {}",
                    hash,
                    describe_io(&e)
                )));
            }
        }
    }
    Ok((new_blobs, reused_blobs))
}

fn read_verified_object(
    root: &Path,
    hash: &str,
    expected_size: u64,
) -> std::result::Result<Vec<u8>, String> {
    let path = object_path(root, hash)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!("missing object {}", hash));
        }
        Err(e) => {
            return Err(format!(
                "cannot inspect object {}: {}",
                hash,
                describe_io(&e)
            ))
        }
    };
    if !metadata.file_type().is_file() {
        return Err(format!("object {} is not a regular file", hash));
    }
    let bytes =
        fs::read(&path).map_err(|e| format!("cannot read object {}: {}", hash, describe_io(&e)))?;
    if bytes.len() as u64 != expected_size {
        return Err(format!("object {} has the wrong size", hash));
    }
    if sha256_hex(&bytes) != hash {
        return Err(format!("object {} fails SHA-256 verification", hash));
    }
    Ok(bytes)
}

fn validate_snapshot_blobs(root: &Path, meta: &SnapshotMeta) -> AppResult<()> {
    let mut seen: BTreeMap<&str, u64> = BTreeMap::new();
    for (path, entry) in &meta.files {
        if let Some(previous_size) = seen.get(entry.hash.as_str()) {
            if *previous_size != entry.size {
                return Err(corrupt_snapshot(
                    meta.id,
                    format!(
                        "object {} is referenced with conflicting sizes (at {})",
                        entry.hash,
                        json_string(path)
                    ),
                ));
            }
            continue;
        }
        read_verified_object(root, &entry.hash, entry.size).map_err(|reason| {
            corrupt_snapshot(
                meta.id,
                format!("{} (referenced by {})", reason, json_string(path)),
            )
        })?;
        seen.insert(entry.hash.as_str(), entry.size);
    }
    Ok(())
}

fn create_snapshot(root: &Path, label: &str) -> AppResult<CreatedSnapshot> {
    validate_label(label).map_err(|reason| usage_error(format!("invalid label: {}", reason)))?;

    // Reserve ids from the snapshot directory listing alone. A snapshot whose
    // metadata is corrupt keeps its id, but does not block creating a new one.
    let existing_ids = list_snapshot_ids(root)?;
    let next_id = match existing_ids.last() {
        Some(id) => id
            .checked_add(1)
            .ok_or_else(|| failure("snapshot id space is exhausted"))?,
        None => 1,
    };

    // Compute the delta against the newest earlier snapshot whose metadata
    // still loads. A corrupt snapshot only affects commands that target it.
    let mut previous: Option<SnapshotMeta> = None;
    for id in existing_ids.iter().rev() {
        if let Ok(meta) = load_snapshot_existing(root, *id) {
            previous = Some(meta);
            break;
        }
    }
    let previous_id = previous.as_ref().map(|meta| meta.id);

    let capture = capture_working_tree(root)?;
    let (new_blobs, reused_blobs) = ensure_object_blobs(root, &capture)?;
    let meta = SnapshotMeta {
        id: next_id,
        label: label.to_string(),
        time: now_rfc3339(),
        files: capture.files,
    };
    write_snapshot(root, &meta)?;

    let empty = FileMap::new();
    let previous_files = previous
        .as_ref()
        .map(|item| &item.files)
        .unwrap_or(&empty);
    let deltas = diff_files(previous_files, &meta.files);
    Ok(CreatedSnapshot {
        meta,
        deltas,
        new_blobs,
        reused_blobs,
        previous_id,
    })
}

fn write_snapshot(root: &Path, meta: &SnapshotMeta) -> AppResult<()> {
    let path = snapshot_path(root, meta.id);
    if fs::symlink_metadata(&path).is_ok() {
        return Err(failure(format!("snapshot #{} already exists", meta.id)));
    }
    let text = snapshot_to_json(meta);
    write_atomic(root, &path, text.as_bytes()).map_err(|reason| {
        failure(format!(
            "failed to store snapshot #{}: {}",
            meta.id, reason
        ))
    })
}

fn write_atomic(root: &Path, destination: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    let tmp_dir = root.join(APP_DIR).join(TMP_DIR);
    fs::create_dir_all(&tmp_dir).map_err(|e| {
        format!(
            "cannot create temporary storage directory: {}",
            describe_io(&e)
        )
    })?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create destination directory: {}", describe_io(&e)))?;
    }
    let sequence = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let temporary = tmp_dir.join(format!("{}-{}.tmp", process::id(), sequence));

    let write_result = (|| -> io::Result<()> {
        let mut file = File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(format!("cannot write temporary file: {}", describe_io(&e)));
    }
    if let Err(e) = fs::rename(&temporary, destination) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("cannot move file into place: {}", describe_io(&e)));
    }
    Ok(())
}

fn list_snapshot_ids(root: &Path) -> AppResult<Vec<u64>> {
    let directory = root.join(APP_DIR).join(SNAPSHOTS_DIR);
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(corrupt(format!(
                "cannot inspect snapshot directory: {}",
                describe_io(&e)
            )));
        }
    };
    if !metadata.file_type().is_dir() {
        return Err(corrupt("snapshot directory is not a directory"));
    }
    let reader = fs::read_dir(&directory)
        .map_err(|e| corrupt(format!("cannot read snapshot directory: {}", describe_io(&e))))?;
    let mut ids = Vec::new();
    for entry in reader {
        let entry = entry
            .map_err(|e| corrupt(format!("cannot list snapshot directory: {}", describe_io(&e))))?;
        let file_type = entry.file_type().map_err(|e| {
            corrupt(format!(
                "cannot inspect snapshot directory entry: {}",
                describe_io(&e)
            ))
        })?;
        let name_os = entry.file_name();
        let name = name_os
            .to_str()
            .ok_or_else(|| corrupt("snapshot store contains a non-UTF-8 file name"))?;
        if !name.ends_with(".json") {
            continue;
        }
        if !file_type.is_file() {
            return Err(corrupt(format!(
                "snapshot store entry {} is not a regular file",
                name
            )));
        }
        let stem = &name[..name.len() - 5];
        let id: u64 = stem
            .parse()
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(|| corrupt(format!("invalid snapshot file name: {}", name)))?;
        if name != format!("{:08}.json", id) {
            return Err(corrupt(format!(
                "non-canonical snapshot file name: {}",
                name
            )));
        }
        ids.push(id);
    }
    ids.sort_unstable();
    Ok(ids)
}

fn load_snapshot_existing(root: &Path, id: u64) -> AppResult<SnapshotMeta> {
    let path = snapshot_path(root, id);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(corrupt_snapshot(id, "snapshot file is missing"));
        }
        Err(e) => {
            return Err(corrupt_snapshot(
                id,
                format!("snapshot file cannot be read: {}", describe_io(&e)),
            ));
        }
    };
    parse_snapshot(&text, id).map_err(|reason| corrupt_snapshot(id, reason))
}

fn load_all_snapshots(root: &Path) -> AppResult<Vec<SnapshotMeta>> {
    let ids = list_snapshot_ids(root)?;
    let mut snapshots = Vec::with_capacity(ids.len());
    for id in ids {
        snapshots.push(load_snapshot_existing(root, id)?);
    }
    Ok(snapshots)
}

fn load_snapshot_for_command(root: &Path, id: u64) -> AppResult<SnapshotMeta> {
    let ids = list_snapshot_ids(root)?;
    if !ids.contains(&id) {
        return Err(usage_error(format!("unknown snapshot id: {}", id)));
    }
    load_snapshot_existing(root, id)
}

fn parse_snapshot(text: &str, expected_id: u64) -> std::result::Result<SnapshotMeta, String> {
    let value = parse_json(text)?;
    let object = json_object(&value, "snapshot metadata")?;
    reject_unknown_keys(
        object,
        &["version", "id", "label", "time", "files"],
        "snapshot metadata",
    )?;

    let version = json_u64(object, "version", "snapshot metadata")?;
    if version != FORMAT_VERSION {
        return Err(format!("unsupported format version {}", version));
    }
    let id = json_u64(object, "id", "snapshot metadata")?;
    if id != expected_id {
        return Err(format!(
            "metadata id {} does not match the file name id {}",
            id, expected_id
        ));
    }
    let label = json_str(object, "label", "snapshot metadata")?.to_string();
    validate_label(&label)?;
    let time = json_str(object, "time", "snapshot metadata")?.to_string();
    if !is_valid_timestamp(&time) {
        return Err(format!("invalid timestamp: {}", time));
    }
    let files_value = json_get(object, "files", "snapshot metadata")?;
    let file_items = match files_value {
        Json::Arr(items) => items,
        _ => return Err("snapshot metadata field \"files\" must be an array".to_string()),
    };

    let mut files = FileMap::new();
    for (index, item) in file_items.iter().enumerate() {
        let context = format!("file entry {}", index + 1);
        let entry_object = json_object(item, &context)?;
        reject_unknown_keys(entry_object, &["path", "hash", "size"], &context)?;
        let path = json_str(entry_object, "path", &context)?.to_string();
        validate_rel_path(&path).map_err(|reason| format!("{} has an invalid path: {}", context, reason))?;
        let hash = json_str(entry_object, "hash", &context)?.to_string();
        validate_hash(&hash).map_err(|reason| format!("{} has an invalid hash: {}", context, reason))?;
        let size = json_u64(entry_object, "size", &context)?;
        if files
            .insert(path.clone(), FileEntry { hash, size })
            .is_some()
        {
            return Err(format!("duplicate file path in snapshot: {}", path));
        }
    }

    for path in files.keys() {
        let mut prefix = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for component in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            if files.contains_key(&prefix) {
                return Err(format!(
                    "file path {} is nested under another file path {}",
                    json_string(path),
                    json_string(&prefix)
                ));
            }
        }
    }

    Ok(SnapshotMeta {
        id,
        label,
        time,
        files,
    })
}

fn snapshot_to_json(meta: &SnapshotMeta) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"version\": {},", FORMAT_VERSION);
    let _ = writeln!(out, "  \"id\": {},", meta.id);
    let _ = writeln!(out, "  \"label\": {},", json_string(&meta.label));
    let _ = writeln!(out, "  \"time\": {},", json_string(&meta.time));
    if meta.files.is_empty() {
        out.push_str("  \"files\": []\n");
    } else {
        out.push_str("  \"files\": [\n");
        let count = meta.files.len();
        for (index, (path, entry)) in meta.files.iter().enumerate() {
            let comma = if index + 1 < count { "," } else { "" };
            let _ = writeln!(
                out,
                "    {{\"path\": {}, \"hash\": {}, \"size\": {}}}{}",
                json_string(path),
                json_string(&entry.hash),
                entry.size,
                comma
            );
        }
        out.push_str("  ]\n");
    }
    out.push_str("}\n");
    out
}

fn now_rfc3339() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_epoch_utc(seconds)
}

fn format_epoch_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let second_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = second_of_day / 3_600;
    let minute = (second_of_day % 3_600) / 60;
    let second = second_of_day % 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hour, minute, second
    )
}

// Converts days since 1970-01-01 to a proleptic Gregorian (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (
        year + if month <= 2 { 1 } else { 0 },
        month as u32,
        day as u32,
    )
}

fn cmd_snap(root: &Path, label: &str, json: bool) -> AppResult<String> {
    let created = create_snapshot(root, label)?;
    if json {
        return Ok(format!(
            "{}\n",
            snapshot_record_delta_json(&created.meta, &created.deltas, "snapshot")
        ));
    }
    Ok(human_snap(&created))
}

fn human_snap(created: &CreatedSnapshot) -> String {
    let meta = &created.meta;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Snapshot #{} created: {}",
        meta.id,
        json_string(&meta.label)
    );
    let _ = writeln!(out, "  time:    {}", meta.time);
    let _ = writeln!(out, "  files:   {} tracked in snapshot", meta.files.len());
    let (added, modified, deleted) = delta_counts(&created.deltas);
    match created.previous_id {
        Some(previous_id) => {
            let _ = writeln!(
                out,
                "  changes: {} added, {} modified, {} deleted since snapshot #{}",
                added, modified, deleted, previous_id
            );
        }
        None => {
            let _ = writeln!(
                out,
                "  changes: {} added, 0 modified, 0 deleted (initial snapshot; empty baseline)",
                added
            );
        }
    }
    let _ = writeln!(
        out,
        "  blobs:   {} new, {} reused (SHA-256 content-addressed in {}/)",
        created.new_blobs, created.reused_blobs, APP_DIR
    );
    out
}

fn cmd_list(root: &Path, json: bool) -> AppResult<String> {
    let snapshots = load_all_snapshots(root)?;
    let mut previous = FileMap::new();
    let mut rows: Vec<(SnapshotMeta, Vec<Delta>)> = Vec::with_capacity(snapshots.len());
    for meta in snapshots {
        let deltas = diff_files(&previous, &meta.files);
        previous = meta.files.clone();
        rows.push((meta, deltas));
    }

    if json {
        let records: Vec<String> = rows
            .iter()
            .map(|(meta, deltas)| snapshot_record_delta_json(meta, deltas, "list"))
            .collect();
        return Ok(format!("[{}]\n", records.join(",")));
    }

    if rows.is_empty() {
        return Ok("No snapshots.\n".to_string());
    }

    let id_width = rows
        .iter()
        .map(|(meta, _)| meta.id.to_string().len())
        .max()
        .unwrap_or(0)
        .max(2);
    let count_width = rows
        .iter()
        .map(|(_, deltas)| deltas.len().to_string().len())
        .max()
        .unwrap_or(0)
        .max(7);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<id_width$}  {:<20}  {:<count_width$}  {}",
        "ID", "TIME", "CHANGED", "LABEL",
        id_width = id_width,
        count_width = count_width
    );
    for (meta, deltas) in &rows {
        let _ = writeln!(
            out,
            "{:<id_width$}  {:<20}  {:<count_width$}  {}",
            meta.id,
            meta.time,
            deltas.len(),
            meta.label,
            id_width = id_width,
            count_width = count_width
        );
    }
    Ok(out)
}

fn cmd_diff(root: &Path, id: u64, json: bool) -> AppResult<String> {
    let meta = load_snapshot_for_command(root, id)?;
    validate_snapshot_blobs(root, &meta)?;
    let capture = capture_working_tree(root)?;
    let changes = plan_undo(&meta.files, &capture.files);
    if json {
        return Ok(format!(
            "{}\n",
            snapshot_record_change_json(&meta, &changes, "diff")
        ));
    }
    Ok(human_diff(&meta, &changes))
}

fn write_change_lines(out: &mut String, changes: &[Change]) {
    for change in changes {
        let detail = match change.kind {
            ChangeKind::Restore => "missing in working tree; would restore",
            ChangeKind::Overwrite => "current content differs; would overwrite",
            ChangeKind::Delete => "not in snapshot; would delete",
        };
        let _ = writeln!(
            out,
            "  {:<9}  {}  ({})",
            change.kind.as_str(),
            change.path,
            detail
        );
    }
}

fn human_diff(meta: &SnapshotMeta, changes: &[Change]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Diff for snapshot #{}: {} ({})",
        meta.id,
        json_string(&meta.label),
        meta.time
    );
    if changes.is_empty() {
        out.push_str("No differences: the working tree matches this snapshot.\n");
        out.push_str("This command is read-only.\n");
        return out;
    }
    out.push_str("Changes needed to make the working tree match the snapshot:\n");
    write_change_lines(&mut out, changes);
    let _ = writeln!(
        out,
        "{} file(s) differ. This command is read-only.",
        changes.len()
    );
    out
}

fn human_undo_plan(meta: &SnapshotMeta, changes: &[Change], mode: UndoMode) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Undo plan for snapshot #{}: {} ({})",
        meta.id,
        json_string(&meta.label),
        meta.time
    );
    if changes.is_empty() {
        out.push_str("No changes needed: the working tree already matches this snapshot.\n");
        out.push_str(match mode {
            UndoMode::DryRun => "Dry run: no files were modified.\n",
            _ => "Plan only: no files were modified.\n",
        });
        return out;
    }
    write_change_lines(&mut out, changes);
    let (restored, overwritten, deleted) = change_counts(changes);
    let _ = writeln!(
        out,
        "Summary: {} file(s) would change ({} restored, {} overwritten, {} deleted).",
        changes.len(),
        restored,
        overwritten,
        deleted
    );
    out.push_str(match mode {
        UndoMode::DryRun => "Dry run: no files were modified.\n",
        _ => "Plan only: no files were modified. Re-run with --yes to apply this undo.\n",
    });
    out
}

fn human_undo_applied(meta: &SnapshotMeta, changes: &[Change], safety: &SnapshotMeta) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Safety snapshot #{} created: {}",
        safety.id,
        json_string(&safety.label)
    );
    let _ = writeln!(
        out,
        "Undo snapshot #{}: {} ({})",
        meta.id,
        json_string(&meta.label),
        meta.time
    );
    if changes.is_empty() {
        out.push_str("No files needed to be restored; the working tree already matched the snapshot.\n");
        return out;
    }
    for change in changes {
        let _ = writeln!(
            out,
            "  {:<10}  {}",
            change.kind.past_tense(),
            change.path
        );
    }
    let (restored, overwritten, deleted) = change_counts(changes);
    let _ = writeln!(
        out,
        "Undo complete: {} file(s) changed ({} restored, {} overwritten, {} deleted).",
        changes.len(),
        restored,
        overwritten,
        deleted
    );
    let _ = writeln!(
        out,
        "To reverse this undo: undostack undo {} --yes",
        safety.id
    );
    out
}

fn cmd_undo(root: &Path, id: u64, mode: UndoMode, json: bool) -> AppResult<String> {
    let meta = load_snapshot_for_command(root, id)?;
    validate_snapshot_blobs(root, &meta)?;
    let capture = capture_working_tree(root)?;
    let initial_plan = plan_undo(&meta.files, &capture.files);

    match mode {
        UndoMode::Plan | UndoMode::DryRun => {
            let action = match mode {
                UndoMode::Plan => "plan",
                UndoMode::DryRun => "dry-run",
                UndoMode::Apply => unreachable!(),
            };
            if json {
                Ok(format!(
                    "{}\n",
                    snapshot_record_change_json(&meta, &initial_plan, action)
                ))
            } else {
                Ok(human_undo_plan(&meta, &initial_plan, mode))
            }
        }
        UndoMode::Apply => {
            if initial_plan.is_empty() {
                if json {
                    return Ok(format!(
                        "{}\n",
                        snapshot_record_change_json(&meta, &initial_plan, "undo")
                    ));
                }
                let mut out = String::new();
                let _ = writeln!(
                    out,
                    "Nothing to undo: the working tree already matches snapshot #{} ({}).",
                    meta.id,
                    json_string(&meta.label)
                );
                out.push_str("No files were modified; no safety snapshot was needed.\n");
                return Ok(out);
            }

            // Fail before creating a safety snapshot if a path conflict blocks the restore.
            check_apply_conflicts(root, &meta.files, &initial_plan)?;

            let label = format!("auto: before undo #{}", meta.id);
            let safety = create_snapshot(root, &label)?;
            let plan = plan_undo(&meta.files, &safety.meta.files);
            if let Err(error) = apply_plan(root, &meta, &plan) {
                return Err(failure(format!(
                    "undo failed after safety snapshot #{} was created; the working tree may be partially changed: {}. Recovery: run `undostack undo {} --yes`.",
                    safety.meta.id,
                    error.message(),
                    safety.meta.id
                )));
            }

            if json {
                Ok(format!(
                    "{}\n",
                    snapshot_record_change_json(&meta, &plan, "undo")
                ))
            } else {
                Ok(human_undo_applied(&meta, &plan, &safety.meta))
            }
        }
    }
}

struct Preflight {
    dirs_to_clear: BTreeSet<String>,
}

// Reports whether paths under root are resolved case-insensitively, as on
// default Windows and macOS volumes. It compares lookups of the same directory
// under two spellings and writes nothing.
fn filesystem_is_case_insensitive(root: &Path) -> bool {
    let lower = root.join(APP_DIR);
    let upper = root.join(APP_DIR.to_ascii_uppercase());
    match (fs::canonicalize(&lower), fs::canonicalize(&upper)) {
        (Ok(left), Ok(right)) => left == right,
        _ => cfg!(any(windows, target_os = "macos")),
    }
}

fn check_apply_conflicts(
    root: &Path,
    target: &FileMap,
    plan: &[Change],
) -> AppResult<Preflight> {
    let delete_set: BTreeSet<&str> = plan
        .iter()
        .filter(|change| change.kind == ChangeKind::Delete)
        .map(|change| change.path.as_str())
        .collect();
    let mut dirs_to_clear = BTreeSet::new();

    // On a case-insensitive filesystem, two paths that differ only by letter
    // case name the same file or directory. Restoring the target would then
    // silently overwrite one with the other, so refuse before writing anything.
    // Every path in the target is checked, including files that already match
    // the working tree and therefore need no change in the plan.
    if filesystem_is_case_insensitive(root) {
        let mut seen: BTreeMap<String, String> = BTreeMap::new();
        for path in target.keys() {
            let parts: Vec<&str> = path.split('/').collect();
            let mut exact = String::new();
            for (index, component) in parts.iter().enumerate() {
                if index > 0 {
                    exact.push('/');
                }
                exact.push_str(component);
                let folded = exact.to_lowercase();
                match seen.get(&folded) {
                    Some(previous) if *previous != exact => {
                        return Err(failure(format!(
                            "cannot apply the plan: {} and {} collide on a case-insensitive filesystem",
                            json_string(previous),
                            json_string(&exact)
                        )));
                    }
                    Some(_) => {}
                    None => {
                        seen.insert(folded, exact.clone());
                    }
                }
            }
        }
    }

    for change in plan
        .iter()
        .filter(|change| matches!(change.kind, ChangeKind::Restore | ChangeKind::Overwrite))
    {
        let parts: Vec<&str> = change.path.split('/').collect();
        let mut prefix = String::new();
        for component in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            let path = rel_to_path(root, &prefix);
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    let file_type = metadata.file_type();
                    if file_type.is_symlink() {
                        return Err(failure(format!(
                            "cannot restore {}: {} is a symbolic link",
                            json_string(&change.path),
                            json_string(&prefix)
                        )));
                    }
                    if file_type.is_dir() {
                        continue;
                    }
                    if file_type.is_file() {
                        if delete_set.contains(prefix.as_str()) {
                            continue;
                        }
                        return Err(failure(format!(
                            "cannot restore {}: existing file {} blocks a parent directory",
                            json_string(&change.path),
                            json_string(&prefix)
                        )));
                    }
                    return Err(failure(format!(
                        "cannot restore {}: {} is not a regular file or directory",
                        json_string(&change.path),
                        json_string(&prefix)
                    )));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => {
                    return Err(failure(format!(
                        "cannot inspect a parent of {}: {}",
                        json_string(&change.path),
                        describe_io(&e)
                    )));
                }
            }
        }

        let destination = rel_to_path(root, &change.path);
        match fs::symlink_metadata(&destination) {
            Ok(metadata) => {
                let file_type = metadata.file_type();
                if file_type.is_symlink() {
                    return Err(failure(format!(
                        "cannot restore {}: a symbolic link is in the way",
                        json_string(&change.path)
                    )));
                }
                if file_type.is_dir() {
                    if change.kind == ChangeKind::Overwrite {
                        return Err(failure(format!(
                            "cannot overwrite {}: a directory is in the way",
                            json_string(&change.path)
                        )));
                    }
                    if !directory_can_be_cleared(root, &change.path, &delete_set)? {
                        return Err(failure(format!(
                            "cannot restore {}: a directory is in the way and contains entries not scheduled for deletion",
                            json_string(&change.path)
                        )));
                    }
                    dirs_to_clear.insert(change.path.clone());
                } else if !file_type.is_file() {
                    return Err(failure(format!(
                        "cannot restore {}: destination is not a regular file",
                        json_string(&change.path)
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(failure(format!(
                    "cannot inspect destination {}: {}",
                    json_string(&change.path),
                    describe_io(&e)
                )));
            }
        }
    }

    Ok(Preflight { dirs_to_clear })
}

fn directory_can_be_cleared(
    root: &Path,
    rel: &str,
    delete_set: &BTreeSet<&str>,
) -> AppResult<bool> {
    let directory = rel_to_path(root, rel);
    let reader = fs::read_dir(&directory).map_err(|e| {
        failure(format!(
            "cannot inspect directory {}: {}",
            json_string(rel),
            describe_io(&e)
        ))
    })?;
    for entry in reader {
        let entry = entry.map_err(|e| {
            failure(format!(
                "cannot list directory {}: {}",
                json_string(rel),
                describe_io(&e)
            ))
        })?;
        let file_type = entry.file_type().map_err(|e| {
            failure(format!(
                "cannot inspect an entry in {}: {}",
                json_string(rel),
                describe_io(&e)
            ))
        })?;
        if file_type.is_symlink() {
            return Ok(false);
        }
        let name_os = entry.file_name();
        let name = match name_os.to_str() {
            Some(name) => name,
            None => return Ok(false),
        };
        if is_skipped_name(name) {
            return Ok(false);
        }
        let child_rel = format!("{}/{}", rel, name);
        if file_type.is_dir() {
            if !directory_can_be_cleared(root, &child_rel, delete_set)? {
                return Ok(false);
            }
        } else if file_type.is_file() {
            if !delete_set.contains(child_rel.as_str()) {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }
    Ok(true)
}

fn apply_plan(root: &Path, meta: &SnapshotMeta, plan: &[Change]) -> AppResult<()> {
    let preflight = check_apply_conflicts(root, &meta.files, plan)?;

    for change in plan
        .iter()
        .filter(|change| change.kind == ChangeKind::Delete)
    {
        let destination = rel_to_path(root, &change.path);
        fs::remove_file(&destination).map_err(|e| {
            failure(format!(
                "failed to delete {}: {}",
                json_string(&change.path),
                describe_io(&e)
            ))
        })?;
        prune_empty_parents(root, &change.path);
    }

    for rel in &preflight.dirs_to_clear {
        let directory = rel_to_path(root, rel);
        match fs::remove_dir_all(&directory) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(failure(format!(
                    "failed to clear directory {}: {}",
                    json_string(rel),
                    describe_io(&e)
                )));
            }
        }
    }

    for change in plan
        .iter()
        .filter(|change| change.kind != ChangeKind::Delete)
    {
        let entry = meta.files.get(&change.path).ok_or_else(|| {
            failure(format!(
                "internal error: {} is missing from snapshot #{}",
                json_string(&change.path),
                meta.id
            ))
        })?;
        let bytes = read_verified_object(root, &entry.hash, entry.size).map_err(|reason| {
            corrupt_snapshot(
                meta.id,
                format!("{} (referenced by {})", reason, json_string(&change.path)),
            )
        })?;
        let destination = rel_to_path(root, &change.path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                failure(format!(
                    "failed to create a parent directory for {}: {}",
                    json_string(&change.path),
                    describe_io(&e)
                ))
            })?;
        }
        write_atomic(root, &destination, &bytes).map_err(|reason| {
            failure(format!("failed to write {}: {}", json_string(&change.path), reason))
        })?;
    }
    Ok(())
}

fn prune_empty_parents(root: &Path, rel: &str) {
    let mut parts: Vec<&str> = rel.split('/').collect();
    parts.pop();
    while !parts.is_empty() {
        let mut directory = root.to_path_buf();
        for part in &parts {
            directory.push(part);
        }
        if fs::remove_dir(&directory).is_ok() {
            parts.pop();
        } else {
            break;
        }
    }
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn delta_array_json(deltas: &[Delta]) -> String {
    let mut out = String::from("[");
    for (index, delta) in deltas.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"path\":{},\"status\":{}}}",
            json_string(&delta.path),
            json_string(delta.kind.as_str())
        );
    }
    out.push(']');
    out
}

fn change_array_json(changes: &[Change]) -> String {
    let mut out = String::from("[");
    for (index, change) in changes.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"path\":{},\"status\":{}}}",
            json_string(&change.path),
            json_string(change.kind.as_str())
        );
    }
    out.push(']');
    out
}

fn snapshot_record_delta_json(meta: &SnapshotMeta, deltas: &[Delta], action: &str) -> String {
    format!(
        "{{\"id\":{},\"label\":{},\"time\":{},\"files_changed\":{},\"action\":{}}}",
        meta.id,
        json_string(&meta.label),
        json_string(&meta.time),
        delta_array_json(deltas),
        json_string(action)
    )
}

fn snapshot_record_change_json(meta: &SnapshotMeta, changes: &[Change], action: &str) -> String {
    format!(
        "{{\"id\":{},\"label\":{},\"time\":{},\"files_changed\":{},\"action\":{}}}",
        meta.id,
        json_string(&meta.label),
        json_string(&meta.time),
        change_array_json(changes),
        json_string(action)
    )
}

#[derive(Debug)]
enum Json {
    Null,
    Bool,
    Num(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

fn parse_json(text: &str) -> std::result::Result<Json, String> {
    JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
        depth: 0,
    }
    .parse()
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(mut self) -> std::result::Result<Json, String> {
        self.skip_whitespace();
        let value = self.parse_value()?;
        self.skip_whitespace();
        if self.pos != self.bytes.len() {
            return Err("unexpected trailing characters after JSON value".to_string());
        }
        Ok(value)
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\n' | b'\r' | b'\t')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn parse_value(&mut self) -> std::result::Result<Json, String> {
        if self.depth >= 32 {
            return Err("JSON nesting is too deep".to_string());
        }
        match self
            .peek()
            .ok_or_else(|| "unexpected end of JSON".to_string())?
        {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => Ok(Json::Str(self.parse_string()?)),
            b't' => {
                self.parse_literal("true")?;
                Ok(Json::Bool)
            }
            b'f' => {
                self.parse_literal("false")?;
                Ok(Json::Bool)
            }
            b'n' => {
                self.parse_literal("null")?;
                Ok(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err("unexpected character in JSON".to_string()),
        }
    }

    fn parse_literal(&mut self, literal: &str) -> std::result::Result<(), String> {
        let bytes = literal.as_bytes();
        if self.bytes.get(self.pos..self.pos + bytes.len()) == Some(bytes) {
            self.pos += bytes.len();
            Ok(())
        } else {
            Err(format!("expected '{}'", literal))
        }
    }

    fn parse_object(&mut self) -> std::result::Result<Json, String> {
        if self.bump() != Some(b'{') {
            return Err("expected '{'".to_string());
        }
        self.depth += 1;
        let result = self.parse_object_body();
        self.depth -= 1;
        result
    }

    fn parse_object_body(&mut self) -> std::result::Result<Json, String> {
        let mut map = BTreeMap::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(map));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err("expected a string key in JSON object".to_string());
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.bump() != Some(b':') {
                return Err("expected ':' after object key".to_string());
            }
            self.skip_whitespace();
            let value = self.parse_value()?;
            if map.insert(key.clone(), value).is_some() {
                return Err(format!("duplicate key in JSON object: {}", key));
            }
            self.skip_whitespace();
            match self.bump() {
                Some(b',') => {
                    self.skip_whitespace();
                    if self.peek() == Some(b'}') {
                        return Err("trailing comma in JSON object".to_string());
                    }
                }
                Some(b'}') => break,
                Some(_) => return Err("expected ',' or '}' in JSON object".to_string()),
                None => return Err("unterminated JSON object".to_string()),
            }
        }
        Ok(Json::Obj(map))
    }

    fn parse_array(&mut self) -> std::result::Result<Json, String> {
        if self.bump() != Some(b'[') {
            return Err("expected '['".to_string());
        }
        self.depth += 1;
        let result = self.parse_array_body();
        self.depth -= 1;
        result
    }

    fn parse_array_body(&mut self) -> std::result::Result<Json, String> {
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_whitespace();
            items.push(self.parse_value()?);
            self.skip_whitespace();
            match self.bump() {
                Some(b',') => {
                    self.skip_whitespace();
                    if self.peek() == Some(b']') {
                        return Err("trailing comma in JSON array".to_string());
                    }
                }
                Some(b']') => break,
                Some(_) => return Err("expected ',' or ']' in JSON array".to_string()),
                None => return Err("unterminated JSON array".to_string()),
            }
        }
        Ok(Json::Arr(items))
    }

    fn parse_number(&mut self) -> std::result::Result<Json, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err("leading zeros are not allowed in JSON numbers".to_string());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid JSON number".to_string()),
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err("only integer JSON numbers are supported".to_string());
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid JSON number".to_string())?;
        let number: i64 = text
            .parse()
            .map_err(|_| "JSON integer is out of range".to_string())?;
        Ok(Json::Num(number))
    }

    fn parse_string(&mut self) -> std::result::Result<String, String> {
        if self.bump() != Some(b'"') {
            return Err("expected a JSON string".to_string());
        }
        let mut output: Vec<u8> = Vec::new();
        loop {
            let byte = self
                .bump()
                .ok_or_else(|| "unterminated JSON string".to_string())?;
            match byte {
                b'"' => break,
                b'\\' => {
                    let escape = self
                        .bump()
                        .ok_or_else(|| "unterminated JSON escape".to_string())?;
                    match escape {
                        b'"' => output.push(b'"'),
                        b'\\' => output.push(b'\\'),
                        b'/' => output.push(b'/'),
                        b'b' => output.push(0x08),
                        b'f' => output.push(0x0c),
                        b'n' => output.push(b'\n'),
                        b'r' => output.push(b'\r'),
                        b't' => output.push(b'\t'),
                        b'u' => {
                            let first = self.parse_hex4()?;
                            let scalar = if (0xD800..=0xDBFF).contains(&first) {
                                if self.bump() != Some(b'\\') || self.bump() != Some(b'u') {
                                    return Err(
                                        "unpaired high surrogate in JSON string".to_string()
                                    );
                                }
                                let second = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err(
                                        "invalid low surrogate in JSON string".to_string()
                                    );
                                }
                                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err("unpaired low surrogate in JSON string".to_string());
                            } else {
                                first
                            };
                            let character = char::from_u32(scalar)
                                .ok_or_else(|| "invalid Unicode scalar in JSON".to_string())?;
                            let mut buffer = [0u8; 4];
                            output.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => return Err("unknown escape sequence in JSON string".to_string()),
                    }
                }
                0x00..=0x1f => {
                    return Err("raw control character in JSON string".to_string());
                }
                other => output.push(other),
            }
        }
        String::from_utf8(output).map_err(|_| "invalid UTF-8 in JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> std::result::Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("short Unicode escape in JSON string".to_string());
        }
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            let digit = match byte {
                b'0'..=b'9' => (byte - b'0') as u32,
                b'a'..=b'f' => (byte - b'a' + 10) as u32,
                b'A'..=b'F' => (byte - b'A' + 10) as u32,
                _ => return Err("invalid Unicode escape in JSON string".to_string()),
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }
}

fn json_object<'a>(
    value: &'a Json,
    context: &str,
) -> std::result::Result<&'a BTreeMap<String, Json>, String> {
    match value {
        Json::Obj(map) => Ok(map),
        _ => Err(format!("{} must be a JSON object", context)),
    }
}

fn json_get<'a>(
    object: &'a BTreeMap<String, Json>,
    key: &str,
    context: &str,
) -> std::result::Result<&'a Json, String> {
    object
        .get(key)
        .ok_or_else(|| format!("{} is missing field \"{}\"", context, key))
}

fn json_u64(
    object: &BTreeMap<String, Json>,
    key: &str,
    context: &str,
) -> std::result::Result<u64, String> {
    match json_get(object, key, context)? {
        Json::Num(number) if *number >= 0 => Ok(*number as u64),
        Json::Num(_) => Err(format!("{} field \"{}\" must not be negative", context, key)),
        _ => Err(format!("{} field \"{}\" must be an integer", context, key)),
    }
}

fn json_str<'a>(
    object: &'a BTreeMap<String, Json>,
    key: &str,
    context: &str,
) -> std::result::Result<&'a str, String> {
    match json_get(object, key, context)? {
        Json::Str(text) => Ok(text.as_str()),
        _ => Err(format!("{} field \"{}\" must be a string", context, key)),
    }
}

fn reject_unknown_keys(
    object: &BTreeMap<String, Json>,
    allowed: &[&str],
    context: &str,
) -> std::result::Result<(), String> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{} has unexpected field \"{}\"", context, key));
        }
    }
    Ok(())
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_length = (data.len() as u64).wrapping_mul(8);
    let mut message = Vec::with_capacity(data.len() + 72);
    message.extend_from_slice(data);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_length.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut schedule = [0u32; 64];
        for index in 0..16 {
            let start = index * 4;
            schedule[index] = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }

        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];

        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    let mut output = String::with_capacity(64);
    for word in state {
        let _ = write!(output, "{:08x}", word);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 55]),
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 56]),
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 64]),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
        assert_eq!(
            sha256_hex(&vec![b'a'; 1000]),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    #[test]
    fn snapshot_metadata_round_trips() {
        let mut files = FileMap::new();
        files.insert(
            "docs/note \"one\".txt".to_string(),
            FileEntry {
                hash: "a".repeat(64),
                size: 12,
            },
        );
        let meta = SnapshotMeta {
            id: 7,
            label: "label with \"quotes\" and \\ slash".to_string(),
            time: "2026-12-28T12:00:00Z".to_string(),
            files,
        };
        let text = snapshot_to_json(&meta);
        let parsed = parse_snapshot(&text, 7).expect("snapshot should parse");
        assert_eq!(parsed.id, 7);
        assert_eq!(parsed.label, meta.label);
        assert_eq!(parsed.time, meta.time);
        assert_eq!(parsed.files, meta.files);
    }

    #[test]
    fn snapshot_metadata_rejects_damage() {
        let valid = "{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[]}";
        assert!(parse_snapshot(valid, 1).is_ok());
        assert!(parse_snapshot(valid, 2).is_err());
        assert!(parse_snapshot(valid, 1).is_ok());
        assert!(parse_snapshot(
            "{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[{\"path\":\"../escape\",\"hash\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":1}]}",
            1
        )
        .is_err());
        assert!(parse_snapshot(
            "{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[{\"path\":\"node_modules/x.js\",\"hash\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":1}]}",
            1
        )
        .is_err());
        assert!(parse_snapshot(
            "{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[{\"path\":\"a.txt\",\"hash\":\"ABC\",\"size\":1}]}",
            1
        )
        .is_err());
        assert!(parse_snapshot(
            "{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[],\"extra\":true}",
            1
        )
        .is_err());
        assert!(parse_snapshot(
            "{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[],\"id\":1}",
            1
        )
        .is_err());
    }

    #[test]
    fn undo_plan_classifies_file_changes() {
        let entry = |byte: char, size: u64| FileEntry {
            hash: byte.to_string().repeat(64),
            size,
        };
        let mut target = FileMap::new();
        target.insert("same.txt".to_string(), entry('a', 1));
        target.insert("missing.txt".to_string(), entry('b', 2));
        target.insert("changed.txt".to_string(), entry('c', 3));
        let mut current = FileMap::new();
        current.insert("same.txt".to_string(), entry('a', 1));
        current.insert("changed.txt".to_string(), entry('d', 4));
        current.insert("extra.txt".to_string(), entry('e', 5));

        let changes = plan_undo(&target, &current);
        assert_eq!(
            changes,
            vec![
                Change {
                    path: "changed.txt".to_string(),
                    kind: ChangeKind::Overwrite,
                },
                Change {
                    path: "extra.txt".to_string(),
                    kind: ChangeKind::Delete,
                },
                Change {
                    path: "missing.txt".to_string(),
                    kind: ChangeKind::Restore,
                },
            ]
        );
    }

    #[test]
    fn snapshot_metadata_rejects_nested_file_paths() {
        let hash = "a".repeat(64);
        let text = format!(
            "{{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[{{\"path\":\"a\",\"hash\":\"{hash}\",\"size\":1}},{{\"path\":\"a/b\",\"hash\":\"{hash}\",\"size\":2}}]}}",
            hash = hash
        );
        let error = parse_snapshot(&text, 1).expect_err("nested file paths must be rejected");
        assert!(
            error.contains("nested under another file path"),
            "unexpected error: {}",
            error
        );
        let okay = format!(
            "{{\"version\":1,\"id\":1,\"label\":\"ok\",\"time\":\"2026-01-01T00:00:00Z\",\"files\":[{{\"path\":\"a\",\"hash\":\"{hash}\",\"size\":1}},{{\"path\":\"ab/c\",\"hash\":\"{hash}\",\"size\":2}}]}}",
            hash = hash
        );
        assert!(parse_snapshot(&okay, 1).is_ok());
    }

    #[test]
    fn path_validation_blocks_unsafe_and_excluded_paths() {
        assert!(validate_rel_path("src/main.rs").is_ok());
        assert!(validate_rel_path("notes.txt").is_ok());
        for bad in [
            "",
            "/absolute",
            "../escape",
            "a/../b",
            "a//b",
            "a\\b",
            ".git/config",
            "node_modules/pkg/index.js",
            ".undostack/snapshots/00000001.json",
            "dist/app.js",
            "build/out.txt",
            "src/build/out.txt",
            "C:/temp/file.txt",
            "a/\u{0000}b",
        ] {
            assert!(validate_rel_path(bad).is_err(), "expected rejection: {:?}", bad);
        }
        assert!(validate_rel_path("src/builder.rs").is_ok());
        assert!(validate_rel_path("src/distribution.rs").is_ok());
    }

    #[test]
    fn epoch_formatter_matches_known_dates() {
        assert_eq!(format_epoch_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_epoch_utc(1_767_225_599), "2025-12-31T23:59:59Z");
        assert!(is_valid_timestamp(&format_epoch_utc(1_800_000_000)));
        assert_eq!(format_epoch_utc(951_782_400), "2000-02-29T00:00:00Z");
    }
}
