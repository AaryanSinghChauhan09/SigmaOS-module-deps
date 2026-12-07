//! Kernel module dependency files (`modules.dep`, `modules.alias`,
//! `modules.softdep`, `modules.builtin`) — the text formats depmod(8)
//! writes under `/lib/modules/<kver>/` and modprobe(8) consumes.
//!
//! Unlike `modules.dep.bin`, these text files are stable, diffable, and
//! parseable without kmod — matching what a SigmaOS initramfs builder or
//! `modprobe` replacement needs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// Errors parsing or resolving module metadata.
#[derive(Debug)]
pub enum DepFileError {
    /// Malformed line (missing module path before `:`).
    MalformedLine {
        line: usize,
        text: String,
    },
    /// `resolve` was asked for a module absent from the dep file.
    MissingModule(String),
    /// Dependency cycle detected among the requested modules.
    Cycle(Vec<String>),
    Io(std::io::Error),
}

impl fmt::Display for DepFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DepFileError::MalformedLine { line, text } => {
                write!(f, "malformed line {line}: {text:?}")
            }
            DepFileError::MissingModule(m) => write!(f, "module not in dep file: {m}"),
            DepFileError::Cycle(ms) => write!(f, "dependency cycle: {}", ms.join(" -> ")),
            DepFileError::Io(e) => write!(f, "i/o error: {e}"),
        }
    }
}
impl std::error::Error for DepFileError {}
impl From<std::io::Error> for DepFileError {
    fn from(e: std::io::Error) -> Self {
        DepFileError::Io(e)
    }
}

fn split_fields(s: &str) -> Vec<&str> {
    s.split_whitespace().collect()
}

/// Parsed `modules.dep`: module path → ordered dependency paths.
#[derive(Debug, Default, Clone)]
pub struct DepFile {
    /// module path (relative to the modules dir) → dependency paths.
    deps: BTreeMap<String, Vec<String>>,
}

impl DepFile {
    /// Parse `modules.dep` text. Lines look like
    /// `kernel/foo.ko: dep1.ko dep2.ko`; a bare path means no deps.
    pub fn parse(text: &str) -> Result<Self, DepFileError> {
        let mut deps = BTreeMap::new();
        for (idx, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (module, rest) = match line.split_once(':') {
                Some((m, r)) => (m.trim(), r.trim()),
                None => (line, ""),
            };
            if module.is_empty() {
                return Err(DepFileError::MalformedLine {
                    line: idx + 1,
                    text: line.to_string(),
                });
            }
            let dep_list: Vec<String> = split_fields(rest).iter().map(|s| s.to_string()).collect();
            deps.insert(module.to_string(), dep_list);
        }
        Ok(Self { deps })
    }

    /// Load `<dir>/modules.dep`.
    pub fn load(dir: &Path) -> Result<Self, DepFileError> {
        Self::parse(&std::fs::read_to_string(dir.join("modules.dep"))?)
    }

    /// Direct dependencies of `module` (empty if it has none or is unknown).
    pub fn dependencies(&self, module: &str) -> &[String] {
        self.deps.get(module).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether `module` appears in the dep file.
    pub fn contains(&self, module: &str) -> bool {
        self.deps.contains_key(module)
    }

    /// Number of modules recorded.
    pub fn len(&self) -> usize {
        self.deps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.deps.is_empty()
    }

    /// Iterate recorded module paths.
    pub fn modules(&self) -> impl Iterator<Item = &str> {
        self.deps.keys().map(String::as_str)
    }

    /// Topologically order `names` so every dependency precedes its
    /// dependents — the order `modprobe` must insert modules in.
    /// Unknown names are an error unless they have no entry, in which
    /// case they are treated as dep-free (matches modprobe behaviour
    /// for paths already resolved by alias).
    pub fn resolve(&self, names: &[String]) -> Result<Vec<String>, DepFileError> {
        // DFS post-order gives deps-before-dependents.
        let mut order: Vec<String> = Vec::new();
        let mut state: BTreeMap<String, u8> = BTreeMap::new(); // 0=absent,1=in-stack,2=done
        let mut stack: Vec<String> = Vec::new();

        for name in names {
            self.visit(name, &mut state, &mut stack, &mut order)?;
        }
        Ok(order)
    }

    fn visit(
        &self,
        module: &str,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
        order: &mut Vec<String>,
    ) -> Result<(), DepFileError> {
        match state.get(module).copied().unwrap_or(0) {
            2 => return Ok(()),
            1 => {
                stack.push(module.to_string());
                return Err(DepFileError::Cycle(stack.clone()));
            }
            _ => {}
        }
        // Unknown modules are dep-free rather than fatal: callers may
        // pass absolute paths or builtin names.
        let deps = self.deps.get(module).cloned().unwrap_or_default();
        state.insert(module.to_string(), 1);
        stack.push(module.to_string());
        for dep in &deps {
            // Deps not present in the file are skipped (e.g. builtin).
            if self.deps.contains_key(dep) {
                self.visit(dep, state, stack, order)?;
            }
        }
        stack.pop();
        state.insert(module.to_string(), 2);
        order.push(module.to_string());
        Ok(())
    }
}

/// Parsed `modules.alias`: alias → module name/path.
/// Lines: `alias some-alias kernel/drivers/foo.ko` (fields: alias, name, path).
#[derive(Debug, Default, Clone)]
pub struct AliasFile {
    /// alias → module path.
    map: BTreeMap<String, String>,
}

impl AliasFile {
    pub fn parse(text: &str) -> Self {
        let mut map = BTreeMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let f = split_fields(line);
            // depmod writes "alias <alias> <module-path>".
            if f.len() >= 3 && f[0] == "alias" {
                map.insert(f[1].to_string(), f[2].to_string());
            } else if f.len() >= 2 {
                // Tolerate bare "alias path" form.
                map.insert(f[0].to_string(), f[1].to_string());
            }
        }
        Self { map }
    }

