//! Integration tests for `scripts/large-fixture-guard.sh`.
//!
//! Each test stages a synthetic git repo, builds the commit graph that a
//! real `git push` would observe, then feeds the pre-push hook stdin
//! directly into the script via a pipe and asserts on the exit code and
//! stderr. We never push to a real remote — the bare repo lives inside the
//! tempdir and is discarded on Drop.
//!
//! Run:  `cargo test -p zmbc-encoder --test large_fixture_guard`

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const HOOK_FILE_NAME: &str = "large-fixture-guard.sh";
const SCRIPTS_DIR_NAME: &str = "scripts";

/// Bytes in one mebibyte. Named to keep math obvious at every call site.
/// Wrap any size you want with `N * MIB` so clippy::identity_op never fires
/// on the leading `1 * ...` shorthand.
const MIB: usize = 1024 * 1024;

/// Process-global counter so two tests starting in the same millisecond
/// don't collide on the tempdir name (mirrors the project's other
/// `TestTempDir` patterns in `zmbc-encoder/tests/`).
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Crate is at crates/zmbc-encoder/, so two levels up to workspace root.
    manifest_dir
        .parent()
        .expect("crate dir (crates/zmbc-encoder) has a parent")
        .parent()
        .expect("workspace dir (crates) has a parent")
        .to_path_buf()
}

fn hook_path() -> PathBuf {
    workspace_root().join(SCRIPTS_DIR_NAME).join(HOOK_FILE_NAME)
}

/// Isolated git repo for one test. Non-tracked content (anything under
/// `.git/`, the bare remote, etc.) is dropped on Drop.
struct TestRepo {
    path: PathBuf,
}

impl TestRepo {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("zmbc_test_lfg_{label}_{pid}_{n}"));
        fs::create_dir_all(&dir).expect("mkdir tempdir");
        Self::init(&dir);
        Self { path: dir }
    }

    fn init(dir: &Path) {
        git(dir, &["init", "-b", "develop"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "user.name", "Test"]);
    }

    fn run(&self, args: &[&str]) -> String {
        git(&self.path, args)
    }

    /// Write `size_bytes` of synthetic data to `<repo>/<name>`. Uses 1 MiB
    /// chunks so we don't allocate one big buffer.
    fn write_dummy(&self, name: &str, size_bytes: usize) {
        let path = self.path.join(name);
        let mut f = fs::File::create(&path).expect("create dummy");
        let chunk = vec![0xAB_u8; 1024 * 1024]; // 1 MiB
        let mut remaining = size_bytes;
        while remaining > 0 {
            let n = remaining.min(chunk.len());
            f.write_all(&chunk[..n]).expect("write chunk");
            remaining -= n;
        }
    }
}

