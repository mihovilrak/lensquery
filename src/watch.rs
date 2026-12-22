//! Incremental indexing driven by filesystem events, the engine behind
//! `lq watch`.
//!
//! Three things shape this module:
//!
//!   * **It is not a second indexer.** A batch ends in [`indexer::index_paths`],
//!     which shares its skip-vs-OCR decision with `index_directory`. Watch mode
//!     decides *which* files to hand over and nothing else about how they are
//!     read.
//!   * **Debounce is not optional.** Saving one file in an editor produces a
//!     create, several writes and a rename. A sync client produces more. Events
//!     accumulate into a set until the directory has been quiet for the
//!     debounce interval, so six events over one file cost one OCR.
//!   * **A move is not a delete plus a create.** The text is already in the
//!     index. Re-reading the image to learn what we know is the one avoidable
//!     cost a watcher can have. See [`plan`].
//!
//! Foreground only. There is no daemon, no service install and no autostart:
//! the process runs until Ctrl-C, and backgrounding it is the job of whatever
//! supervisor the machine already has (see `docs/watch.md`).

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RemoveKind};
use notify::{EventKind, Watcher as _};
use rusqlite::Connection;

use crate::db::{self, DbError};
use crate::indexer;
use crate::models::IndexStats;

/// Longest a batch may keep growing before it is flushed anyway.
///
/// The debounce is a quiet-period timer, so a directory that never falls quiet
/// (an unpacking archive, an initial cloud sync) would postpone indexing
/// forever. At the cap the batch flushes and the next one starts.
const MAX_BATCH: Duration = Duration::from_secs(60);

/// Something the loop did, for the CLI to print. Returning these instead of
/// printing keeps the watcher usable from a test.
pub enum Event {
    /// The watcher is armed. From here on changes are seen.
    Ready(PathBuf),
    /// A file moved and kept its text: no OCR, one `UPDATE`.
    Renamed { from: String, to: String },
    /// Rows dropped for files that are gone.
    Deleted(u64),
    /// A batch was indexed.
    Indexed(IndexStats),
    /// The watcher backend reported a problem it recovered from.
    Warning(String),
}

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error(
        "the index {db} is inside the watched directory {root}, \
         and indexing would trigger the watcher, which would index again. \
         Pass --db pointing outside {root}."
    )]
    IndexInsideRoot { db: PathBuf, root: PathBuf },
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("filesystem watcher: {0}")]
    Notify(#[from] notify::Error),
}

/// Worker default for watch mode: half the cores, never zero.
///
/// A watcher runs *while* the user works in the directory it watches. Batch
/// indexing owns the machine for a known stretch and should use all of it. A
/// watcher that does the same makes saving a screenshot feel like a stall.
pub fn default_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get() / 2)
        .unwrap_or(1)
        .max(1)
}

