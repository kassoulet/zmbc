# Security Policy

## Supported Versions

This project is in early development (pre-1.0). The latest commit on the
`main` branch is the only supported version. There are no LTS releases
or backport commitments.

## Reporting a Vulnerability

We take security concerns seriously. If you discover a vulnerability,
please report it privately **before** filing a public issue:

- **Email**: Open a [GitHub Security Advisory](https://github.com/kassoulet/zmbc/security/advisories/new)
  (preferred) or contact the maintainers directly via the email listed on
  the repository's GitHub profile.

Do **not** report security vulnerabilities via public GitHub issues.

### What to include

- A concise description of the vulnerability
- Steps to reproduce (proof of concept, sample `.zmbc` file, etc.)
- The affected version (commit hash or build date)
- Any potential impact or exploit scenario

### Response timeline

- **Acknowledgment** within 5 business days
- **Assessment** and fix plan within 14 days
- **Fix** published within 30 days (or a clear rationale for delay)

## Scope

The following are **in scope**:
- Buffer overflows, OOM crashes, or panics triggered by malformed `.zmbc`
  files
- Unsafe code or memory safety issues in `zmbc-core`, `zmbc-decoder-wasm`, or
  the wasm decoder
- Remote code execution vectors in the decoder or encoder
- Audio or video payloads that cause excessive resource consumption (CPU,
  memory) beyond documented bounds

The following are **out of scope**:
- The `ffmpeg` binary that the encoder shells out to (report those to the
  FFmpeg project)
- The Rust toolchain or third-party crate vulnerabilities (Cargo audit is
  run in CI for those)
- Denial of service via the web player's network fetch path (the player
  downloads full `.zmbc` files today; range-request streaming is a
  future enhancement)
