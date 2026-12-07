// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-module-deps: module deps component model.
//!
//! Kernel/initramfs module dependency files: modules.dep,
//! modules.alias, modules.builtin, modules.softdep.

pub mod depfile;
pub use depfile::{AliasFile, BuiltinFile, DepFile, DepFileError, ModulesDir, SoftdepFile};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depfile_module() {
        let d = DepFile::parse("a: b c\n\nb:\n").unwrap();
        assert_eq!(d.dependencies("a"), &["b".to_string(), "c".to_string()]);
        assert!(d.contains("b"));
    }
}
