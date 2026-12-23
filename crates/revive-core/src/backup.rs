//! Undo journal. Every change is written to disk as an *intent* before it
//! happens, so a repair that is interrupted (crash, power loss) can always be
//! rolled back. Nothing is deleted: replaced content is copied, and removed
//! files are moved into a quarantine folder.

use crate::{
    platform::{Hive, Registry},
    util,
};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// `path` was (or did not exist and) replaced; `blob` holds the original bytes.
    Write { path: PathBuf, blob: Option<PathBuf>, before: Option<String>, after: String, size: u64, modified: Option<DateTime<Utc>> },
    Move { from: PathBuf, to: PathBuf, regenerable: bool },
    Registry { hive: Hive, key: String, name: String, before: Option<String> },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Intent,
    Done,
    Undone,
}

#[derive(Serialize, Deserialize)]
struct Line {
    seq: usize,
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    op: Option<Op>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Committed,
    RolledBack,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SessionInfo {
    pub id: String,
    pub game: String,
    pub started: DateTime<Utc>,
    pub status: SessionStatus,
    pub pid: u32,
}

struct Entry {
    op: Op,
    reason: String,
    state: State,
}

pub struct Session {
    pub info: SessionInfo,
    dir: PathBuf,
    entries: Vec<Entry>,
    registry: Arc<dyn Registry>,
}

fn sync_write(path: &Path, bytes: &[u8]) -> Result<()> {
    // Write beside the target, flush, then rename over it, so a crash leaves
    // either the old or the new file, never half of one.
    let tmp = path.with_file_name(format!("{}.revive-tmp", util::file_name(path)));
    let mut f = fs::File::create(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

fn tree_digest(p: &Path) -> Result<Vec<(PathBuf, u64, String)>> {
    let mut v = vec![];
    for e in walkdir::WalkDir::new(p).sort_by_file_name() {
        let e = e?;
        if e.file_type().is_file() {
            v.push((e.path().strip_prefix(p)?.to_path_buf(), e.metadata()?.len(), util::hash_file(e.path())?));
        }
    }
    Ok(v)
}

/// Rename, or across volumes: copy, compare hashes, then remove the source.
fn move_path(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        bail!("{} already exists", to.display());
    }
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    let err = match fs::rename(from, to) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    // 17 = ERROR_NOT_SAME_DEVICE, 18 = EXDEV
    if !matches!(err.raw_os_error(), Some(17) | Some(18)) {
        return Err(err).with_context(|| format!("cannot move {}", from.display()));
    }
    for e in walkdir::WalkDir::new(from) {
        let e = e?;
        let rel = e.path().strip_prefix(from)?;
        let dst = if rel.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rel) };
        if e.file_type().is_dir() {
            fs::create_dir_all(&dst)?;
        } else {
            fs::copy(e.path(), &dst)?;
        }
    }
    if tree_digest(from)? != tree_digest(to)? {
        bail!("copy of {} did not match the original; original left in place", from.display());
    }
    if from.is_dir() { fs::remove_dir_all(from) } else { fs::remove_file(from) }?;
    Ok(())
}

fn free_name(p: &Path, tag: &str) -> PathBuf {
    (0..)
        .map(|i| p.with_file_name(format!("{}.{tag}{}", util::file_name(p), if i == 0 { String::new() } else { format!("-{i}") })))
        .find(|c| !c.exists())
        .unwrap()
}

impl Session {
    pub fn root(data: &Path) -> PathBuf {
        data.join("backups")
    }

    pub fn begin(data: &Path, game: &str, registry: Arc<dyn Registry>) -> Result<Session> {
        let id = format!("{}-{}", Utc::now().format("%Y%m%d-%H%M%S"), &uuid::Uuid::new_v4().simple().to_string()[..4]);
        let dir = Self::root(data).join(&id);
        fs::create_dir_all(dir.join("blobs"))?;
        let s = Session {
            info: SessionInfo { id, game: game.into(), started: Utc::now(), status: SessionStatus::Active, pid: std::process::id() },
            dir,
            entries: vec![],
            registry,
        };
        s.save_info()?;
        Ok(s)
    }