/// Watch `root` and keep `db_path` current until the process is killed.
///
/// Returns only if the watcher's channel closes. Everything else is reported
/// through `report` and the loop continues, because a watcher that exits on the
/// first unreadable file is a watcher nobody leaves running.
pub fn run(
    root: &Path,
    db_path: &Path,
    debounce: Duration,
    index_opts: &indexer::IndexOptions,
    report: &dyn Fn(Event),
) -> Result<(), WatchError> {
    // Same normalisation `lq index` applies, letter case included, so a watched
    // tree and an indexed tree key the same image to the same row.
    let root = indexer::resolve_root(root);
    if index_inside(&root, db_path) {
        return Err(WatchError::IndexInsideRoot {
            db: db_path.to_path_buf(),
            root,
        });
    }

    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        // A closed receiver means the loop is gone. Nothing to do about it.
        let _ = tx.send(res);
    })?;
    watcher.watch(&root, notify::RecursiveMode::Recursive)?;
    report(Event::Ready(root.clone()));

    loop {
        let Ok(first) = rx.recv() else {
            return Ok(());
        };
        let mut touched: HashSet<PathBuf> = HashSet::new();
        collect(first, &mut touched, report);

        // Quiet-period debounce: every new event restarts the timer, so a
        // burst is one batch no matter how long the burst runs, up to
        // `MAX_BATCH`, which exists so a burst that never ends still indexes.
        let started = Instant::now();
        let closed = loop {
            match rx.recv_timeout(debounce) {
                Ok(res) => {
                    collect(res, &mut touched, report);
                    if started.elapsed() >= MAX_BATCH {
                        break false;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break true,
            }
        };

        if !touched.is_empty() {
            apply(&root, &touched, db_path, index_opts, report)?;
        }
        if closed {
            return Ok(());
        }
    }
}

/// Fold one watcher message into the pending set.
///
/// Extension filtering happens here, before anything is stat'd or opened, and
/// against [`indexer::is_supported`], the same list the directory walk uses,
/// so no format can be indexable but unwatchable.
///
/// Events that can be about a folder are the exception. Moving a folder is
/// reported for the folder alone, never for the images in it, so those paths are
/// kept for [`expand`] to look at.
fn collect(
    res: notify::Result<notify::Event>,
    touched: &mut HashSet<PathBuf>,
    report: &dyn Fn(Event),
) {
    let event = match res {
        Ok(e) => e,
        Err(e) => {
            report(Event::Warning(e.to_string()));
            return;
        }
    };
    // Reads are not changes. Writes announce themselves as Modify/Create on
    // every backend, so dropping the whole Access family costs nothing and
    // keeps a directory someone is browsing from waking the indexer.
    if matches!(event.kind, EventKind::Access(_)) {
        return;
    }
    // Deleting a tree reports every file in it as well, so the folder's own
    // removal adds nothing. It must not be read as "everything below is gone"
    // either: that is also what ejecting a drive whose mount point is cleaned
    // up looks like, and there no file was deleted.
    if event.kind == EventKind::Remove(RemoveKind::Folder) {
        return;
    }
    let may_be_folder = !matches!(
        event.kind,
        EventKind::Modify(ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_))
    );
    for path in event.paths {
        if may_be_folder || indexer::is_supported(&path) {
            touched.insert(path);
        }
    }
}

/// What is at a path right now.
enum OnDisk {
    File,
    Folder,
    Gone,
    /// It cannot be determined (permission denied, an I/O error), or it is a
    /// link to a folder, which the directory walk does not follow either.
    Unknown,
}

fn on_disk(path: &Path) -> OnDisk {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::metadata(path) {
        Ok(meta) if !meta.is_dir() => OnDisk::File,
        Ok(_) => match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => OnDisk::Folder,
            _ => OnDisk::Unknown,
        },
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => OnDisk::Gone,
        Err(_) => OnDisk::Unknown,
    }
}

/// Replace folders in a batch by the images they stand for.
///
/// A folder that is there contributes the images in it. One that is gone
/// contributes the images the index remembers in it, which is the only record
/// of what it held. After this, a moved folder looks to [`plan`] like all of its
/// images having moved.
fn expand(
    conn: &Connection,
    root: &Path,
    touched: &HashSet<PathBuf>,
) -> Result<HashSet<PathBuf>, DbError> {
    let mut out = HashSet::new();
    for path in touched {
        // Events about the root itself say nothing about any one image, and
        // walking it would turn each of them into a full index run.
        if path == root {
            continue;
        }
        let stored = || db::paths_under(conn, &path.to_string_lossy());
        match on_disk(path) {
            OnDisk::File => {
                if indexer::is_supported(path) {
                    out.insert(path.clone());
                }
            }
            OnDisk::Folder => {
                let walked = indexer::walk(path);
                // Same caution as pruning: an empty folder may be a mount point
                // and an unreadable one says nothing about its contents.
                if !walked.files.is_empty() {
                    out.extend(stored()?.into_iter().map(PathBuf::from).filter(|p| {
                        !walked.is_unreadable(p) && matches!(on_disk(p), OnDisk::Gone)
                    }));
                }
                out.extend(walked.files.into_iter().map(|(p, _)| p));
            }
            OnDisk::Gone => {
                out.extend(stored()?.into_iter().map(PathBuf::from));
                if indexer::is_supported(path) {
                    out.insert(path.clone());
                }
            }
            OnDisk::Unknown => {}
        }
    }
    Ok(out)
}

/// What a debounced batch turned out to mean.
pub(crate) struct Plan {
    /// `(old, new)` for files that moved with their content intact.
    pub renames: Vec<(String, String)>,
    /// Indexed paths whose files are gone.
    pub deletes: Vec<String>,
    /// Paths to hand to the indexer, which decides what actually changed.
    pub changed: Vec<PathBuf>,
}

