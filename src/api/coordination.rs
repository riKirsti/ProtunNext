//! Each account has an activity marker and a separate cache writer lease.
//! A connection announces itself before waiting so queued jobs cannot starve it.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// A host can supply an OS-specific lease. Its lifetime is the exclusion interval.
pub trait LockGuard: Send {}
impl LockGuard for File {}
pub type Lease = Box<dyn LockGuard>;

pub trait CoordinationBackend: Send + Sync {
    /// Return immediately, with no guard if another owner holds this name.
    fn try_lock(&self, name: &str) -> io::Result<Option<Lease>>;
}

struct Directory(PathBuf);

#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct Coordinator(Arc<dyn CoordinationBackend>);

impl Coordinator {
    pub fn with_backend(backend: Arc<dyn CoordinationBackend>) -> Arc<Self> {
        Arc::new(Self(backend))
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl Coordinator {
    #[cfg_attr(feature = "uniffi", uniffi::constructor)]
    pub fn file_based(dir: String) -> Arc<Self> {
        Self::with_backend(Arc::new(Directory(dir.into())))
    }
}

#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Coordination {
    pub coordinator: Arc<Coordinator>,
    pub user_id: String,
}

impl std::fmt::Debug for Coordination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Coordination(..)")
    }
}

#[derive(Clone, Copy)]
enum Role {
    Active,
    Writer,
}

