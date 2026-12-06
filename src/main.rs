//! SigmaOS-module-deps — CLI over the persistent deps store.
//!
//! Commands:
//!   deps add <id> <name> [kind] [detail]
//!   deps list
//!   event add <id> <subject> [detail] [timestamp]
//!   event list
//!   stats
//!
//! Store location: `--store PATH`, `$SIGMAOS_MODULE_DEPS_STORE`, else
//! `$XDG_STATE_HOME/sigmaos/module-deps.db`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use module_deps::{depfile::ModulesDir, Deps, Event, ModuleDeps};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-module-deps: {msg}");
    ExitCode::FAILURE
}

fn usage() -> ! {
    eprintln!(
        "usage: sigmaos-module-deps [--store PATH] <command>\n\
         \n\
         commands:\n\
         \x20 deps add <id> <name> [kind] [detail]\n\
         \x20 deps list\n\
         \x20 event add <id> <subject> [detail] [timestamp]\n\
         \x20 event list\n\
         \x20 stats\n\
         \x20 mod resolve <modules-dir> <name>...   deps-first load order\n\
         \x20 mod show <modules-dir> <module>        direct deps\n\
         \x20 mod alias <modules-dir> <alias>        alias lookup\n\
         \x20 mod builtin <modules-dir> <module>     is builtin?"
    );
    std::process::exit(2);
}

fn store_path(args: &[String]) -> Result<(PathBuf, Vec<String>), ExitCode> {
    let mut path = std::env::var("SIGMAOS_MODULE_DEPS_STORE")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("XDG_STATE_HOME")
                .ok()
                .map(|d| PathBuf::from(d).join("sigmaos/module-deps.db"))
        })
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".local/state/sigmaos/module-deps.db"))
        })
        .unwrap_or_else(|| PathBuf::from("module-deps.db"));
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--store" {
            match it.next() {
                Some(p) => path = PathBuf::from(p),
                None => return Err(fail("--store requires a path")),
            }
        } else {
            rest.push(a.clone());
        }
    }
    Ok((path, rest))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        usage();
    }
    let (path, rest) = match store_path(&args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    // Kernel module metadata commands operate on /lib/modules/<kver>
    // directly and don't touch the deps store.
    if rest.first().map(String::as_str) == Some("mod") {
        return mod_cmd(&rest[1..]);
    }
    let mut store = match ModuleDeps::load_from(&path) {
        Ok(s) => s,
        Err(e) => return fail(format!("cannot load {}: {e}", path.display())),
    };
    let (cmd, rest) = match rest.split_first() {
        Some((c, sub)) => (c.as_str(), sub),
        None => usage(),
    };

    let mut dirty = false;
    match cmd {
        "deps" => match rest.first().map(String::as_str) {
            Some("add") => {
                let (id, name) = match (rest.get(1), rest.get(2)) {
                    (Some(i), Some(n)) => (i.clone(), n.clone()),
                    _ => usage(),
                };
                let kind = rest.get(3).cloned().unwrap_or_else(|| "default".into());
                let detail = rest.get(4).cloned().unwrap_or_default();
                match store.add_deps(Deps {
                    id,
                    name,
                    kind,
                    detail,
                }) {
                    Ok(()) => dirty = true,
                    Err(e) => return fail(e),
                }
            }
            Some("list") => {
                for it in store.depss() {
                    println!("{}\t{}\t{}\t{}", it.id, it.name, it.kind, it.detail);
                }
            }
            _ => usage(),
        },
        "event" => match rest.first().map(String::as_str) {
            Some("add") => {
                let (id, subject) = match (rest.get(1), rest.get(2)) {
                    (Some(i), Some(s)) => (i.clone(), s.clone()),
                    _ => usage(),
                };
                let detail = rest.get(3).cloned().unwrap_or_default();
                let timestamp = match rest.get(4) {
                    Some(t) => match t.parse::<u64>() {
                        Ok(v) => v,
                        Err(_) => return fail(format!("invalid timestamp: {t}")),
                    },
                    None => now(),
                };
                match store.add_event(Event {
                    id,
                    subject,
                    detail,
                    timestamp,
                }) {
                    Ok(()) => dirty = true,
                    Err(e) => return fail(e),
                }
            }
            Some("list") => {
                for e in store.events() {
                    println!("{}\t{}\t{}\t{}", e.id, e.subject, e.timestamp, e.detail);
                }
            }
            _ => usage(),
        },
        "stats" => {
            println!("depss: {}", store.deps_count());
            println!("events: {}", store.event_count());
        }
        _ => usage(),
    }

    if dirty {
        if let Err(e) = store.save_to(&path) {
            return fail(format!("cannot save {}: {e}", path.display()));
        }
    }
    ExitCode::SUCCESS
}

/// `mod` subcommands over a `/lib/modules/<kver>` directory.
fn mod_cmd(args: &[String]) -> ExitCode {
    let load = |dir: &str| -> Result<ModulesDir, ExitCode> {
        ModulesDir::load(std::path::Path::new(dir)).map_err(|e| fail(e.to_string()))
    };
    match args.split_first() {
        Some((cmd, rest)) => match cmd.as_str() {
            "resolve" => {
                let (dir, names) = match rest.split_first() {
                    Some((d, n)) if !n.is_empty() => (d.as_str(), n),
                    _ => usage(),
                };
                match load(dir)
                    .and_then(|md| md.resolve_names(names).map_err(|e| fail(e.to_string())))
                {
                    Ok(order) => {
                        for m in order {
                            println!("{m}");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(c) => c,
                }
            }
            "show" => {
                let (dir, module) = match (rest.first(), rest.get(1)) {
                    (Some(d), Some(m)) if rest.len() == 2 => (d.as_str(), m.as_str()),
                    _ => usage(),
                };
                match load(dir) {
                    Ok(md) => match md.resolve_name(module) {
                        Ok(path) => {
                            for d in md.dep.dependencies(&path) {
                                println!("{d}");
                            }
                            ExitCode::SUCCESS
                        }
                        Err(e) => fail(e.to_string()),
                    },
                    Err(c) => c,
                }
            }
            "alias" => {
                let (dir, alias) = match (rest.first(), rest.get(1)) {
                    (Some(d), Some(a)) if rest.len() == 2 => (d.as_str(), a.as_str()),
                    _ => usage(),
                };
                match load(dir) {
                    Ok(md) => match md.alias.lookup(alias) {
                        Some(p) => {
                            println!("{p}");
                            ExitCode::SUCCESS
                        }
                        None => fail(format!("no alias {alias:?}")),
                    },
                    Err(c) => c,
                }
            }
            "builtin" => {
                let (dir, module) = match (rest.first(), rest.get(1)) {
                    (Some(d), Some(m)) if rest.len() == 2 => (d.as_str(), m.as_str()),
                    _ => usage(),
                };
                match load(dir) {
                    Ok(md) => {
                        if md.builtin.contains(module) {
                            println!("{module}: builtin");
                        } else {
                            println!("{module}: not builtin");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(c) => c,
                }
            }
            _ => usage(),
        },
        None => usage(),
    }
}
