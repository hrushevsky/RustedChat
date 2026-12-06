//! Path sandbox: every path a tool touches must resolve inside the project root.

use std::path::{Component, Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SandboxError {
    #[error("project root '{0}' is not an accessible directory")]
    BadRoot(String),
    #[error(
        "path '{0}' contains '..', which is not allowed; use paths relative to the project root"
    )]
    ParentDir(String),
    #[error("path '{0}' is outside the project folder (symlinks that leave it are rejected too)")]
    Outside(String),
    #[error("path '{0}' does not exist")]
    NotFound(String),
    #[error("invalid path '{0}'")]
    Invalid(String),
    #[error("path '{0}' is inside .git, which tools may not modify")]
    GitDir(String),
}

/// A canonical project root plus the rules for resolving paths against it.
#[derive(Debug, Clone)]
pub struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    pub fn new(root: &Path) -> Result<Self, SandboxError> {
        let root = root
            .canonicalize()
            .map_err(|_| SandboxError::BadRoot(root.display().to_string()))?;
        if !root.is_dir() {
            return Err(SandboxError::BadRoot(root.display().to_string()));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves an existing path. Accepts paths relative to the root and
    /// absolute paths that point inside it. The result is canonical, so
    /// symlinks are fully resolved before the containment check.
    pub fn resolve(&self, input: &str) -> Result<PathBuf, SandboxError> {
        let input = input.trim();
        if input.contains('\0') {
            return Err(SandboxError::Invalid(input.replace('\0', "")));
        }
        if input.is_empty() || input == "." {
            return Ok(self.root.clone());
        }
        let path = Path::new(input);
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(SandboxError::ParentDir(input.to_string()));
        }
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let canonical = joined.canonicalize().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => SandboxError::NotFound(input.to_string()),
            _ => SandboxError::Invalid(input.to_string()),
        })?;
        if canonical.starts_with(&self.root) {
            Ok(canonical)
        } else {
            Err(SandboxError::Outside(input.to_string()))
        }
    }

    /// Resolves an existing file that is about to be modified; like
    /// [`resolve`](Self::resolve) but refuses anything inside `.git`.
    pub fn resolve_for_edit(&self, input: &str) -> Result<PathBuf, SandboxError> {
        let abs = self.resolve(input)?;
        let rel = abs.strip_prefix(&self.root).unwrap_or(&abs);
        if rel.components().any(|c| c.as_os_str() == ".git") {
            return Err(SandboxError::GitDir(input.trim().to_string()));
        }
        Ok(abs)
    }

    /// Resolves a path that may not exist yet, for writing. The deepest existing
    /// ancestor is canonicalized and must lie inside the root (so symlinked
    /// directories cannot lead out); the missing remainder may only consist of
    /// plain names. An existing target must resolve inside the root as well.
    /// Writing into `.git` is refused.
    pub fn resolve_for_write(&self, input: &str) -> Result<PathBuf, SandboxError> {
        let input = input.trim();
        if input.contains('\0') {
            return Err(SandboxError::Invalid(input.replace('\0', "")));
        }
        if input.is_empty() || input == "." {
            return Err(SandboxError::Invalid(input.to_string()));
        }
        let path = Path::new(input);
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(SandboxError::ParentDir(input.to_string()));
        }
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };

        // Split into the deepest existing ancestor and the missing remainder.
        let mut existing = joined.clone();
        let mut missing: Vec<std::ffi::OsString> = Vec::new();
        while !existing.exists() {
            // `exists()` follows symlinks; a dangling symlink counts as missing,
            // so also stop when the entry itself is a symlink.
            if existing.symlink_metadata().is_ok() {
                return Err(SandboxError::Outside(input.to_string()));
            }
            let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
                return Err(SandboxError::Invalid(input.to_string()));
            };
            missing.push(name);
            if !existing.pop() {
                return Err(SandboxError::Invalid(input.to_string()));
            }
        }
        let mut resolved = existing
            .canonicalize()
            .map_err(|_| SandboxError::Invalid(input.to_string()))?;
        if !resolved.starts_with(&self.root) {
            return Err(SandboxError::Outside(input.to_string()));
        }
        if !missing.is_empty() && !resolved.is_dir() {
            // e.g. "notes.txt/sub.txt" where notes.txt is a file
            return Err(SandboxError::Invalid(input.to_string()));
        }
        for name in missing.into_iter().rev() {
            resolved.push(name);
        }
        let rel = resolved.strip_prefix(&self.root).unwrap_or(&resolved);
        if rel.components().any(|c| c.as_os_str() == ".git") {
            return Err(SandboxError::GitDir(input.to_string()));
        }
        Ok(resolved)
    }

    /// Path relative to the root, with forward slashes (`.` for the root itself).
    pub fn relative(&self, absolute: &Path) -> String {
        match absolute.strip_prefix(&self.root) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
            Ok(rel) => rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => absolute.display().to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, tempfile::TempDir, Sandbox) {
        let project = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(project.path().join("src")).expect("mkdir");
        std::fs::write(project.path().join("src/main.rs"), "fn main() {}\n").expect("write");
        std::fs::write(outside.path().join("secret.txt"), "top secret").expect("write");
        let sandbox = Sandbox::new(project.path()).expect("sandbox");
        (project, outside, sandbox)
    }

    #[test]
    fn resolves_relative_and_root_paths() {
        let (_p, _o, sb) = fixture();
        assert_eq!(sb.resolve("").expect("root"), sb.root());
        assert_eq!(sb.resolve(".").expect("root"), sb.root());
        let main = sb.resolve("src/main.rs").expect("file");
        assert!(main.ends_with("src/main.rs"));
        assert_eq!(sb.relative(&main), "src/main.rs");
        assert_eq!(sb.relative(sb.root()), ".");
        assert!(sb.resolve("./src//main.rs").is_ok());
    }

    #[test]
    fn rejects_parent_dir_components() {
        let (_p, _o, sb) = fixture();
        assert!(matches!(
            sb.resolve("../x"),
            Err(SandboxError::ParentDir(_))
        ));
        assert!(matches!(
            sb.resolve("src/../../etc/passwd"),
            Err(SandboxError::ParentDir(_))
        ));
        // Even a '..' that would stay inside is refused: one simple rule.
        assert!(matches!(
            sb.resolve("src/../src"),
            Err(SandboxError::ParentDir(_))
        ));
    }

    #[test]
    fn absolute_paths_must_be_inside_the_root() {
        let (_p, outside, sb) = fixture();
        let inside = sb.root().join("src/main.rs");
        assert!(sb.resolve(inside.to_str().expect("utf8")).is_ok());
        let secret = outside.path().join("secret.txt");
        assert!(matches!(
            sb.resolve(secret.to_str().expect("utf8")),
            Err(SandboxError::Outside(_))
        ));
        assert!(matches!(
            sb.resolve("/etc/passwd"),
            Err(SandboxError::Outside(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_that_escape_the_root() {
        let (project, outside, sb) = fixture();
        std::os::unix::fs::symlink(outside.path(), project.path().join("link_dir"))
            .expect("symlink");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            project.path().join("link_file"),
        )
        .expect("symlink");
        assert!(matches!(
            sb.resolve("link_dir"),
            Err(SandboxError::Outside(_))
        ));
        assert!(matches!(
            sb.resolve("link_dir/secret.txt"),
            Err(SandboxError::Outside(_))
        ));
        assert!(matches!(
            sb.resolve("link_file"),
            Err(SandboxError::Outside(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn allows_symlinks_that_stay_inside() {
        let (project, _o, sb) = fixture();
        std::os::unix::fs::symlink(project.path().join("src"), project.path().join("alias"))
            .expect("symlink");
        let resolved = sb.resolve("alias/main.rs").expect("inside link");
        assert_eq!(sb.relative(&resolved), "src/main.rs");
    }

    #[test]
    fn reports_missing_and_invalid_paths() {
        let (_p, _o, sb) = fixture();
        assert!(matches!(
            sb.resolve("nope.txt"),
            Err(SandboxError::NotFound(_))
        ));
        assert!(matches!(sb.resolve("a\0b"), Err(SandboxError::Invalid(_))));
        assert!(matches!(
            Sandbox::new(Path::new("/definitely/not/here")),
            Err(SandboxError::BadRoot(_))
        ));
    }

    #[test]
    fn write_paths_may_not_exist_yet_but_must_stay_inside() {
        let (_p, outside, sb) = fixture();
        let new_file = sb.resolve_for_write("src/new.rs").expect("new file");
        assert_eq!(sb.relative(&new_file), "src/new.rs");
        let deep = sb.resolve_for_write("a/b/c.txt").expect("new dirs");
        assert_eq!(sb.relative(&deep), "a/b/c.txt");
        assert!(sb.resolve_for_write("src/main.rs").is_ok(), "existing file");
        assert!(matches!(
            sb.resolve_for_write("../x"),
            Err(SandboxError::ParentDir(_))
        ));
        assert!(matches!(
            sb.resolve_for_write("/tmp/x.txt"),
            Err(SandboxError::Outside(_))
        ));
        let target = outside.path().join("new.txt");
        assert!(matches!(
            sb.resolve_for_write(target.to_str().expect("utf8")),
            Err(SandboxError::Outside(_))
        ));
        assert!(sb.resolve_for_write("").is_err());
        assert!(sb.resolve_for_write(".").is_err());
    }

    #[test]
    fn git_directory_is_off_limits_for_writes() {
        let (project, _o, sb) = fixture();
        std::fs::create_dir(project.path().join(".git")).expect("mkdir");
        assert!(matches!(
            sb.resolve_for_write(".git/config"),
            Err(SandboxError::GitDir(_))
        ));
        assert!(matches!(
            sb.resolve_for_write(".git/hooks/pre-commit"),
            Err(SandboxError::GitDir(_))
        ));
        assert!(sb.resolve_for_write(".gitignore").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn write_paths_cannot_escape_through_symlinks() {
        let (project, outside, sb) = fixture();
        std::os::unix::fs::symlink(outside.path(), project.path().join("link_dir"))
            .expect("symlink");
        // New file below a symlinked directory that leads outside.
        assert!(matches!(
            sb.resolve_for_write("link_dir/new.txt"),
            Err(SandboxError::Outside(_))
        ));
        // Existing symlinked file pointing outside.
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            project.path().join("link_file"),
        )
        .expect("symlink");
        assert!(matches!(
            sb.resolve_for_write("link_file"),
            Err(SandboxError::Outside(_))
        ));
        // Dangling symlink: must not be written through.
        std::os::unix::fs::symlink(
            outside.path().join("does_not_exist.txt"),
            project.path().join("dangling"),
        )
        .expect("symlink");
        assert!(matches!(
            sb.resolve_for_write("dangling"),
            Err(SandboxError::Outside(_))
        ));
    }
}
