//! What stands in for the queue while the state directory cannot be used (PROTOCOL.md section
//! 14.1): a lock that lets heavy commands go one at a time, and a record of the runs that started
//! outside the queue. Both are in a folder of their own beside the state directory, so that what
//! broke the one need not have broken the other.

use std::ffi::OsStr;
use std::fs::{DirBuilder, File};
use std::io::ErrorKind::{AlreadyExists, NotFound, PermissionDenied};
use std::io::{self, Seek};
use std::os::fd::AsFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use evenkeel_sys::fs::{Dir, OpenHow, real_uid, try_lock_exclusive, write_once};

use crate::spec::{Label, WallNs};

/// The file whose kernel lock the one heavy command holds.
const LOCK: &str = "lock";
/// One byte for each start outside the queue since the queue last let a run in.
const ROW: &str = "row";
/// One line for each start outside the queue, begun afresh once it is past [`MAX_STARTS`].
const STARTS: &str = "starts.jsonl";
const MAX_STARTS: u64 = 1 << 20;
/// The most of a reason a line keeps, so that a line stays one short write.
const MAX_WHY: usize = 1024;

/// The folder beside the state directory.
pub struct Spare(PathBuf);

/// The spare lock, held until it is dropped or its process ends.
pub struct Held(#[allow(dead_code)] File);

impl Spare {
    /// The folder beside `state_dir`: its path with `.spare` at the end. It is made when it is
    /// first needed.
    pub fn beside(state_dir: &Path) -> Spare {
        let mut path = state_dir.as_os_str().to_owned();
        path.push(".spare");
        Spare(path.into())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Takes the lock without waiting; `None` while another run holds it. An existing lock is
    /// opened for reading only, so that a sandbox that may not write here can still take it.
    pub fn try_lock(&self) -> io::Result<Option<Held>> {
        let file = self.open(LOCK, false)?;
        let taken = try_lock_exclusive(file.as_fd())?;
        Ok(taken.then_some(Held(file)))
    }

    /// Records that the run of `label` started outside the queue at `now`, because of `why`, and
    /// says how many have in a row: since the queue last let a run in.
    pub fn started(&self, label: &Label, why: &str, now: WallNs) -> io::Result<u64> {
        let mut row = self.open(ROW, true)?;
        write_once(row.as_fd(), b".")?;
        // Where its own byte ends, whoever writes beside it.
        let nth = row.stream_position()?;
        let mut log = self.open(STARTS, true)?;
        if log.metadata()?.len() > MAX_STARTS {
            self.dir()?.unlink(OsStr::new(STARTS))?;
            log = self.open(STARTS, true)?;
        }
        let why: String = why.chars().take(MAX_WHY).collect();
        let label = String::from_utf8_lossy(label.as_bytes());
        let line = serde_json::json!({ "time_ns": now.0, "label": label, "why": why });
        write_once(log.as_fd(), format!("{line}\n").as_bytes())?;
        Ok(nth)
    }

    /// The queue let a run in: the row of starts outside it is over.
    pub fn queue_works(&self) {
        let _ = std::fs::remove_file(self.0.join(ROW));
    }

    /// How many runs in a row have started outside the queue, and the file that names them.
    pub fn row(&self) -> (u64, PathBuf) {
        let row = std::fs::symlink_metadata(self.0.join(ROW));
        (row.map_or(0, |m| m.len()), self.0.join(STARTS))
    }

    /// The folder, made when it is missing. One that is another user's, or that others may write
    /// to, is refused: whoever can replace the lock can start everything at once.
    fn dir(&self) -> io::Result<Dir> {
        let mut make = DirBuilder::new();
        make.recursive(true).mode(0o700).create(&self.0)?;
        let dir = Dir::open(&self.0)?;
        let st = dir.stat()?;
        match st.uid == real_uid() && st.mode & 0o022 == 0 {
            true => Ok(dir),
            false => Err(io::Error::new(PermissionDenied, "others may write to it")),
        }
    }

    /// The file `name` of the folder, made when it is missing; to append to, or to lock.
    fn open(&self, name: &str, append: bool) -> io::Result<File> {
        let (dir, name) = (self.dir()?, OsStr::new(name));
        let open = |create_excl| {
            let how = OpenHow {
                write: append || create_excl,
                create_excl,
                append,
                mode: 0o600,
            };
            dir.open_at(name, how)
        };
        // Another run may make it or remove it between two tries.
        let mut opened = open(false);
        for create in [true, false, true] {
            match &opened {
                Err(e) if matches!(e.kind(), NotFound | AlreadyExists) => opened = open(create),
                _ => break,
            }
        }
        opened
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(tag: &str) -> (Scratch, Spare) {
        let name = format!("evenkeel-spare-{tag}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let spare = Spare::beside(&dir.join("state"));
        (Scratch(dir), spare)
    }

    /// The lock is one run's at a time, free again once it is let go, and taken through a file that
    /// may only be read. The folder is beside the state directory, not in it. Mutations: lock
    /// through one description shared by all; open the lock for writing.
    #[test]
    fn the_lock_is_one_runs_at_a_time() {
        let (at, spare) = scratch("lock");
        assert_eq!(spare.path(), at.0.join("state.spare"));
        let held = spare.try_lock().unwrap();
        assert!(held.is_some() && spare.try_lock().unwrap().is_none());
        drop(held);
        let lock = spare.path().join(LOCK);
        std::fs::set_permissions(lock, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(spare.try_lock().unwrap().is_some());
    }

    /// A folder others may write to, and a file in its place, are errors, never a lock. Mutation:
    /// leave out the check of the mode.
    #[test]
    fn a_folder_of_others_is_no_lock() {
        let (_at, spare) = scratch("others");
        std::fs::create_dir(spare.path()).unwrap();
        let open = std::fs::Permissions::from_mode(0o777);
        std::fs::set_permissions(spare.path(), open).unwrap();
        assert!(spare.try_lock().is_err());
        std::fs::remove_dir(spare.path()).unwrap();
        std::fs::write(spare.path(), "").unwrap();
        assert!(spare.try_lock().is_err());
    }

    /// Starts are counted in a row, each with a line of its own, until the queue lets a run in;
    /// asking for the count makes nothing. Mutation: count the lines instead, and the row never
    /// ends.
    #[test]
    fn starts_are_counted_until_the_queue_works() {
        let (_at, spare) = scratch("row");
        assert_eq!((spare.row().0, spare.path().exists()), (0, false));
        spare.queue_works();
        let label = Label::new(b"x \"y\"".to_vec()).unwrap();
        let start = |why: &str| spare.started(&label, why, WallNs(7)).unwrap();
        assert_eq!([start("disk\nfull"), start("b")], [1, 2]);
        spare.queue_works();
        assert_eq!((spare.row().0, start("c"), spare.row().0), (0, 1, 1));
        let text = std::fs::read_to_string(spare.row().1).unwrap();
        let lines: Vec<serde_json::Value> = (text.lines())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        let want = serde_json::json!({"time_ns": 7, "label": "x \"y\"", "why": "disk\nfull"});
        assert_eq!(lines.first(), Some(&want));
    }
}
