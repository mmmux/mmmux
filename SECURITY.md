# Security Policy

## Supported Versions

| Version | Supported | Notes |
| --- | --- | --- |
| `26.x` (`vYY.MDD.BUILD`) | Yes | Active security fixes, CalVer rolling line, and coordinated disclosure |
| `2.x` (`v2.0.0` – `v2.2.0`) | Security-only | Upgrade to the latest `v26.x` CalVer release (`mm update`) |
| `< 2.0.0` | No | Legacy `1.x` line is end-of-life |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue or Pull Request for security vulnerabilities.

Report suspected vulnerabilities privately through **GitHub Private Vulnerability Reporting**:

- <https://github.com/mmmux/mmmux/security/advisories/new>

Include only the minimum reproduction details needed to validate the issue:

1. Affected component (`mmmux`, `mmmuxd`, `desktop/mmmux-tray`, or `extension/`), version (`mm --version`), and OS.
2. Minimal steps or proof-of-concept demonstrating the boundary bypass or privilege issue.
3. Redact all personal paths, tokens, cookies, OAuth credentials, device IDs, and private hostnames before attaching logs.

## Coordinated Disclosure Timeline

- **Acknowledgment**: Within 3 business days of receiving a private advisory.
- **Triage & Fix**: Target patch preparation within 14 days for critical/high issues.
- **Public Advisory**: Published jointly with the patched release notes once a fix is available.