    pub fn open(data: &Path, id: &str, registry: Arc<dyn Registry>) -> Result<Session> {
        if id.contains(['/', '\\', '.']) {
            bail!("bad session id");
        }
        let dir = Self::root(data).join(id);
        let info: SessionInfo = serde_json::from_slice(&fs::read(dir.join("session.json"))?)?;
        let mut entries: Vec<Entry> = vec![];
        for l in fs::read_to_string(dir.join("journal.jsonl")).unwrap_or_default().lines() {
            // The last line can be torn by a power cut. An intent that never fully
            // reached the disk also never started, so it is safe to skip.
            let Ok(l) = serde_json::from_str::<Line>(l) else { continue };
            match (l.state, l.op) {
                (State::Intent, Some(op)) => entries.push(Entry { op, reason: l.reason.unwrap_or_default(), state: State::Intent }),
                (s, _) => {
                    if let Some(e) = entries.get_mut(l.seq) {
                        e.state = s
                    }
                }
            }
        }
        Ok(Session { info, dir, entries, registry })
    }

    pub fn list(data: &Path) -> Vec<SessionInfo> {
        let mut v: Vec<SessionInfo> = fs::read_dir(Self::root(data))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| serde_json::from_slice(&fs::read(e.path().join("session.json")).ok()?).ok())
            .collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.started));
        v
    }

    fn save_info(&self) -> Result<()> {
        sync_write(&self.dir.join("session.json"), &serde_json::to_vec_pretty(&self.info)?)
    }

    fn log(&self, l: &Line) -> Result<()> {
        let mut f = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("journal.jsonl"))?;
        let mut b = serde_json::to_vec(l)?;
        b.push(b'\n');
        f.write_all(&b)?;
        f.sync_data()?;
        Ok(())
    }

    fn intent(&mut self, op: Op, reason: &str) -> Result<usize> {
        let seq = self.entries.len();
        self.log(&Line { seq, state: State::Intent, op: Some(op.clone()), reason: Some(reason.into()), at: Utc::now() })?;
        self.entries.push(Entry { op, reason: reason.into(), state: State::Intent });
        Ok(seq)
    }

    fn mark(&mut self, seq: usize, state: State) -> Result<()> {
        self.entries[seq].state = state;
        self.log(&Line { seq, state, op: None, reason: None, at: Utc::now() })
    }

    /// Replaces (or creates) a file after copying the original into the session.
    pub fn write_file(&mut self, path: &Path, bytes: &[u8], reason: &str) -> Result<()> {
        let (mut blob, mut before, mut size) = (None, None, 0);
        if path.exists() {
            let hash = util::hash_file(path)?;
            let b = self.dir.join("blobs").join(format!("{:04}-{}", self.entries.len(), util::file_name(path)));
            fs::copy(path, &b).with_context(|| format!("cannot back up {}", path.display()))?;
            fs::OpenOptions::new().write(true).open(&b).and_then(|f| f.sync_all()).ok();
            if util::hash_file(&b)? != hash {
                bail!("backup of {} is not identical to the original; nothing was changed", path.display());
            }
            size = fs::metadata(path)?.len();
            blob = Some(b);
            before = Some(hash);
        } else if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        let op = Op::Write { path: path.into(), blob, before, after: util::sha256_hex(bytes), size, modified: util::mtime(path) };
        let seq = self.intent(op, reason)?;
        sync_write(path, bytes)?;
        self.mark(seq, State::Done)
    }

    pub fn move_file(&mut self, from: &Path, to: &Path, regenerable: bool, reason: &str) -> Result<()> {
        if !from.exists() {
            bail!("{} no longer exists", from.display());
        }
        let seq = self.intent(Op::Move { from: from.into(), to: to.into(), regenerable }, reason)?;
        match move_path(from, to) {
            Ok(()) => self.mark(seq, State::Done),
            Err(e) => {
                // A failed cross-volume copy can leave a partial destination.
                if from.exists() && to.exists() {
                    let _ = if to.is_dir() { fs::remove_dir_all(to) } else { fs::remove_file(to) };
                }
                self.mark(seq, State::Undone)?;
                Err(e)
            }
        }
    }

    pub fn delete_registry_value(&mut self, hive: Hive, key: &str, name: &str, reason: &str) -> Result<()> {
        let before = self.registry.get(hive, key, name);
        let seq = self.intent(Op::Registry { hive, key: key.into(), name: name.into(), before }, reason)?;
        self.registry.delete(hive, key, name)?;
        self.mark(seq, State::Done)
    }

    /// Position to hand to [`Session::rollback_to`] later.
    pub fn checkpoint(&self) -> usize {
        self.entries.len()
    }

    pub fn changes(&self) -> Vec<(String, String)> {
        self.entries
            .iter()
            .filter(|e| e.state == State::Done)
            .map(|e| {
                let d = match &e.op {
                    Op::Write { path, blob: None, .. } => format!("Created {}", path.display()),
                    Op::Write { path, .. } => format!("Edited {}", path.display()),
                    Op::Move { from, to, .. } => format!("Moved {} to {}", from.display(), to.display()),
                    Op::Registry { name, .. } => format!("Removed compatibility setting for {name}"),
                };
                (d, e.reason.clone())
            })
            .collect()
    }

    /// Undoes everything after `checkpoint`, newest first. Keeps going past
    /// failures and reports them together.
    pub fn rollback_to(&mut self, checkpoint: usize) -> Result<usize> {
        let mut undone = 0;
        let mut errors = vec![];
        for seq in (checkpoint..self.entries.len()).rev() {
            if self.entries[seq].state == State::Undone {
                continue;
            }
            match self.undo(&self.entries[seq].op.clone()) {
                Ok(()) => {
                    self.mark(seq, State::Undone)?;
                    undone += 1;
                }
                Err(e) => errors.push(format!("{e:#}")),
            }
        }
        if errors.is_empty() {
            Ok(undone)
        } else {
            bail!("some changes could not be undone: {}", errors.join("; "))
        }
    }

    fn undo(&self, op: &Op) -> Result<()> {
        match op {
            Op::Write { path, blob, before, after, .. } => {
                let current = path.exists().then(|| util::hash_file(path)).transpose()?;
                if current == *before {
                    return Ok(()); // the write never landed, or was already undone
                }
                if current.is_some() && current.as_deref() != Some(after) {
                    // Someone changed it since; keep their version beside the restored one.
                    fs::rename(path, free_name(path, "changed-after-repair"))?;
                }
                match blob {
                    Some(b) => {
                        let bytes = fs::read(b).with_context(|| format!("backup missing for {}", path.display()))?;
                        if Some(util::sha256_hex(&bytes)) != *before {
                            bail!("backup of {} is damaged", path.display());
                        }
                        sync_write(path, &bytes)
                    }
                    None => {
                        if path.exists() {
                            fs::remove_file(path)?;
                        }
                        Ok(())
                    }
                }
            }
            Op::Move { from, to, regenerable } => {
                if !to.exists() {
                    if from.exists() {
                        return Ok(()); // the move never happened
                    }
                    bail!("{} is missing from quarantine", to.display());
                }
                if from.exists() {
                    if *regenerable {
                        // The game rebuilt its cache; the fresh copy is as good.
                        return Ok(());
                    }
                    fs::rename(from, free_name(from, "changed-after-repair"))?;
                }
                move_path(to, from)
            }
            Op::Registry { hive, key, name, before } => match before {
                Some(v) => self.registry.set(*hive, key, name, v),
                None => Ok(()),
            },
        }
    }

    pub fn commit(&mut self) -> Result<()> {
        self.info.status = SessionStatus::Committed;
        self.save_info()
    }

    pub fn rollback_all(&mut self) -> Result<usize> {
        let n = self.rollback_to(0)?;
        self.info.status = SessionStatus::RolledBack;
        self.save_info()?;
        Ok(n)
    }
}

