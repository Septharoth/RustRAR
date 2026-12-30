//! Wildcard matching with RAR's rules.

/// Matches one name against a mask of `*` and `?`, ignoring case.
pub fn matches(mask: &str, name: &str) -> bool {
    let mask: Vec<char> = mask.chars().flat_map(char::to_lowercase).collect();
    let name: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    // "*.*" means everything on Windows, with or without a dot.
    if mask == ['*', '.', '*'] {
        return true;
    }
    // "name." matches names without an extension.
    if mask.last() == Some(&'.') && !name.contains(&'.') {
        return glob(&mask[..mask.len() - 1], &name);
    }
    glob(&mask, &name)
}

fn glob(mask: &[char], name: &[char]) -> bool {
    let (mut m, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if m < mask.len() && mask[m] == '*' {
            star = Some((m, n));
            m += 1;
        } else if m < mask.len() && (mask[m] == '?' || mask[m] == name[n]) {
            m += 1;
            n += 1;
        } else if let Some((sm, sn)) = star {
            m = sm + 1;
            n = sn + 1;
            star = Some((sm, n));
        } else {
            return false;
        }
    }
    mask[m..].iter().all(|&c| c == '*')
}

pub fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?'])
}

pub fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim_start_matches("./").trim_end_matches('/').to_string()
}

/// Whether an archived path is selected by a mask typed by the user.
///
/// - `*.txt` matches by name in any folder.
/// - `docs` selects the file, or the folder and everything in it.
/// - `docs/*.txt` matches in that folder, and its subfolders when `recurse`.
pub fn selects(mask: &str, path: &str, recurse: bool) -> bool {
    let mask = normalize(mask);
    if mask.is_empty() || mask == "*" || mask == "*.*" {
        return true;
    }
    let lower_path = path.to_lowercase();
    if !has_wildcard(&mask) {
        let mask = mask.to_lowercase();
        return lower_path == mask
            || lower_path.strip_prefix(&mask).is_some_and(|rest| rest.starts_with('/'));
    }
    let (mask_dir, mask_name) = mask.rsplit_once('/').unwrap_or(("", &mask));
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    if !matches(mask_name, name) {
        return false;
    }
    if mask_dir.is_empty() {
        return true;
    }
    // "*/name" is for names inside some folder.
    let same = !dir.is_empty() && matches(mask_dir, dir);
    same || recurse && dir.to_lowercase().starts_with(&(mask_dir.to_lowercase() + "/"))
}

/// The masks of `-x` and `-n`. They differ from [`selects`] in where they look:
///
/// - `name` means that file or folder at the top only.
/// - `*.txt` matches names in any folder, `docs/*.txt` in `docs` and below.
/// - `*/name` matches in any folder including the top.
/// - `*tmp*/` matches folders, and so everything in them.
pub fn filters(mask: &str, path: &str, is_dir: bool) -> bool {
    let folders_only = mask.ends_with(['/', '\\']) && has_wildcard(mask);
    let mask = normalize(mask);
    if !has_wildcard(&mask) {
        return selects(&mask, path, false);
    }
    let (mask_dir, mask_name) = mask.rsplit_once('/').unwrap_or(("*", &mask));
    let fits = |path: &str| {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        matches(mask_name, name)
            && (matches(mask_dir, dir) || dir.to_lowercase().starts_with(&(mask_dir.to_lowercase() + "/")))
    };
    if !folders_only {
        return fits(path);
    }
    let parents = path.match_indices('/').map(|(at, _)| &path[..at]);
    parents.into_iter().chain(is_dir.then_some(path)).any(fits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(matches("*.TXT", "read.me.txt"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "ac"));
        assert!(matches("*.*", "Makefile"));
        assert!(matches("*.", "Makefile"));
        assert!(!matches("*.", "a.txt"));
        assert!(matches("*a*b*", "xxaxxbxx"));
    }
    #[test]
    fn selection() {
        assert!(selects("docs", "docs/a/b.txt", false));
        assert!(selects("docs\\", "Docs", false));
        assert!(!selects("docs", "docs2/a", false));
        assert!(selects("*.txt", "docs/a.txt", false));
        assert!(selects("docs/*.txt", "docs/a.txt", false));
        assert!(!selects("docs/*.txt", "docs/x/a.txt", false));
        assert!(selects("docs/*.txt", "docs/x/a.txt", true));
        assert!(!selects("*/a.txt", "a.txt", false));
    }
    #[test]
    fn filtering() {
        assert!(filters("a.txt", "a.txt", false) && !filters("a.txt", "docs/a.txt", false));
        assert!(filters("*\\a.txt", "a.txt", false) && filters("*\\a.txt", "x/y/a.txt", false));
        assert!(filters("docs", "docs/a/b", false) && !filters("docs", "x/docs", true));
        assert!(filters("docs\\*.txt", "docs/sub/a.txt", false));
        assert!(filters("*tmp*\\", "x/mytmp/a", false) && filters("*tmp*\\", "x/mytmp", true));
        assert!(!filters("*tmp*\\", "x/mytmp", false));
        assert!(!filters("*tmp*", "mytmp/a", false));
    }
}