impl Drop for TestRepo {
    fn drop(&mut self) {
        // Best-effort cleanup; never panic in Drop.
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {args:?} failed (cwd={}):\n--- stderr ---\n{}\n--- stdout ---\n{}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Stand up a bare repo under `<work>/remote.git` and wire it up as
/// `origin`. After this the test repo has a real `origin/develop` once a
/// commit is pushed.
fn stub_remote(repo: &TestRepo) {
    let remote_dir = repo.path.join("remote.git");
    fs::create_dir_all(&remote_dir).expect("mkdir remote");
    Command::new("git")
        .args(["init", "--bare"])
        .arg(&remote_dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("git --bare init");
    repo.run(&["remote", "add", "origin", remote_dir.to_str().unwrap()]);
}

/// Spawn the hook with synthetic pre-push stdin and capture stdout, stderr,
/// and exit code.
fn run_hook(repo: &TestRepo, local_sha: &str, remote_sha: &str) -> (i32, String, String) {
    let mut child = Command::new(hook_path())
        .current_dir(&repo.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn large-fixture-guard.sh (does it have +x?)");

    let stdin_str = format!("refs/heads/develop {local_sha} refs/heads/develop {remote_sha}\n");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(stdin_str.as_bytes())
        .expect("write stdin");

    let out = child.wait_with_output().expect("wait hook");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn zero_sha() -> String {
    "0".repeat(40)
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[test]
fn rejects_adding_a_file_over_50_mib() {
    let repo = TestRepo::new("reject_over");
    stub_remote(&repo);

    // Baseline commit — pushes succeed, set up origin/develop as the
    // fallback baseline for the next push's diff range.
    fs::write(repo.path.join("README.md"), b"hello\n").unwrap();
    repo.run(&["add", "README.md"]);
    repo.run(&["commit", "-m", "baseline"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    // 51 MiB commit — has not been pushed yet, so remote_sha is zero.
    repo.write_dummy("oversize.mkv", 51 * MIB);
    repo.run(&["add", "oversize.mkv"]);
    repo.run(&["commit", "-m", "add oversize"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = zero_sha();

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(exit, 1, "hook must reject oversize push; stderr: {stderr}");
    assert!(
        stderr.contains("oversize.mkv"),
        "stderr must name the offending file: {stderr}"
    );
    assert!(
        stderr.contains("MiB"),
        "stderr must report size in MiB: {stderr}"
    );
    assert!(
        stderr.contains("51.0"),
        "stderr must report ~51 MiB (got 51.0 after awk rounding): {stderr}"
    );
}

#[test]
fn passes_files_under_50_mib() {
    let repo = TestRepo::new("pass_under");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"hello\n").unwrap();
    repo.run(&["add", "README.md"]);
    repo.run(&["commit", "-m", "baseline"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    repo.write_dummy("small.mkv", MIB); // 1 MiB
    repo.run(&["add", "small.mkv"]);
    repo.run(&["commit", "-m", "add small"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = zero_sha();

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(
        exit, 0,
        "hook must pass under-threshold file; stderr: {stderr}"
    );
    assert!(
        !stderr.contains("ERROR"),
        "stderr must not contain an ERROR line on success: {stderr}"
    );
}

#[test]
fn pure_deletion_passes() {
    let repo = TestRepo::new("ignore_delete");
    stub_remote(&repo);

    // First commit contains an oversize file. We push it to origin/develop,
    // then commit its deletion and push the deletion. The hook should pass
    // because the only change in the push range is a deletion -- which
    // `--diff-filter=d` (lowercase) excludes.
    fs::write(repo.path.join("README.md"), b"baseline\n").unwrap();
    repo.write_dummy("oversize.mkv", 60 * MIB);
    repo.run(&["add", "."]);
    repo.run(&[
        "commit",
        "-m",
        "baseline (oversize file; deleted in next commit)",
    ]);
    repo.run(&["push", "-u", "origin", "develop"]);

    fs::remove_file(repo.path.join("oversize.mkv")).unwrap();
    repo.run(&["add", "-A"]);
    repo.run(&["commit", "-m", "delete oversize"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = repo.run(&["rev-parse", "origin/develop"]);

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(exit, 0, "pure deletion push must pass: {stderr}");
}

/// Stronger test: in one commit, delete `old_oversize.mkv` AND add `new_oversize.mkv`.
/// The hook must reject (because `new_oversize` is added) AND must report only the
/// added file in stderr -- never the deleted one. This proves both that the threshold
/// fires on additions AND that `--diff-filter=d` correctly filters out the deletion.
///
/// Without this test, the original `pure_deletion_passes` would still pass even if
/// the filter were broken (e.g. accidentally `--diff-filter=D` uppercase), because
/// `git cat-file -s` on a missing path silently returns size 0.
#[test]
fn oversize_add_rejected_when_paired_with_a_deletion() {
    let repo = TestRepo::new("delete_add_pair");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"baseline\n").unwrap();
    repo.write_dummy("old_oversize.mkv", 60 * MIB);
    repo.run(&["add", "."]);
    repo.run(&["commit", "-m", "baseline (old oversize present)"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    // One commit: delete old, add new. Both must be in scope.
    fs::remove_file(repo.path.join("old_oversize.mkv")).unwrap();
    repo.write_dummy("new_oversize.mkv", 51 * MIB);
    repo.run(&["add", "-A"]);
    repo.run(&["commit", "-m", "swap old oversize for new oversize"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = repo.run(&["rev-parse", "origin/develop"]);

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(
        exit, 1,
        "the new oversize add must trigger rejection: {stderr}"
    );
    assert!(
        stderr.contains("new_oversize.mkv"),
        "stderr must name the NEW oversize add (created in the diff): {stderr}"
    );
    assert!(
        !stderr.contains("old_oversize.mkv"),
        "stderr must NOT name the OLD oversize (deleted in the diff; must be filtered out): {stderr}"
    );
}

#[test]
fn empty_diff_passes_cleanly() {
    let repo = TestRepo::new("empty_diff");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"hello\n").unwrap();
    repo.run(&["add", "README.md"]);
    repo.run(&["commit", "-m", "only commit"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = repo.run(&["rev-parse", "origin/develop"]);
    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(exit, 0, "hook must pass when no diff is pushed: {stderr}");
}

#[test]
fn new_branch_falls_back_to_origin_develop_when_present() {
    let repo = TestRepo::new("new_branch");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"hello\n").unwrap();
    repo.run(&["add", "README.md"]);
    repo.run(&["commit", "-m", "initial"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    // Branch off and add a single small file — should be a quick pass.
    repo.run(&["checkout", "-b", "feature"]);
    fs::write(repo.path.join("feature.txt"), b"tiny change\n").unwrap();
    repo.run(&["add", "feature.txt"]);
    repo.run(&["commit", "-m", "add feature"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = zero_sha(); // feature branch not pushed yet

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(
        exit, 0,
        "new-branch diff against origin/develop must pass for small add: {stderr}"
    );
}

// ── Edge-case tests (covering gaps in the original suite) ────────────────

/// `git diff --diff-filter=d` (lowercase) excludes only DELETIONS, not
/// RENAMES. A 60 MiB rename from `a.mkv` to `b.mkv` must still be caught
/// even though the blob hash is unchanged. Without this test, a future
/// contributor could mistakenly switch to uppercase `--diff-filter=D`
/// (which DROPS additions and MODIFICATIONS, only keeping deletions) and
/// silently leak the threshold for this path.
#[test]
fn rename_of_oversize_file_is_rejected() {
    let repo = TestRepo::new("rename_oversize");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"baseline\n").unwrap();
    repo.write_dummy("a.mkv", 60 * MIB);
    repo.run(&["add", "."]);
    repo.run(&["commit", "-m", "baseline with oversize"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    repo.run(&["mv", "a.mkv", "b.mkv"]);
    repo.run(&["commit", "-m", "rename oversize to b.mkv"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = repo.run(&["rev-parse", "origin/develop"]);

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(
        exit, 1,
        "renamed oversize file must still be caught: {stderr}"
    );
    assert!(
        stderr.contains("b.mkv"),
        "stderr must surface the renamed path: {stderr}"
    );
}

/// Boundary case: a file exactly at the threshold (50 MiB) must pass.
/// The script uses strict `>` (greater-than), not `>=`, so the boundary
/// itself is permitted. Without this test, a future off-by-one fix to
/// `>=` could silently tighten the policy without notice.
#[test]
fn exactly_at_threshold_passes() {
    let repo = TestRepo::new("at_threshold");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"baseline\n").unwrap();
    repo.run(&["add", "README.md"]);
    repo.run(&["commit", "-m", "baseline"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    repo.write_dummy("boundary.mkv", 50 * MIB); // exactly 50 MiB
    repo.run(&["add", "boundary.mkv"]);
    repo.run(&["commit", "-m", "add boundary file"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = repo.run(&["rev-parse", "origin/develop"]);

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(
        exit, 0,
        "exactly 50 MiB must pass (uses strict > comparison): {stderr}"
    );
}

#[test]
fn one_byte_over_threshold_rejected() {
    let repo = TestRepo::new("one_byte_over");
    stub_remote(&repo);

    fs::write(repo.path.join("README.md"), b"baseline\n").unwrap();
    repo.run(&["add", "README.md"]);
    repo.run(&["commit", "-m", "baseline"]);
    repo.run(&["push", "-u", "origin", "develop"]);

    repo.write_dummy("oversize_one_byte.bin", 50 * MIB + 1);
    repo.run(&["add", "oversize_one_byte.bin"]);
    repo.run(&["commit", "-m", "add oversize plus one byte"]);
    let local_sha = repo.run(&["rev-parse", "HEAD"]);
    let remote_sha = repo.run(&["rev-parse", "origin/develop"]);

    let (exit, _stdout, stderr) = run_hook(&repo, &local_sha, &remote_sha);
    assert_eq!(exit, 1, "50 MiB + 1 byte must be rejected: {stderr}");
    assert!(
        stderr.contains("oversize_one_byte.bin"),
        "stderr must name the offending file: {stderr}"
    );
}
