//! SigmaOS-module-deps — kernel module dependency CLI.
//!
//! Commands:
//!   dep <module> [dir]     show modules.dep dependencies
//!   resolve <m1> <m2>...   resolve names + transitive deps
//!   alias <name>           modules.alias lookup
//!   builtin                list modules.builtin
//!   softdep <module>       modules.softdep lookup
//!   list                   modules.dep entries
//!
//! dir defaults to /lib/modules/$(uname -r)/ (SIGMAOS_MODULES_DIR).

use std::path::PathBuf;
use std::process::ExitCode;

use module_deps::{AliasFile, BuiltinFile, DepFile, ModulesDir, SoftdepFile};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-module-deps: {msg}");
    ExitCode::from(1)
}

fn usage() -> ExitCode {
    eprintln!("usage: sigmaos-module-deps <dep|resolve|alias|builtin|softdep|list> ... [dir]");
    ExitCode::from(2)
}

fn modules_dir(arg: Option<&String>) -> PathBuf {
    if let Some(d) = arg {
        return PathBuf::from(d);
    }
    if let Ok(d) = std::env::var("SIGMAOS_MODULES_DIR") {
        return PathBuf::from(d);
    }
    let release = std::process::Command::new("uname")
        .arg("-r")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    PathBuf::from(format!("/lib/modules/{release}"))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        return usage();
    };
    // Last arg may be a dir override.
    let dir_arg = args
        .last()
        .filter(|a| a.starts_with('/') || a.contains("modules"))
        .cloned();
    let dir = modules_dir(dir_arg.as_ref());
    match cmd.as_str() {
        "dep" => {
            let Some(m) = args.get(1) else { return usage() };
            match DepFile::load(&dir) {
                Ok(d) => {
                    if !d.contains(m) {
                        println!("{m}: (not in modules.dep)");
                        return ExitCode::from(1);
                    }
                    for dep in d.dependencies(m) {
                        println!("{dep}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("{dir:?}: {e}")),
            }
        }
        "resolve" => {
            let names: Vec<String> = args[1..]
                .iter()
                .filter(|a| !a.starts_with('/'))
                .cloned()
                .collect();
            if names.is_empty() {
                return usage();
            }
            match ModulesDir::load(&dir) {
                Ok(md) => match md.resolve_names(&names) {
                    Ok(v) => {
                        for m in v {
                            println!("{m}");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => fail(e.to_string()),
                },
                Err(e) => fail(format!("{dir:?}: {e}")),
            }
        }
        "alias" => {
            let Some(a) = args.get(1) else { return usage() };
            match AliasFile::load(&dir) {
                Ok(f) => match f.lookup(a) {
                    Some(target) => {
                        println!("{target}");
                        ExitCode::SUCCESS
                    }
                    None => {
                        println!("{a}: no alias");
                        ExitCode::from(1)
                    }
                },
                Err(e) => fail(format!("{dir:?}: {e}")),
            }
        }
        "builtin" => match BuiltinFile::load(&dir) {
            Ok(f) => {
                for m in f.modules() {
                    println!("{m}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(format!("{dir:?}: {e}")),
        },
        "softdep" => {
            let Some(m) = args.get(1) else { return usage() };
            match SoftdepFile::load(&dir) {
                Ok(f) => match f.lookup(m) {
                    Some((pre, post)) => {
                        println!("pre:  {}", pre.join(" "));
                        println!("post: {}", post.join(" "));
                        ExitCode::SUCCESS
                    }
                    None => {
                        println!("{m}: no softdep entry");
                        ExitCode::from(1)
                    }
                },
                Err(e) => fail(format!("{dir:?}: {e}")),
            }
        }
        "list" => match DepFile::load(&dir) {
            Ok(d) => {
                for m in d.modules() {
                    println!("{}: {}", m, d.dependencies(m).join(" "));
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(format!("{dir:?}: {e}")),
        },
        _ => usage(),
    }
}