impl CoordinationBackend for Directory {
    fn try_lock(&self, name: &str) -> io::Result<Option<Lease>> {
        fs::create_dir_all(&self.0)?;
        let path = self.0.join(name);
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .or_else(|_| File::open(&path))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Box::new(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}
impl Coordination {
    fn name(&self, role: Role) -> String {
        let ext = match role {
            Role::Active => "active",
            Role::Writer => "writer",
        };
        format!("pn-{:x}.{ext}", Sha256::digest(self.user_id.as_bytes()))
    }

    fn claim(&self, role: Role) -> io::Result<Option<Lease>> {
        self.coordinator.0.try_lock(&self.name(role))
    }

    fn wait(&self, role: Role, budget: Duration, stop: &AtomicBool) -> io::Result<Option<Lease>> {
        Self::retry(budget, stop, || self.claim(role))
    }

    fn retry(
        budget: Duration,
        stop: &AtomicBool,
        mut attempt: impl FnMut() -> io::Result<Option<Lease>>,
    ) -> io::Result<Option<Lease>> {
        let end = Instant::now() + budget;
        while !stop.load(Ordering::Acquire) {
            if let Some(lease) = attempt()? {
                return Ok(Some(lease));
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(10)));
        }
        Ok(None)
    }

    pub(super) fn enter_connection(&self, stop: &AtomicBool) -> Option<Lease> {
        let marker = self
            .wait(Role::Active, Duration::from_secs(1), stop)
            .ok()??;
        let _ = self.wait(Role::Writer, Duration::from_millis(500), stop);
        Some(marker)
    }

    #[cfg(feature = "local-agent")]
    pub(super) fn busy(&self) -> io::Result<bool> {
        self.claim(Role::Active).map(|lease| lease.is_none())
    }

    #[cfg(feature = "local-agent")]
    pub(super) fn write_slot(&self) -> io::Result<Lease> {
        self.wait_writer(|| {})
    }

    #[cfg(feature = "local-agent")]
    fn wait_writer(&self, mut announce: impl FnMut()) -> io::Result<Lease> {
        Self::retry(Duration::from_secs(160), &AtomicBool::new(false), || {
            announce();
            self.claim(Role::Writer)
        })?
        .ok_or(io::ErrorKind::TimedOut.into())
    }

    #[cfg(feature = "local-agent")]
    pub(super) fn erase(&self, cache: &dyn super::types::PersistentCache) {
        // Prevent a delayed writer from restoring credentials after logout.
        // A busy probe may briefly own the marker. Retry while waiting for
        // the writer, but never wait on a live connection alone.
        let mut marker = None;
        let writer = self.wait_writer(|| {
            if marker.is_none() {
                marker = self.claim(Role::Active).ok().flatten();
            }
        });
        match writer {
            Ok(_exclusive) => cache.clear_all(),
            Err(_) => {
                log::warn!("cache cleanup could not acquire a writer lease");
                cache.clear_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    fn account(root: &std::path::Path, user: &str) -> Coordination {
        Coordination {
            coordinator: Coordinator::file_based(root.to_str().unwrap().into()),
            user_id: user.into(),
        }
    }
    #[cfg(feature = "local-agent")]
    #[test]
    fn logout_retries_after_a_busy_probe_releases_the_marker() {
        struct Contention {
            dir: Directory,
            probe: AtomicBool,
            writer: AtomicBool,
        }
        impl CoordinationBackend for Contention {
            fn try_lock(&self, name: &str) -> io::Result<Option<Lease>> {
                let active = name.ends_with(".active");
                let first = if active { &self.probe } else { &self.writer };
                if first.swap(false, Ordering::Relaxed) {
                    // A probe and a writer each overlap the first attempt only.
                    let _held = self.dir.try_lock(name)?.unwrap();
                    return self.dir.try_lock(name);
                }
                if !active {
                    let marker = name.replace(".writer", ".active");
                    assert!(self.dir.try_lock(&marker)?.is_none());
                }
                self.dir.try_lock(name)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let scope = Coordination {
            coordinator: Coordinator::with_backend(Arc::new(Contention {
                dir: Directory(dir.path().into()),
                probe: AtomicBool::new(true),
                writer: AtomicBool::new(true),
            })),
            user_id: "test".into(),
        };
        scope.erase(&super::super::cache::MemoryCache::default());
        assert!(!scope.busy().unwrap());
    }

    #[test]
    fn account_paths_and_leases_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let a = account(dir.path(), "../private");
        let b = account(dir.path(), "isolated");
        for role in [Role::Active, Role::Writer] {
            let path = dir.path().join(a.name(role));
            assert_eq!(path.parent().unwrap(), dir.path());
            assert!(
                !path
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .contains("private")
            );
            assert_eq!(
                path,
                dir.path()
                    .join(account(dir.path(), "../private").name(role))
            );
            let held = a.claim(role).unwrap().unwrap();
            assert!(a.claim(role).unwrap().is_none());
            assert!(b.claim(role).unwrap().is_some());
            drop(held);
            let original = fs::metadata(&path).unwrap().permissions();
            let mut limited = original.clone();
            limited.set_readonly(true);
            fs::set_permissions(&path, limited).unwrap();
            let second = a.claim(role).unwrap().unwrap();
            assert!(a.claim(role).unwrap().is_none());
            drop(second);
            fs::set_permissions(path, original).unwrap();
        }
    }
    #[test]
    fn pending_writer_yields_to_connection_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let a = account(dir.path(), "one");
        let held = a.claim(Role::Writer).unwrap().unwrap();
        let stop = AtomicBool::new(false);
        let start = Instant::now();
        assert!(
            a.wait(Role::Writer, Duration::from_millis(25), &stop)
                .unwrap()
                .is_none()
        );
        assert!(start.elapsed() >= Duration::from_millis(25));
        std::thread::scope(|s| {
            let (marker, rx) = mpsc::channel();
            let aa = &a;
            let flag = &stop;
            s.spawn(move || {
                let guard = aa.enter_connection(flag);
                marker.send(guard).unwrap()
            });
            let end = Instant::now() + Duration::from_secs(2);
            while a.claim(Role::Active).unwrap().is_some() {
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(rx.try_recv().is_err());
            drop(held);
            let active = rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
            assert!(a.claim(Role::Active).unwrap().is_none());
            let stopped = AtomicBool::new(true);
            assert!(a.enter_connection(&stopped).is_none());
            drop(active);
            assert!(a.enter_connection(&stop).is_some());
        });
    }
    #[test]
    fn connection_wait_is_bounded_even_if_the_writer_stalls() {
        let dir = tempfile::tempdir().unwrap();
        let a = account(dir.path(), "one");
        let _held = a.claim(Role::Writer).unwrap().unwrap();
        let start = Instant::now();
        let _active = a.enter_connection(&AtomicBool::new(false)).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(500));
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(a.enter_connection(&AtomicBool::new(false)).is_none());
        let bad = account(&dir.path().join(a.name(Role::Writer)), "bad");
        assert!(bad.claim(Role::Active).is_err());
        assert!(bad.enter_connection(&AtomicBool::new(false)).is_none());
    }
    #[test]
    fn process_exit_releases_activity_without_unlinking() {
        const VAR: &str = "PN_TEST_LEASE_DIR";
        if let Some(path) = std::env::var_os(VAR) {
            let a = account(std::path::Path::new(&path), "child");
            let _hold = a.claim(Role::Active).unwrap().unwrap();
            fs::write(PathBuf::from(path).join("ready"), []).unwrap();
            std::thread::sleep(Duration::from_secs(8));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let a = account(dir.path(), "child");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "api::coordination::tests::process_exit_releases_activity_without_unlinking",
            ])
            .env(VAR, dir.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let limit = Instant::now() + Duration::from_secs(5);
        while !dir.path().join("ready").exists() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(10));
        }
        let blocked = a.claim(Role::Active).unwrap().is_none();
        let _ = child.kill();
        child.wait().unwrap();
        assert!(blocked);
        assert!(a.claim(Role::Active).unwrap().is_some());
    }
}
