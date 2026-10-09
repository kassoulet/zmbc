# Security Policy

## Supported Versions

This project is in early development (pre-1.0). The latest release — the
tip of the `main` (production) branch — is the only supported version.
There are no LTS releases or backport commitments.

## Reporting a Vulnerability

We take security concerns seriously. If you discover a vulnerability,
please report it privately **before** filing a public issue:

- **GitHub Security Advisory**: Open a
  [private advisory](https://github.com/kassoulet/zmbc/security/advisories/new)
  (preferred), or contact the maintainers directly via the email listed on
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
- `worker-ts/` — the production API (a Cloudflare Worker on D1 + R2):
  authentication and sessions (login, JWT, password hashing, Turnstile),
  admin-role checks, presigned uploads and upload completion (nothing the
  browser uploads is trusted), catalog/metadata writes, and edge rate
  limiting. Auth bypass, privilege escalation, injection, or writing outside
  the caller's allowed object keys are all in scope
- The Python backends under `backend/`:
  - `zmbc-s3-presign` — the presigned-upload relay. Authentication /
    authorization bypass (the bearer-token gate on write routes), SSRF or
    path-traversal via crafted object keys, and payload handling
    (oversized uploads, malformed multipart forms)
  - `zmbc-encode-farm` — the batch-encode service. Unauthenticated admin
    routes, command injection via unquoted filenames, and resource
    exhaustion via unbounded job submission

The following are **out of scope**:
- The `ffmpeg` binary that the encoder shells out to (report those to the
  FFmpeg project)
- The Rust toolchain or third-party crate vulnerabilities (Cargo audit is
  run in CI for those)
- DoS against a deployment's object storage or network egress (rate
  limiting and CDN protection are deployment concerns; the player fetches
  media via range requests, one GOP at a time)