    pub fn load(dir: &Path) -> Result<Self, DepFileError> {
        match std::fs::read_to_string(dir.join("modules.alias")) {
            Ok(t) => Ok(Self::parse(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Resolve an alias (e.g. "pci:v00008086D...") to a module path.
    pub fn lookup(&self, alias: &str) -> Option<&str> {
        self.map.get(alias).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Parsed `modules.softdep`: `module: pre-deps... / post-deps...`.
/// The `/` separator divides soft pre-dependencies from post-deps.
#[derive(Debug, Default, Clone)]
pub struct SoftdepFile {
    map: BTreeMap<String, (Vec<String>, Vec<String>)>,
}

impl SoftdepFile {
    pub fn parse(text: &str) -> Self {
        let mut map = BTreeMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (module, rest) = match line.split_once(':') {
                Some((m, r)) => (m.trim(), r.trim()),
                None => continue,
            };
            if module.is_empty() {
                continue;
            }
            let fields = split_fields(rest);
            let slash = fields.iter().position(|f| *f == "/");
            let (pre, post) = match slash {
                Some(i) => (&fields[..i], &fields[i + 1..]),
                None => (&fields[..], &[][..]),
            };
            map.insert(
                module.to_string(),
                (
                    pre.iter().map(|s| s.to_string()).collect(),
                    post.iter().map(|s| s.to_string()).collect(),
                ),
            );
        }
        Self { map }
    }

    pub fn load(dir: &Path) -> Result<Self, DepFileError> {
        match std::fs::read_to_string(dir.join("modules.softdep")) {
            Ok(t) => Ok(Self::parse(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// `(pre, post)` soft dependency lists for `module`.
    pub fn lookup(&self, module: &str) -> Option<(&[String], &[String])> {
        self.map
            .get(module)
            .map(|(p, q)| (p.as_slice(), q.as_slice()))
    }
}

/// `modules.builtin`: one module path per line — modules compiled into
/// the kernel that must never be insmod'd.
#[derive(Debug, Default, Clone)]
pub struct BuiltinFile {
    set: BTreeSet<String>,
}

impl BuiltinFile {
    pub fn parse(text: &str) -> Self {
        Self {
            set: text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string)
                .collect(),
        }
    }

    pub fn load(dir: &Path) -> Result<Self, DepFileError> {
        match std::fs::read_to_string(dir.join("modules.builtin")) {
            Ok(t) => Ok(Self::parse(&t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn contains(&self, module: &str) -> bool {
        self.set.contains(module)
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    /// Iterate builtin module paths.
    pub fn modules(&self) -> impl Iterator<Item = &str> {
        self.set.iter().map(String::as_str)
    }
}

/// All module metadata for one kernel release directory.
#[derive(Debug, Default, Clone)]
pub struct ModulesDir {
    /// The directory these files were loaded from.
    pub dir: PathBuf,
    pub dep: DepFile,
    pub alias: AliasFile,
    pub softdep: SoftdepFile,
    pub builtin: BuiltinFile,
}

impl ModulesDir {
    /// Load every supported metadata file from `dir`.
    pub fn load(dir: &Path) -> Result<Self, DepFileError> {
        Ok(Self {
            dir: dir.to_path_buf(),
            dep: DepFile::load(dir)?,
            alias: AliasFile::load(dir)?,
            softdep: SoftdepFile::load(dir)?,
            builtin: BuiltinFile::load(dir)?,
        })
    }

    /// Resolve user-supplied names to dep-file paths, then order the
    /// full closure deps-first. Names that match nothing are kept
    /// verbatim so callers can report them as missing rather than
    /// aborting the whole resolution.
    pub fn resolve_names(&self, names: &[String]) -> Result<Vec<String>, DepFileError> {
        let resolved: Vec<String> = names
            .iter()
            .map(|n| self.resolve_name(n).unwrap_or_else(|_| n.clone()))
            .collect();
        self.dep.resolve(&resolved)
    }

    /// Map an alias or loose name to the canonical dep-file path.
    pub fn resolve_name(&self, name: &str) -> Result<String, DepFileError> {
        // Exact path or alias hit.
        if self.dep.contains(name) {
            return Ok(name.to_string());
        }
        if let Some(path) = self.alias.lookup(name) {
            if self.dep.contains(path) {
                return Ok(path.to_string());
            }
            // Alias may point at a path not in modules.dep — accept it.
            return Ok(path.to_string());
        }
        // Basename match: "twofish-x86_64.ko.zst" or "twofish-x86_64".
        let mut matches: Vec<String> = self
            .dep
            .deps
            .keys()
            .filter(|k| {
                let base = Path::new(k)
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_default();
                base == name
                    || base.trim_end_matches(".ko.zst").trim_end_matches(".ko") == name
                    || *k == name
            })
            .cloned()
            .collect();
        matches.sort();
        match matches.len() {
            0 => Err(DepFileError::MissingModule(name.to_string())),
            1 => Ok(matches.remove(0)),
            _ => Err(DepFileError::MalformedLine {
                line: 0,
                text: format!("ambiguous module name {name:?}: {}", matches.join(", ")),
            }),
        }
    }

    /// Iterate all module paths in the dep file.
    pub fn modules(&self) -> impl Iterator<Item = &str> {
        self.dep.deps.keys().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEP: &str = "\
kernel/a.ko: kernel/base.ko kernel/common.ko
kernel/b.ko: kernel/common.ko
kernel/base.ko:
kernel/common.ko:
kernel/cycle1.ko: kernel/cycle2.ko
kernel/cycle2.ko: kernel/cycle1.ko
";

    #[test]
    fn parse_deps_aaa() {
        // Arrange / Act
        let d = DepFile::parse(DEP).unwrap();
        // Assert
        assert_eq!(d.len(), 6);
        assert_eq!(
            d.dependencies("kernel/a.ko"),
            &["kernel/base.ko", "kernel/common.ko"]
        );
        assert!(d.dependencies("kernel/base.ko").is_empty());
    }

    #[test]
    fn resolve_orders_deps_first_aaa() {
        // Arrange
        let d = DepFile::parse(DEP).unwrap();
        // Act
        let order = d
            .resolve(&["kernel/a.ko".to_string(), "kernel/b.ko".to_string()])
            .unwrap();
        // Assert: base/common precede a and b; a before nothing depends on it.
        let pos = |m: &str| order.iter().position(|x| x == m).unwrap();
        assert!(pos("kernel/base.ko") < pos("kernel/a.ko"));
        assert!(pos("kernel/common.ko") < pos("kernel/a.ko"));
        assert!(pos("kernel/common.ko") < pos("kernel/b.ko"));
        assert_eq!(order.len(), 4); // cycle modules not requested
    }

    #[test]
    fn resolve_detects_cycle_aaa() {
        // Arrange
        let d = DepFile::parse(DEP).unwrap();
        // Act / Assert
        assert!(matches!(
            d.resolve(&["kernel/cycle1.ko".to_string()]),
            Err(DepFileError::Cycle(_))
        ));
    }

    #[test]
    fn unknown_module_is_dep_free_aaa() {
        // Arrange
        let d = DepFile::parse(DEP).unwrap();
        // Act
        let order = d.resolve(&["external/path.ko".to_string()]).unwrap();
        // Assert
        assert_eq!(order, vec!["external/path.ko".to_string()]);
    }

    #[test]
    fn alias_lookup_aaa() {
        // Arrange
        let a = AliasFile::parse("alias pci:v00008086D* kernel/drivers/pci/foo.ko\n");
        // Act / Assert
        assert_eq!(
            a.lookup("pci:v00008086D1234"),
            None // exact key only
        );
        assert_eq!(
            a.lookup("pci:v00008086D*"),
            Some("kernel/drivers/pci/foo.ko")
        );
    }

    #[test]
    fn softdep_parse_aaa() {
        // Arrange / Act
        let s = SoftdepFile::parse("kernel/a.ko: pre1.ko pre2.ko / post.ko\n");
        // Assert
        let (pre, post) = s.lookup("kernel/a.ko").unwrap();
        assert_eq!(pre, &["pre1.ko", "pre2.ko"]);
        assert_eq!(post, &["post.ko"]);
    }

    #[test]
    fn builtin_set_aaa() {
        // Arrange / Act
        let b = BuiltinFile::parse("kernel/built.ko\n# comment\n");
        // Assert
        assert!(b.contains("kernel/built.ko"));
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn real_modules_dep_parses_aaa() {
        // Arrange: this Debian host ships /lib/modules/*/modules.dep
        let dir = Path::new("/lib/modules");
        if !dir.is_dir() {
            return; // non-Linux CI
        }
        let kver = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                p.join("modules.dep").exists().then_some(p)
            })
            .next()
            .expect("no modules.dep found");
        // Act
        let md = ModulesDir::load(&kver).unwrap();
        // Assert: every dep referenced that exists in the file resolves.
        assert!(md.dep.len() > 100);
        let sample: Vec<String> = md.modules().take(3).map(str::to_string).collect();
        assert!(md.resolve_names(&sample).is_ok());
    }
}
