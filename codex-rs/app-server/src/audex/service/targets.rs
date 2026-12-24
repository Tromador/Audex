//! Resolving a target never opens it or reads directory entries.
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use serde::Deserialize;
use serde::Serialize;
use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Targets {
    /// The operator's selection, in order, canonicalised but never expanded.
    pub paths: Vec<PathBuf>,
    pub working_directories: Vec<PathBuf>,
}

// Deliberately no content-reading or directory-listing operation in this interface.
trait PathLookup {
    fn canonicalise(&self, path: &Path) -> std::io::Result<PathBuf>;
    fn is_directory(&self, path: &Path) -> std::io::Result<bool>;
}

struct LivePaths;
impl PathLookup for LivePaths {
    fn canonicalise(&self, path: &Path) -> std::io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn is_directory(&self, path: &Path) -> std::io::Result<bool> {
        Ok(std::fs::metadata(path)?.is_dir())
    }
}

pub fn resolve(paths: &[PathBuf]) -> Result<Targets> {
    resolve_with(paths, &LivePaths)
}

/// On a Linux host, drive-prefixed paths are opaque Zen Storage paths.
pub fn is_zen_storage_path(path: &Path) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// Normalise only drive-absolute paths; Linux filenames keep literal backslashes.
pub fn normalize_zen_storage_path(path: &Path) -> Option<PathBuf> {
    is_zen_storage_path(path).then(|| {
        PathBuf::from(
            path.to_str()
                .expect("checked UTF-8 drive path")
                .replace('\\', "/"),
        )
    })
}

impl Targets {
    pub fn has_remote(&self) -> bool {
        self.paths.iter().any(|path| is_zen_storage_path(path))
    }

    pub fn local_working_directories(&self) -> Vec<PathBuf> {
        self.working_directories
            .iter()
            .filter(|path| !is_zen_storage_path(path))
            .cloned()
            .collect()
    }
}

/// Remote target kinds have already been checked using Zen Storage metadata.
/// No remote path is ever canonicalised, listed or opened by the local host.
pub fn resolve_mixed(paths: &[PathBuf], remote_directories: &[Option<bool>]) -> Result<Targets> {
    ensure!(
        paths.len() == remote_directories.len(),
        "remote target metadata does not match target selection"
    );
    ensure!(!paths.is_empty(), "at least one audit target is required");
    let mut targets = Targets {
        paths: Vec::new(),
        working_directories: Vec::new(),
    };
    for (supplied, remote_directory) in paths.iter().zip(remote_directories) {
        let (path, directory) = if let Some(path) = normalize_zen_storage_path(supplied) {
            let is_directory = remote_directory.with_context(|| {
                format!(
                    "check Zen Storage metadata for audit target {}: target was not checked",
                    supplied.display()
                )
            })?;
            let directory = if is_directory {
                path.clone()
            } else {
                let name = path.to_str().expect("checked ASCII drive prefix");
                let slash = name.rfind('/').expect("drive path contains slash");
                let end = if slash == 2 { 3 } else { slash };
                PathBuf::from(&name[..end])
            };
            (path, directory)
        } else {
            ensure!(
                remote_directory.is_none(),
                "resolve audit target {}: unexpected Zen Storage metadata for local path",
                supplied.display()
            );
            resolve_local(supplied, &LivePaths)?
        };
        targets.paths.push(path);
        if !targets.working_directories.contains(&directory) {
            targets.working_directories.push(directory);
        }
    }
    Ok(targets)
}

fn resolve_with(paths: &[PathBuf], lookup: &impl PathLookup) -> Result<Targets> {
    ensure!(!paths.is_empty(), "at least one audit target is required");
    let mut targets = Targets {
        paths: Vec::new(),
        working_directories: Vec::new(),
    };
    for supplied in paths {
        let (path, directory) = resolve_local(supplied, lookup)?;
        targets.paths.push(path);
        if !targets.working_directories.contains(&directory) {
            targets.working_directories.push(directory);
        }
    }
    Ok(targets)
}

