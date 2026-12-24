//! Compile-time brand constants injected from `/brand.toml` and `argv[0]`
//! single-binary role dispatch.

use std::ffi::OsStr;
use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/brand_consts.rs"));

/// Execution role resolved from `argv[0]` of the unified single binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryRole {
    CliPrimary,
    CliAlias,
    Daemon,
}

impl BinaryRole {
    /// Resolve [`BinaryRole`] from `argv[0]`.
    pub fn from_argv0(argv0: &OsStr) -> Self {
        let stem = Path::new(argv0)
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or(BRAND_CLI_PRIMARY);

        if stem.eq_ignore_ascii_case(BRAND_DAEMON) {
            Self::Daemon
        } else if stem.eq_ignore_ascii_case(BRAND_CLI_ALIAS) {
            Self::CliAlias
        } else {
            Self::CliPrimary
        }
    }
}
