use anyhow::{Context, Result, bail};
use std::{
    env, fs,
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

enum RuntimeRoot {
    Xdg(PathBuf),
    Temp(PathBuf),
}

impl RuntimeRoot {
    fn from_env() -> Self {
        match env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            Some(path) if path.is_absolute() => Self::Xdg(path),
            _ => Self::Temp(env::temp_dir()),
        }
    }

    fn base(&self, uid: libc::uid_t) -> PathBuf {
        match self {
            Self::Xdg(path) => path.clone(),
            Self::Temp(path) => path.join(format!("mumbl-{uid}")),
        }
    }

    fn ensure_dir(&self, uid: libc::uid_t) -> Result<PathBuf> {
        let base = self.base(uid);
        match self {
            Self::Xdg(_) => {
                // The session owns this directory. Only Mumbl's child is ours to chmod.
                let meta = fs::symlink_metadata(&base)
                    .with_context(|| format!("inspect XDG runtime directory {}", base.display()))?;
                if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
                    bail!(
                        "{} must be a directory owned by uid {uid} and writable only by its owner",
                        base.display()
                    );
                }
            }
            Self::Temp(tmp) => {
                // A shared temp directory needs the sticky bit to protect the per-user name.
                let meta = fs::symlink_metadata(tmp)
                    .with_context(|| format!("inspect temporary directory {}", tmp.display()))?;
                if !meta.is_dir()
                    || (meta.uid() != uid && meta.uid() != 0)
                    || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
                {
                    bail!(
                        "{} must be a temporary directory owned by uid {uid} or root, with the sticky bit set if shared for writing",
                        tmp.display()
                    );
                }
                ensure_private_dir(&base, uid)?;
            }
        }
        let dir = base.join("mumbl");
        ensure_private_dir(&dir, uid)?;
        Ok(dir)
    }

    fn socket_path(&self, uid: libc::uid_t) -> Result<PathBuf> {
        let socket = self.ensure_dir(uid)?.join("control.sock");
        // Older runtime directories may already contain an entry with this name.
        match fs::symlink_metadata(&socket) {
            Ok(meta) if !meta.file_type().is_socket() || meta.uid() != uid => {
                bail!(
                    "expected a Unix socket owned by uid {uid} at {}",
                    socket.display()
                );
            }
            Err(err) if err.kind() != ErrorKind::NotFound => {
                Err(err).with_context(|| format!("inspect control socket {}", socket.display()))
            }
            _ => Ok(socket),
        }
    }
}

fn effective_uid() -> libc::uid_t {
    unsafe { libc::geteuid() }
}

/// The configured path for diagnostics, without creating anything on disk.
pub fn runtime_dir() -> PathBuf {
    RuntimeRoot::from_env().base(effective_uid()).join("mumbl")
}

/// Prepare the private directory before writing runtime files.
pub fn ensure_runtime_dir() -> Result<PathBuf> {
    RuntimeRoot::from_env().ensure_dir(effective_uid())
}

/// A checked path for binding or connecting to Mumbl's control socket.
pub fn socket_path() -> Result<PathBuf> {
    RuntimeRoot::from_env().socket_path(effective_uid())
}

fn ensure_private_dir(path: &Path, uid: libc::uid_t) -> Result<()> {
    if let Err(err) = fs::DirBuilder::new().mode(0o700).create(path)
        && err.kind() != ErrorKind::AlreadyExists
    {
        return Err(err).with_context(|| format!("create runtime directory {}", path.display()));
    }
    // Check ownership and tighten older installations through the same directory handle.
    let dir = fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| {
            format!(
                "open runtime directory {} without following symlinks",
                path.display()
            )
        })?;
    let meta = dir.metadata()?;
    if meta.uid() != uid {
        bail!(
            "runtime directory {} is not owned by uid {uid}",
            path.display()
        );
    }
    if meta.mode() & 0o7777 != 0o700 {
        dir.set_permissions(fs::Permissions::from_mode(0o700))
            .with_context(|| format!("protect runtime directory {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_temp_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn fallback_creates_private_directories_and_tightens_owned_legacy_directories() {
        let tmp = private_temp_dir();
        let uid = effective_uid();
        let root = RuntimeRoot::Temp(tmp.path().into());
        let base = tmp.path().join(format!("mumbl-{uid}"));
        let dir = base.join("mumbl");
        assert_eq!(root.ensure_dir(uid).unwrap(), dir);
        for path in [&base, &dir] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o7777, 0o700);
        }

        fs::set_permissions(&base, fs::Permissions::from_mode(0o775)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(root.ensure_dir(uid).unwrap(), dir);
        for path in [&base, &dir] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o7777, 0o700);
        }
    }

    #[test]
    fn fallback_rejects_symlinks_at_either_directory() {
        for link_base in [true, false] {
            let tmp = private_temp_dir();
            let uid = effective_uid();
            let root = RuntimeRoot::Temp(tmp.path().into());
            let base = root.base(uid);
            let link = if link_base {
                base
            } else {
                fs::create_dir(&base).unwrap();
                base.join("mumbl")
            };
            let target = tmp.path().join("target");
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(root.ensure_dir(uid).is_err());
            assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o750);
            assert!(!target.join("mumbl").exists());
        }
    }

    #[test]
    fn existing_runtime_directory_with_a_foreign_owner_is_refused_before_chmod() {
        let tmp = private_temp_dir();
        let dir = tmp.path().join("existing");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        // Supply a different effective uid so the ownership check also runs in unprivileged CI.
        let other_uid = fs::metadata(&dir).unwrap().uid() ^ 1;
        let err = ensure_private_dir(&dir, other_uid).unwrap_err();
        assert!(err.to_string().contains("not owned by uid"));
        assert_eq!(fs::metadata(dir).unwrap().mode() & 0o7777, 0o755);
    }

    #[test]
    fn shared_temp_root_requires_the_sticky_bit() {
        let tmp = private_temp_dir();
        let shared = tmp.path().join("shared");
        let uid = effective_uid();
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let fallback = RuntimeRoot::Temp(shared.clone());
        assert!(fallback.ensure_dir(uid).is_err());
        assert!(!fallback.base(uid).exists());
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        assert!(fallback.ensure_dir(uid).is_ok());
    }

    #[test]
    fn xdg_root_is_validated_without_changing_its_permissions() {
        let tmp = private_temp_dir();
        let path = tmp.path().join("xdg");
        fs::create_dir(&path).unwrap();
        let uid = effective_uid();
        let xdg = RuntimeRoot::Xdg(path.clone());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(xdg.ensure_dir(uid).is_err());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o770);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(xdg.ensure_dir(uid).unwrap(), path.join("mumbl"));
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o750);
    }

    #[test]
    fn control_socket_accepts_an_owned_socket_and_rejects_a_symlink_to_one() {
        let tmp = private_temp_dir();
        let root = RuntimeRoot::Xdg(tmp.path().into());
        let uid = effective_uid();
        let socket = root.socket_path(uid).unwrap();
        let other = tmp.path().join("other.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&other).unwrap();
        std::os::unix::fs::symlink(&other, &socket).unwrap();
        assert!(root.socket_path(uid).is_err());
        fs::remove_file(&socket).unwrap();
        fs::rename(&other, &socket).unwrap();
        assert_eq!(root.socket_path(uid).unwrap(), socket);
    }
}