/// Sort a batch into moves, deletes and work.
///
/// A rename is recognised by pairing a vanished indexed path with an appeared
/// unindexed one **carrying the same mtime**, both inside the same batch. That
/// is backend-independent: it works whether the platform reports a rename as
/// one paired event, two halves, or a delete and a create, because the debounce
/// window puts both halves in front of us at once.
///
/// One batch can hold a whole folder, and files unpacked or copied together
/// often share an mtime, so mtime alone may not identify a file. See
/// [`pair_moves`].
///
/// The comparison is exact float equality on purpose. The two mtimes describe
/// the same inode and are the same number. If a filesystem ever disagrees the
/// pair is simply not recognised, and the file is re-OCR'd. That is slower but never
/// wrong.
pub(crate) fn plan(conn: &Connection, touched: &HashSet<PathBuf>) -> Result<Plan, DbError> {
    let mut changed = Vec::new();
    let mut gone = Vec::new();
    for path in touched {
        match on_disk(path) {
            OnDisk::File => changed.push(path.clone()),
            OnDisk::Gone => gone.push(path),
            OnDisk::Folder | OnDisk::Unknown => {}
        }
    }

    // Files the index has never seen are the only rename destinations worth
    // considering. Anything already indexed is handled by the mtime check.
    let mut arrivals: Vec<(&Path, f64)> = Vec::new();
    for path in &changed {
        if db::get_file_mtime(conn, &path.to_string_lossy())?.is_none() {
            if let Some(mtime) = disk_mtime(path) {
                arrivals.push((path, mtime));
            }
        }
    }
    let mut departures: Vec<(&Path, f64)> = Vec::new();
    for path in gone {
        // Never indexed, now absent: nothing to do.
        if let Some(stored) = db::get_file_mtime(conn, &path.to_string_lossy())? {
            departures.push((path, stored));
        }
    }

    let moves = pair_moves(&departures, &arrivals);
    let key = |path: &Path| path.to_string_lossy().into_owned();
    let deletes = departures
        .iter()
        .filter(|(from, _)| !moves.contains_key(from))
        .map(|(from, _)| key(from))
        .collect();
    let renames = moves
        .iter()
        .map(|(from, to)| (key(from), key(to)))
        .collect();
    let claimed: HashSet<PathBuf> = moves.values().map(|to| to.to_path_buf()).collect();

    changed.retain(|path| !claimed.contains(path));
    Ok(Plan {
        renames,
        deletes,
        changed,
    })
}

/// Match vanished files to appeared ones, `old -> new`.
///
/// Both sides carry their mtime. Files that share one are told apart by how much
/// of the end of the path survived: moving `a/2024/1.png` to `b/2024/1.png`
/// keeps `2024/1.png`. The longest shared ending is tried first, and a pair only
/// counts when it is the only candidate on both sides. Guessing would attach one
/// image's text to another, and nothing would ever correct it because the
/// mtime matches. An unmatched file just gets read again.
fn pair_moves<'a>(
    departures: &[(&'a Path, f64)],
    arrivals: &[(&'a Path, f64)],
) -> HashMap<&'a Path, &'a Path> {
    /// Files by mtime and the last `n` parts of their path.
    type Groups<'a> = HashMap<(u64, Vec<&'a OsStr>), Vec<&'a Path>>;
    fn group<'a>(files: &[(&'a Path, f64)], n: usize) -> Groups<'a> {
        let mut groups = Groups::new();
        for (path, mtime) in files {
            let ending = path.iter().rev().take(n).collect();
            groups
                .entry((mtime.to_bits(), ending))
                .or_default()
                .push(path);
        }
        groups
    }

    let mut moves = HashMap::new();
    if departures.is_empty() || arrivals.is_empty() {
        return moves;
    }
    let mut left = departures.to_vec();
    let mut right = arrivals.to_vec();
    let deepest = |files: &[(&Path, f64)]| files.iter().map(|(p, _)| p.iter().count()).max();
    let longest = deepest(&left).min(deepest(&right)).unwrap_or(0);
    for n in (0..=longest).rev() {
        // With no name in common, the mtime has to be unique in the whole batch
        // and not just among the leftovers. The last two unmatched files of an
        // unpacked archive are not a pair because everything else matched.
        let (old, new) = if n == 0 {
            (group(departures, 0), group(arrivals, 0))
        } else {
            (group(&left, n), group(&right, n))
        };
        for (ending, from) in old {
            if let ([from], Some([to])) = (from.as_slice(), new.get(&ending).map(Vec::as_slice)) {
                moves.entry(*from).or_insert(*to);
            }
        }
        let taken: HashSet<&Path> = moves.values().copied().collect();
        left.retain(|(path, _)| !moves.contains_key(path));
        right.retain(|(path, _)| !taken.contains(path));
        if left.is_empty() || right.is_empty() {
            break;
        }
    }
    moves
}