/// Whether a session still holds changes that could be put back.
pub fn undoable(data: &Path, id: &str) -> bool {
    Session::open(data, id, Arc::new(crate::platform::MemRegistry::default())).is_ok_and(|s| s.entries.iter().any(|e| e.state != State::Undone))
}

/// Sessions left active, with changes in place, by a process that is no longer running.
pub fn interrupted(data: &Path) -> Vec<SessionInfo> {
    // Without a process list, assume the session is live rather than undo it under a running repair.
    let Ok(mut sys) = sysinfo::System::new() else { return vec![] };
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    Session::list(data)
        .into_iter()
        .filter(|s| s.status == SessionStatus::Active && s.pid != std::process::id())
        .filter(|s| {
            // Process ids get reused, so also require the process to look like REVIVE.
            sys.process(sysinfo::Pid::from_u32(s.pid)).is_none_or(|p| !p.name().to_string_lossy().to_lowercase().contains("revive"))
        })
        .filter(|s| undoable(data, &s.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::MemRegistry;

    fn setup() -> (tempfile::TempDir, Session) {
        let t = tempfile::tempdir().unwrap();
        let s = Session::begin(&t.path().join("data"), "g", Arc::new(MemRegistry::default())).unwrap();
        (t, s)
    }

    #[test]
    fn write_and_move_roll_back_exactly() {
        let (t, mut s) = setup();
        let (cfg, m) = (t.path().join("a.ini"), t.path().join("mods/x.package"));
        fs::create_dir_all(m.parent().unwrap()).unwrap();
        fs::write(&cfg, "old").unwrap();
        fs::write(&m, "mod").unwrap();
        s.write_file(&cfg, b"new", "r").unwrap();
        s.write_file(&t.path().join("fresh.cfg"), b"x", "r").unwrap();
        s.move_file(&m, &t.path().join("q/x.package"), false, "r").unwrap();
        assert_eq!(fs::read(&cfg).unwrap(), b"new");
        assert!(!m.exists());
        assert_eq!(s.rollback_all().unwrap(), 3);
        assert_eq!(fs::read(&cfg).unwrap(), b"old");
        assert_eq!(fs::read(&m).unwrap(), b"mod");
        assert!(!t.path().join("fresh.cfg").exists());
    }

    #[test]
    fn interrupted_session_recovers_from_disk() {
        let (t, mut s) = setup();
        let a = t.path().join("a.cfg");
        fs::write(&a, "original").unwrap();
        s.write_file(&a, b"half-finished repair", "r").unwrap();
        // Power loss after an intent was logged and the rename happened, but before "done".
        let m = t.path().join("m.package");
        fs::write(&m, "mod").unwrap();
        let q = t.path().join("q.package");
        s.intent(Op::Move { from: m.clone(), to: q.clone(), regenerable: false }, "r").unwrap();
        fs::rename(&m, &q).unwrap();
        let mut j = fs::OpenOptions::new().append(true).open(s.dir.join("journal.jsonl")).unwrap();
        j.write_all(b"{\"seq\":2,\"sta").unwrap(); // torn line
        let id = s.info.id.clone();
        drop(s);
        let mut r = Session::open(&t.path().join("data"), &id, Arc::new(MemRegistry::default())).unwrap();
        r.rollback_all().unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"original");
        assert_eq!(fs::read(&m).unwrap(), b"mod");
    }

    #[test]
    fn later_edits_by_the_owner_survive_rollback() {
        let (t, mut s) = setup();
        let a = t.path().join("a.cfg");
        fs::write(&a, "original").unwrap();
        s.write_file(&a, b"repaired", "r").unwrap();
        fs::write(&a, "owner edit").unwrap();
        s.rollback_all().unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"original");
        assert_eq!(fs::read(t.path().join("a.cfg.changed-after-repair")).unwrap(), b"owner edit");
    }

    #[test]
    fn partial_rollback_and_registry() {
        let (t, mut s) = setup();
        s.registry.set(Hive::CurrentUser, "k", "n", "WIN98").unwrap();
        s.write_file(&t.path().join("keep.cfg"), b"1", "r").unwrap();
        let cp = s.checkpoint();
        s.delete_registry_value(Hive::CurrentUser, "k", "n", "r").unwrap();
        assert_eq!(s.registry.get(Hive::CurrentUser, "k", "n"), None);
        s.rollback_to(cp).unwrap();
        assert_eq!(s.registry.get(Hive::CurrentUser, "k", "n").as_deref(), Some("WIN98"));
        assert!(t.path().join("keep.cfg").exists());
    }
}