fn resolve_local(supplied: &Path, lookup: &impl PathLookup) -> Result<(PathBuf, PathBuf)> {
    let path = lookup
        .canonicalise(supplied)
        .with_context(|| format!("canonicalise audit target {}", supplied.display()))?;
    let directory = if lookup
        .is_directory(&path)
        .with_context(|| format!("stat audit target {}", supplied.display()))?
    {
        path.clone()
    } else {
        path.parent()
            .with_context(|| {
                format!(
                    "resolve containing directory for audit target {}",
                    supplied.display()
                )
            })?
            .to_path_buf()
    };
    Ok((path, directory))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn zen_storage_dispatch_keeps_drive_paths_opaque() -> Result<()> {
        assert!(is_zen_storage_path(Path::new("O:/src/repo")));
        assert!(is_zen_storage_path(Path::new("g:/My Drive/source")));
        assert!(is_zen_storage_path(Path::new("O:\\src")));
        assert!(!is_zen_storage_path(Path::new("/home/stef/source")));
        assert!(!is_zen_storage_path(Path::new(r"O:relative")));
        assert!(!is_zen_storage_path(Path::new(r"\\server\share")));
        assert_eq!(
            normalize_zen_storage_path(Path::new(r"/tmp/literal\name")),
            None
        );
        let paths = vec![
            PathBuf::from("O:/source.rs"),
            PathBuf::from("G:/My Drive/project"),
        ];
        let targets = resolve_mixed(&paths, &[Some(false), Some(true)])?;
        assert_eq!(targets.paths, paths);
        assert_eq!(
            targets.working_directories,
            vec![PathBuf::from("O:/"), PathBuf::from("G:/My Drive/project")]
        );
        assert!(targets.local_working_directories().is_empty());
        let targets = resolve_mixed(&[r"P:\My Drive\source.rs".into()], &[Some(false)])?;
        assert_eq!(targets.paths, vec![PathBuf::from("P:/My Drive/source.rs")]);
        assert_eq!(
            targets.working_directories,
            vec![PathBuf::from("P:/My Drive")]
        );
        Ok(())
    }

    #[test]
    fn later_local_failures_identify_the_operation_and_supplied_target() -> Result<()> {
        struct Lookup(bool);
        impl PathLookup for Lookup {
            fn canonicalise(&self, path: &Path) -> std::io::Result<PathBuf> {
                if self.0 && path == Path::new("later") {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "lookup sentinel",
                    ));
                }
                Ok(Path::new("/source").join(path))
            }
            fn is_directory(&self, path: &Path) -> std::io::Result<bool> {
                if !self.0 && path == Path::new("/source/later") {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "lookup sentinel",
                    ));
                }
                Ok(true)
            }
        }
        for (canonicalise, operation) in [(true, "canonicalise"), (false, "stat")] {
            let error =
                resolve_with(&["first".into(), "later".into()], &Lookup(canonicalise)).unwrap_err();
            assert_eq!(error.to_string(), format!("{operation} audit target later"));
            assert!(format!("{error:#}").contains("lookup sentinel"));
            assert!(error.downcast_ref::<std::io::Error>().is_some());
        }
        let temp = tempfile::tempdir()?;
        let missing = temp.path().join("later-missing");
        let error = resolve_mixed(
            &["P:/remote".into(), temp.path().into(), missing.clone()],
            &[Some(true), None, None],
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("canonicalise audit target {}", missing.display())
        );
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        Ok(())
    }

    #[test]
    fn target_resolution_only_canonicalises_and_stats_each_supplied_path() -> Result<()> {
        struct Lookup(RefCell<Vec<PathBuf>>);
        impl PathLookup for Lookup {
            fn canonicalise(&self, path: &Path) -> std::io::Result<PathBuf> {
                self.0.borrow_mut().push(path.to_path_buf());
                Ok(Path::new("/source").join(path))
            }
            fn is_directory(&self, path: &Path) -> std::io::Result<bool> {
                self.0.borrow_mut().push(path.to_path_buf());
                Ok(path == Path::new("/source/tree"))
            }
        }
        let lookup = Lookup(RefCell::new(Vec::new()));
        let supplied = vec!["tree".into(), "a.rs".into(), "b.rs".into(), "a.rs".into()];
        let result = resolve_with(&supplied, &lookup)?;
        assert_eq!(
            result.paths,
            supplied
                .iter()
                .map(|p| Path::new("/source").join(p))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            result.working_directories,
            vec![PathBuf::from("/source/tree"), PathBuf::from("/source")]
        );
        assert_eq!(
            *lookup.0.borrow(),
            supplied
                .iter()
                .flat_map(|p| [p.clone(), Path::new("/source").join(p)])
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn resolves_real_targets_when_directory_reads_are_denied() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let directory = temp.path().join("unreadable");
        std::fs::create_dir(&directory)?;
        let file = directory.join("named.rs");
        std::fs::write(&file, "operator-selected source")?;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o111))?;
        // Restore permissions even if the assertions fail, so TempDir can clean up.
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }
        let _restore = Restore(directory.clone());
        assert_eq!(
            std::fs::read_dir(&directory)
                .err()
                .expect("listing denied")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let resolved = resolve(&[directory.clone(), file.clone()])?;
        assert_eq!(resolved.paths, vec![directory.clone(), file]);
        assert_eq!(resolved.working_directories, vec![directory]);
        assert!(resolve(&[temp.path().join("missing")]).is_err());
        Ok(())
    }
}