/// Execute one batch: moves first, then deletes, then OCR.
fn apply(
    root: &Path,
    touched: &HashSet<PathBuf>,
    db_path: &Path,
    index_opts: &indexer::IndexOptions,
    report: &dyn Fn(Event),
) -> Result<(), WatchError> {
    // With the root gone every file in it looks deleted. A share that dropped
    // out must not empty the index.
    if let Err(e) = std::fs::read_dir(root) {
        report(Event::Warning(format!(
            "cannot read {}, leaving the index as it is: {e}",
            root.display()
        )));
        return Ok(());
    }
    let conn = db::connect(db_path)?;
    let plan = plan(&conn, &expand(&conn, root, touched)?)?;
    for (from, to) in &plan.renames {
        if db::rename_file(&conn, from, to)? {
            report(Event::Renamed {
                from: from.clone(),
                to: to.clone(),
            });
        }
    }
    if !plan.deletes.is_empty() {
        let n = db::delete_files(&conn, &plan.deletes)?;
        if n > 0 {
            report(Event::Deleted(n));
        }
    }
    // The indexer opens its own connection. Holding a second one across an OCR
    // batch would keep a reader open on the WAL for no reason.
    drop(conn);

    if !plan.changed.is_empty() {
        let stats = indexer::index_paths(&plan.changed, db_path, index_opts)?;
        if stats.indexed + stats.updated + stats.failed > 0 {
            report(Event::Indexed(stats));
        }
    }
    Ok(())
}

/// `true` when the index file would sit inside the watched tree.
///
/// Every write to the database, and to its `-wal` and `-shm` siblings, is a
/// filesystem event. Inside the watched tree that event arrives back at this
/// loop, which is a feedback loop even though the extension filter would drop
/// it today: the guard is against the design, not against one filename.
fn index_inside(root: &Path, db_path: &Path) -> bool {
    let root = indexer::resolve_root(root);
    let dir = db_path.parent().unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(dir)
        .map(strip_verbatim)
        .unwrap_or_else(|_| dir.to_path_buf());
    dir.starts_with(root)
}

fn disk_mtime(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .ok()
}

