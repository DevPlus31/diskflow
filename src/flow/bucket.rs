//! Mapping changed paths to the directories they are grouped under.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};

/// The directory a change is attributed to: the changed path's parent, relative to `root`,
/// cut to its first `depth` components. Changes directly in the root group under `"."`.
#[must_use]
pub fn bucket_for(root: &Path, path: &Path, depth: usize) -> PathBuf {
    if relative_to(root, path).is_some_and(|rest| rest.as_os_str().is_empty()) {
        return PathBuf::from(".");
    }
    let parent = path.parent().unwrap_or(path);
    let relative = relative_to(root, parent).unwrap_or(parent);
    let bucket: PathBuf = relative.components().take(depth).collect();
    if bucket.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        bucket
    }
}

/// Like [`bucket_for`], but `None` for paths outside `root`.
///
/// Traced paths come from anywhere on the system; only those under the watched root are shown.
#[must_use]
pub fn bucket_within(root: &Path, path: &Path, depth: usize) -> Option<PathBuf> {
    relative_to(root, path).map(|_| bucket_for(root, path, depth))
}

/// `path` relative to `root`, or `None` when it lies outside. Windows paths compare without
/// regard to case, as Windows itself does; elsewhere case matters.
fn relative_to<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    if cfg!(windows) {
        strip_prefix_ignoring_case(root, path)
    } else {
        path.strip_prefix(root).ok()
    }
}

/// Like [`Path::strip_prefix`], comparing components without regard to ASCII case.
fn strip_prefix_ignoring_case<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    let mut rest = path.components();
    for want in root.components() {
        let got = rest.next()?;
        if !got.as_os_str().eq_ignore_ascii_case(want.as_os_str()) {
            return None;
        }
    }
    Some(rest.as_path())
}

pub(crate) fn path_id(dir: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    dir.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_insensitive_prefix_matches_whole_components() {
        fn strip(path: &str) -> Option<&Path> {
            strip_prefix_ignoring_case(Path::new("/Users/Me/Projects"), Path::new(path))
        }
        assert_eq!(strip("/users/me/projects/app/x"), Some(Path::new("app/x")));
        assert_eq!(strip("/Users/Me/Projects"), Some(Path::new("")));
        assert_eq!(strip("/Users/Me/Projects-old/x"), None);
        assert_eq!(strip("/Users/Me"), None);
    }
}
