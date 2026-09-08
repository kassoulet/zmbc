import tempfile
import unittest
from pathlib import Path


def remove_incoming_file(filename: str, incoming_dir_path: Path) -> bool:
    """Helper mirroring the path containment and deletion logic in app.py's remove_job route."""
    incoming_dir = incoming_dir_path.resolve()
    try:
        src = (incoming_dir / filename).resolve()
        if src.is_relative_to(incoming_dir) and src.is_file():
            src.unlink()
            return True
    except (OSError, ValueError):
        pass
    return False


class TestRemoveJobSecurity(unittest.TestCase):
    def test_path_traversal_does_not_delete_outside_file(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            base_path = Path(tmpdir)
            incoming_dir = base_path / "incoming"
            incoming_dir.mkdir()

            # Create a secret file outside incoming_dir
            secret_file = base_path / "secret.txt"
            secret_file.write_text("sensitive data")

            # Attempt path traversal deletion
            result = remove_incoming_file("../secret.txt", incoming_dir)

            self.assertFalse(result, "Path traversal file removal should return False")
            self.assertTrue(secret_file.exists(), "File outside incoming_dir must not be deleted!")

    def test_valid_file_removal_succeeds(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            base_path = Path(tmpdir)
            incoming_dir = base_path / "incoming"
            incoming_dir.mkdir()

            # Create a legitimate file inside incoming_dir
            sample_file = incoming_dir / "sample_video.avi"
            sample_file.write_text("video content")

            # Perform removal of legitimate file
            result = remove_incoming_file("sample_video.avi", incoming_dir)

            self.assertTrue(result, "Legitimate file removal should return True")
            self.assertFalse(sample_file.exists(), "File inside incoming_dir should be deleted")


class TestOpenRedirectPrevention(unittest.TestCase):
    def test_safe_redirect_url(self):
        from app import _safe_redirect_url

        allowed = ("/", "/failed", "/settings")

        # Valid allowed relative paths
        self.assertEqual(_safe_redirect_url("/", allowed), "/")
        self.assertEqual(_safe_redirect_url("/failed", allowed), "/failed")
        self.assertEqual(_safe_redirect_url("/settings", allowed), "/settings")

        # Disallowed relative path falls back to default
        self.assertEqual(_safe_redirect_url("/unallowed", allowed, default="/"), "/")
        self.assertEqual(_safe_redirect_url("/unallowed", allowed, default="/settings"), "/settings")

        # Empty / None referer falls back to default
        self.assertEqual(_safe_redirect_url("", allowed, default="/"), "/")

        # Malicious external domain redirects (absolute or scheme-relative)
        self.assertEqual(_safe_redirect_url("https://evil.com", allowed), "/")
        self.assertEqual(_safe_redirect_url("http://evil.com/failed", allowed), "/")
        self.assertEqual(_safe_redirect_url("//evil.com/failed", allowed), "/")
        self.assertEqual(_safe_redirect_url("javascript:alert(1)", allowed), "/")


if __name__ == "__main__":
    unittest.main()