/// Drop the Windows `\\?\` prefix `canonicalize` adds, so paths compare and
/// print the way the user typed them. Mirrors `indexer::resolve`.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU32, Ordering};

    const NOW: &str = "2026-08-18T10:00:00Z";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static N: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "lq-watch-{}-{}-{tag}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn file(&self, name: &str) -> PathBuf {
            // Rebuilt from its parts so a `/` in `name` becomes the native
            // separator, as in every path the directory walk produces. The
            // index compares paths as text, so on Windows a mixed one is lost.
            let path: PathBuf = self.0.join(name).components().collect();
            std::fs::write(&path, b"not really an image").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Index `path` at whatever mtime it currently has on disk.
    fn seed(conn: &Connection, path: &Path) {
        db::upsert_file(
            conn,
            &path.to_string_lossy(),
            disk_mtime(path).unwrap(),
            NOW,
            "invoice",
            None,
        )
        .unwrap();
    }

    fn touched(paths: &[&Path]) -> HashSet<PathBuf> {
        paths.iter().map(|p| p.to_path_buf()).collect()
    }

    #[test]
    fn a_move_becomes_a_rename_not_an_ocr_job() {
        let dir = TempDir::new("move");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let old = dir.file("a.png");
        seed(&conn, &old);
        let new = dir.0.join("b.png");
        std::fs::rename(&old, &new).unwrap();

        let plan = plan(&conn, &touched(&[&old, &new])).unwrap();
        assert_eq!(plan.renames.len(), 1, "the pair was not recognised");
        assert!(plan.deletes.is_empty(), "a move is not a delete");
        assert!(
            plan.changed.is_empty(),
            "the moved file must not be re-OCR'd"
        );

        db::rename_file(&conn, &plan.renames[0].0, &plan.renames[0].1).unwrap();
        assert!(db::get_file_mtime(&conn, &new.to_string_lossy())
            .unwrap()
            .is_some());
    }

    fn plan_batch(conn: &Connection, root: &Path, paths: &[&Path]) -> Plan {
        plan(conn, &expand(conn, root, &touched(paths)).unwrap()).unwrap()
    }

    #[test]
    fn renaming_a_folder_moves_every_image_below_it() {
        let dir = TempDir::new("dir-move");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let (old, new) = (dir.0.join("old"), dir.0.join("new"));
        std::fs::create_dir_all(old.join("sub")).unwrap();
        // One mtime for all of them, as after unpacking an archive.
        let when = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for name in ["old/1.png", "old/2.png", "old/sub/1.png"] {
            let path = dir.file(name);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
            seed(&conn, &path);
        }
        std::fs::rename(&old, &new).unwrap();

        let plan = plan_batch(&conn, &dir.0, &[&old, &new]);
        assert!(plan.deletes.is_empty() && plan.changed.is_empty());
        assert_eq!(plan.renames.len(), 3);
        for (from, to) in &plan.renames {
            let from = Path::new(from).strip_prefix(&old).unwrap();
            assert_eq!(from, Path::new(to).strip_prefix(&new).unwrap());
        }
    }

    #[test]
    fn a_folder_moved_in_is_work_and_one_moved_out_is_deleted() {
        let dir = TempDir::new("dir-in-out");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let (arrived, left) = (dir.0.join("arrived"), dir.0.join("left"));
        std::fs::create_dir(&arrived).unwrap();
        let fresh = dir.file("arrived/a.png");
        dir.file("arrived/notes.txt");
        std::fs::create_dir(&left).unwrap();
        let gone = dir.file("left/b.png");
        seed(&conn, &gone);
        db::upsert_file(&conn, &gone.to_string_lossy(), 1.0, NOW, "t", None).unwrap();
        std::fs::remove_dir_all(&left).unwrap();

        let plan = plan_batch(&conn, &dir.0, &[&arrived, &left]);
        assert_eq!(plan.changed, [fresh]);
        assert_eq!(plan.deletes, [gone.to_string_lossy()]);
        assert!(plan.renames.is_empty());
    }

    #[test]
    fn an_emptied_folder_that_still_exists_keeps_its_rows() {
        let dir = TempDir::new("dir-empty");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let mount = dir.0.join("mount");
        std::fs::create_dir(&mount).unwrap();
        let photo = dir.file("mount/a.png");
        seed(&conn, &photo);
        std::fs::remove_file(&photo).unwrap();

        let plan = plan_batch(&conn, &dir.0, &[&mount]);
        assert!(plan.deletes.is_empty());
    }

    #[test]
    fn an_ambiguous_move_is_never_guessed() {
        let p = Path::new;
        let (a, b, c, d) = (p("/r/a.png"), p("/r/b.png"), p("/r/c.png"), p("/r/d.png"));
        assert!(pair_moves(&[(a, 1.0), (b, 1.0)], &[(c, 1.0), (d, 1.0)]).is_empty());
        // `a` is recognised by name. That does not make `b` and `d` a pair.
        let moved = p("/r/new/a.png");
        let moves = pair_moves(&[(a, 1.0), (b, 1.0)], &[(moved, 1.0), (d, 1.0)]);
        assert_eq!(moves, HashMap::from([(a, moved)]));
    }

    #[test]
    fn a_root_that_disappears_does_not_empty_the_index() {
        let dir = TempDir::new("root-gone");
        let elsewhere = TempDir::new("root-gone-db");
        let db_path = elsewhere.0.join("index.db");
        let photo = dir.file("a.png");
        let conn = db::connect(&db_path).unwrap();
        seed(&conn, &photo);
        std::fs::remove_dir_all(&dir.0).unwrap();

        let warnings = std::cell::Cell::new(0);
        apply(
            &dir.0,
            &touched(&[&photo]),
            &db_path,
            &indexer::IndexOptions::default(),
            &|ev| match ev {
                Event::Warning(_) => warnings.set(warnings.get() + 1),
                _ => panic!("only a warning expected"),
            },
        )
        .unwrap();
        assert_eq!(warnings.get(), 1);
        assert!(db::get_file_mtime(&conn, &photo.to_string_lossy())
            .unwrap()
            .is_some());
    }

    #[test]
    fn a_folder_event_is_kept_unless_it_is_a_removal() {
        let folder = Path::new("/r/holiday");
        let quiet = |_: Event| panic!("no report expected");
        let kept = |kind| {
            let mut set = HashSet::new();
            let event = notify::Event::new(kind).add_path(folder.to_path_buf());
            collect(Ok(event), &mut set, &quiet);
            !set.is_empty()
        };
        use notify::event::{CreateKind, RenameMode};
        assert!(kept(EventKind::Create(CreateKind::Folder)));
        assert!(kept(EventKind::Modify(ModifyKind::Name(RenameMode::From))));
        // Windows reports a folder moved out of the tree without saying what it was.
        assert!(kept(EventKind::Remove(RemoveKind::Any)));
        assert!(!kept(EventKind::Remove(RemoveKind::Folder)));
    }

    #[test]
    fn a_vanished_file_without_a_partner_is_a_delete() {
        let dir = TempDir::new("delete");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let gone = dir.file("a.png");
        seed(&conn, &gone);
        std::fs::remove_file(&gone).unwrap();

        let plan = plan(&conn, &touched(&[&gone])).unwrap();
        assert_eq!(plan.deletes, vec![gone.to_string_lossy().into_owned()]);
        assert!(plan.renames.is_empty());
    }

    #[test]
    fn an_unindexed_file_that_vanishes_is_nothing_at_all() {
        let dir = TempDir::new("ghost");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let ghost = dir.0.join("never-indexed.png");

        let plan = plan(&conn, &touched(&[&ghost])).unwrap();
        assert!(plan.deletes.is_empty());
        assert!(plan.renames.is_empty());
        assert!(plan.changed.is_empty());
    }

    #[test]
    fn a_new_file_is_work_and_an_indexed_one_is_still_offered() {
        let dir = TempDir::new("new");
        let conn = db::connect(Path::new(":memory:")).unwrap();
        let known = dir.file("known.png");
        seed(&conn, &known);
        let fresh = dir.file("fresh.png");

        let plan = plan(&conn, &touched(&[&known, &fresh])).unwrap();
        // Both go to the indexer: deciding that `known` is unchanged is the
        // indexer's job, and doing it here would be the second code path this
        // module exists to avoid.
        assert_eq!(plan.changed.len(), 2);
        assert!(plan.renames.is_empty() && plan.deletes.is_empty());
    }

    #[test]
    fn the_index_may_not_live_in_the_watched_tree() {
        let dir = TempDir::new("guard");
        let sub = dir.0.join("sub");
        std::fs::create_dir(&sub).unwrap();
        assert!(index_inside(&dir.0, &dir.0.join("index.db")));
        // A subdirectory is still the watched tree, since the walk is recursive.
        assert!(index_inside(&dir.0, &sub.join("index.db")));
        assert!(!index_inside(
            &dir.0,
            &dir.0.parent().unwrap().join("index.db")
        ));
    }

    #[test]
    fn reads_never_wake_the_indexer() {
        let dir = TempDir::new("access");
        let path = dir.file("a.png");
        let mut set = HashSet::new();
        let quiet = |_: Event| panic!("no report expected");
        collect(
            Ok(
                notify::Event::new(notify::EventKind::Access(notify::event::AccessKind::Read))
                    .add_path(path.clone()),
            ),
            &mut set,
            &quiet,
        );
        assert!(set.is_empty());

        collect(
            Ok(
                notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
                    .add_path(path.clone()),
            ),
            &mut set,
            &quiet,
        );
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn non_images_are_dropped_before_anything_touches_the_disk() {
        let dir = TempDir::new("ext");
        let mut set = HashSet::new();
        let quiet = |_: Event| panic!("no report expected");
        collect(
            Ok(
                notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Any))
                    .add_path(dir.0.join("notes.txt"))
                    .add_path(dir.0.join("shot.PNG")),
            ),
            &mut set,
            &quiet,
        );
        assert_eq!(set.len(), 1, "case-insensitive image match only: {set:?}");
    }
}
