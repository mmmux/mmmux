# Rules

Hard rules promoted from `FINDINGS.md` after being recorded on 3 distinct
review dates.

---

**Never edit an already-applied schema migration; add a new forward migration instead.**
- Mutating an applied migration causes checksum/schema drift across installed runtimes.
- Seen 3× (2026-10-12, 2026-11-01, 2026-11-18).

**Release notes must not claim an upgrade path that was not exercised end to end.**
- Unverified upgrade claims fail admission checks on live client binaries.
- Seen 3× (2026-10-12, 2026-10-30, 2026-11-18).
