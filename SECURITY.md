# Security policy

## Reporting a vulnerability

Report vulnerabilities privately by email to **Hamza Gouda <hraafat357@gmail.com>**.
Please do not open a public GitHub issue for a security report.

Include a short description of the issue, the affected version or commit, and
the steps (or a script) that reproduce it. You will get an acknowledgement
within a few days and status updates while a fix is prepared.

## Sensitive surfaces

- `crates/asusius-helper/` — the privileged sysfs writer run through `pkexec`
  (installed at `/usr/libexec/asusius-helper`). Its lexical path validation
  before canonicalization, exact-path allow-list, per-file value validation,
  and absence of shell or subprocess execution are security-critical.
- `packaging/udev/99-asusius.rules` and `crates/asusius-sys/src/hid.rs` — udev
  group access rules and direct USB HID writes for ASUS keyboard Aura lighting.
- The Agent access surface (`crates/asusius-core/src/mcp.rs`,
  `crates/asusius-core/src/sanitize.rs`, `crates/asusius-cli/src/mcp_server.rs`)
  — the stdio MCP server, bounded line reader, `flock`-serialized approval
  queue, access levels and standing grants, atomic `O_NOFOLLOW` config writes,
  and redaction/sanitization of untrusted text. Anything that lets an MCP client
  read or write more, or skip an approval, beyond the granted access level is a
  vulnerability.

## Responsible disclosure

Please give the maintainer a reasonable time (90 days) to release a fix before
disclosing details publicly. Credit in the release notes is given on request.
