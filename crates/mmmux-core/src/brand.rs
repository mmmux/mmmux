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

/// Parse a SemVer-compatible `YY.MDD.BUILD` CalVer string (`major >= 26`,
/// `101 <= minor <= 1231`) into `(year, month, day)`.
pub fn parse_calver_date(version: &str) -> Option<(u16, u8, u8)> {
    let core = version.trim().split('-').next()?;
    let mut parts = core.split('.');
    let major: u16 = parts.next()?.parse().ok()?;
    let minor: u16 = parts.next()?.parse().ok()?;
    let _patch: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || major < 26 || !(101..=1231).contains(&minor) {
        return None;
    }
    let month = u8::try_from(minor / 100).ok()?;
    let day = u8::try_from(minor % 100).ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((2000 + major, month, day))
}
