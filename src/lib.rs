//! module-deps — depmod `modules.dep`/`modules.order`/`modules.builtin`
//! parsers and kernel-module dependency graph, plus backend dispatch.
//!
//! Faithful to kmod/depmod file formats:
//! - `modules.dep`: `module/path.ko[.xz|.gz]: dep1.ko dep2.ko ...`
//!   (module names relative to the modules dir, deps space-separated)
//! - `modules.order`: ordered module names, one per line
//! - `modules.builtin`: modules compiled into the kernel (no .ko file)
//! - `modules.alias`: `alias <pattern> <module>` lines
//!
//! The graph answers "what must load before X" (depmod order) and
//! "what depends on X" (rmmod safety).
#![forbid(unsafe_code)]
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

/// Locate a backend binary on PATH or in sbin dirs.
pub fn find_backend(name: &str) -> Option<String> {
    let mut cands = vec![name.to_string()];
    for d in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        cands.push(format!("{d}/{name}"));
    }
    cands.into_iter().find(|c| PathBuf::from(c).exists())
}

/// Run backend with args.
pub fn run_backend(name: &str, args: &[OsString]) -> std::io::Result<Option<ExitStatus>> {
    match find_backend(name) {
        Some(b) => Ok(Some(Command::new(b).args(args).status()?)),
        None => Ok(None),
    }
}

// ---------- modules.dep ----------

/// Parsed `modules.dep` — module → ordered dependency list.
#[derive(Debug, Clone, Default)]
pub struct ModulesDep {
    /// module path (as written, e.g. `kernel/drivers/net/e1000/e1000.ko`)
    /// → dep paths.
    pub deps: BTreeMap<String, Vec<String>>,
}

/// Parse modules.dep text. Lines: `mod.ko[:.ko.xz]: dep1 dep2 …`
/// Continuation lines (indented) append to the previous module's deps.
pub fn parse_modules_dep(text: &str) -> ModulesDep {
    let mut md = ModulesDep::default();
    let mut last: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // continuation line: starts with whitespace in original
        if raw.starts_with(|c: char| c.is_whitespace()) {
            if let Some(m) = last.clone() {
                let entry = md.deps.entry(m.clone()).or_default();
                for tok in line.split_whitespace() {
                    let tok = tok.trim_end_matches(':');
                    if !tok.is_empty() && !entry.iter().any(|e| e == tok) {
                        entry.push(tok.to_string());
                    }
                }
            }
            continue;
        }
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        // head may itself contain ':' ? No — first ':' separates LHS.
        let module = head.trim().to_string();
        if module.is_empty() {
            continue;
        }
        let deps: Vec<String> = rest
            .split_whitespace()
            .map(|t| t.trim_end_matches(':').to_string())
            .filter(|t| !t.is_empty())
            .collect();
        md.deps.insert(module.clone(), deps);
        last = Some(module);
    }
    md
}

impl ModulesDep {
    /// Direct deps of a module (empty if unknown/builtin).
    pub fn deps_of(&self, module: &str) -> &[String] {
        self.deps.get(module).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether module has an entry (loadable .ko).
    pub fn has(&self, module: &str) -> bool {
        self.deps.contains_key(module)
    }

    /// Reverse deps: modules that list `module` as a dependency.
    pub fn rdeps_of(&self, module: &str) -> Vec<&String> {
        self.deps
            .iter()
            .filter(|(_, ds)| ds.iter().any(|d| d == module))
            .map(|(m, _)| m)
            .collect()
    }

    /// Full forward closure: module + all transitive deps, deduped,
    /// deps-before-module order (topological).
    pub fn load_order(&self, module: &str) -> Vec<String> {
        let mut order = Vec::new();
        let mut seen = BTreeSet::new();
        self.visit(module, &mut seen, &mut order);
        order
    }

    fn visit(&self, m: &str, seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
        if !seen.insert(m.to_string()) {
            return;
        }
        for d in self.deps_of(m) {
            self.visit(d, seen, out);
        }
        out.push(m.to_string());
    }

    /// All modules sorted so every module appears after its deps
    /// (Kahn's algorithm; cycles appended at end).
    pub fn topo_order(&self) -> Vec<String> {
        // indegree = number of unmet deps within the module set
        let modules: BTreeSet<&String> = self.deps.keys().collect();
        let mut indeg: BTreeMap<&String, usize> = BTreeMap::new();
        let mut rdeps: BTreeMap<&String, Vec<&String>> = BTreeMap::new();
        for m in &modules {
            indeg.insert(m, 0);
        }
        for (m, ds) in &self.deps {
            for d in ds {
                if modules.contains(d) {
                    *indeg.get_mut(m).unwrap() += 1;
                    rdeps.entry(d).or_default().push(m);
                }
            }
        }
        // ready = modules with no deps inside set
        let mut ready: Vec<&String> = indeg
            .iter()
            .filter(|(_, &n)| n == 0)
            .map(|(m, _)| *m)
            .collect();
        ready.sort();
        let mut out = Vec::new();
        while let Some(m) = ready.pop() {
            // pop from end → descending; use remove(0) style via VecDeque
            out.push(m.to_string());
            if let Some(users) = rdeps.get(m) {
                for u in users {
                    if let Some(n) = indeg.get_mut(u) {
                        *n -= 1;
                        if *n == 0 {
                            ready.push(u);
                        }
                    }
                }
            }
            ready.sort();
            ready.dedup();
        }
        // any leftovers = cycles; append sorted for determinism
        let mut rest: Vec<&String> = modules
            .iter()
            .filter(|m| !out.contains(&m.to_string()))
            .copied()
            .collect();
        rest.sort();
        out.extend(rest.into_iter().cloned());
        out
    }

    /// Detect dependency cycles (module → … → module).
    pub fn cycles(&self) -> Vec<Vec<String>> {
        // Tarjan-lite: DFS with color marks; report back-edge targets.
        let mut color: BTreeMap<&str, u8> = BTreeMap::new(); // 0=white implicit
        let mut stack: Vec<&str> = Vec::new();
        let mut cycles = Vec::new();
        let keys: Vec<&String> = self.deps.keys().collect();
        for k in keys {
            if !color.contains_key(k.as_str()) {
                self.dfs_cycle(k.as_str(), &mut color, &mut stack, &mut cycles);
            }
        }
        cycles
    }

    fn dfs_cycle<'a>(
        &'a self,
        m: &'a str,
        color: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
        cycles: &mut Vec<Vec<String>>,
    ) {
        color.insert(m, 1);
        stack.push(m);
        for d in self.deps_of(m) {
            match color.get(d.as_str()).copied().unwrap_or(0) {
                0 => self.dfs_cycle(d, color, stack, cycles),
                1 => {
                    // back edge → cycle from d to top of stack
                    if let Some(pos) = stack.iter().position(|x| *x == d) {
                        let mut cyc: Vec<String> =
                            stack[pos..].iter().map(|s| s.to_string()).collect();
                        cyc.push(d.to_string());
                        cycles.push(cyc);
                    }
                }
                _ => {}
            }
        }
        stack.pop();
        color.insert(m, 2);
    }
}

// ---------- modules.order / builtin / alias ----------

/// Parse `modules.order` — one module name per line, comments `#`.
pub fn parse_modules_order(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

/// Parse `modules.builtin` — module names compiled into kernel.
pub fn parse_modules_builtin(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.trim_end_matches(".ko").to_string())
        .collect()
}

/// `alias <match> <module>` entries from modules.alias.
#[derive(Debug, Clone, PartialEq)]
pub struct Alias {
    pub pattern: String,
    pub module: String,
}

pub fn parse_modules_alias(text: &str) -> Vec<Alias> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') {
                return None;
            }
            let mut it = t.split_whitespace();
            if it.next()? != "alias" {
                return None;
            }
            Some(Alias {
                pattern: it.next()?.to_string(),
                module: it.next()?.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEP: &str = "\
# depmod output
kernel/drivers/base/base.ko: kernel/lib/lk.ko
kernel/drivers/net/e1000/e1000.ko: kernel/drivers/base/base.ko kernel/lib/lk.ko
kernel/drivers/net/e1000/e1000e.ko.xz: kernel/drivers/net/e1000/e1000.ko
kernel/fs/ext4/ext4.ko: kernel/lib/crc.ko kernel/drivers/base/base.ko
kernel/lib/lk.ko:
kernel/lib/crc.ko:
";

    #[test]
    fn parses_dep_file() {
        let md = parse_modules_dep(DEP);
        assert_eq!(md.deps_of("kernel/drivers/net/e1000/e1000.ko").len(), 2);
        assert_eq!(md.deps_of("kernel/lib/lk.ko").len(), 0);
        assert!(md.has("kernel/fs/ext4/ext4.ko"));
    }

    #[test]
    fn load_order_is_deps_first() {
        let md = parse_modules_dep(DEP);
        let order = md.load_order("kernel/fs/ext4/ext4.ko");
        let pos = |m: &str| order.iter().position(|x| x == m).unwrap();
        assert!(pos("kernel/lib/crc.ko") < pos("kernel/fs/ext4/ext4.ko"));
        assert!(pos("kernel/drivers/base/base.ko") < pos("kernel/fs/ext4/ext4.ko"));
        assert_eq!(order.last().unwrap(), "kernel/fs/ext4/ext4.ko");
    }

    #[test]
    fn rdeps_and_topo() {
        let md = parse_modules_dep(DEP);
        let r = md.rdeps_of("kernel/drivers/base/base.ko");
        assert!(r.contains(&&"kernel/drivers/net/e1000/e1000.ko".to_string()));
        let topo = md.topo_order();
        let pos = |m: &str| topo.iter().position(|x| x == m).unwrap();
        assert!(pos("kernel/lib/lk.ko") < pos("kernel/drivers/net/e1000/e1000.ko"));
        assert!(md.cycles().is_empty());
    }

    #[test]
    fn detects_cycle() {
        let md = parse_modules_dep("a.ko: b.ko\nb.ko: a.ko\n");
        assert!(!md.cycles().is_empty());
    }

    #[test]
    fn parses_order_builtin_alias() {
        assert_eq!(
            parse_modules_order("# c\nfoo.ko\nbar.ko\n"),
            vec!["foo.ko", "bar.ko"]
        );
        assert!(parse_modules_builtin("ext4\nsnd.ko\n").contains("ext4"));
        let al = parse_modules_alias("alias pci:v00008086d* snd_hda_intel\n#x\n");
        assert_eq!(al.len(), 1);
        assert_eq!(al[0].module, "snd_hda_intel");
    }
}
