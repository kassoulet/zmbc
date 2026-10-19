import tempfile
import unittest
from pathlib import Path


def remove_incoming_file(filename: str, incoming_dir_path: Path) -> bool:
    """Helper mirroring the path containment and deletion logic in app.py's remove_job route."""
    incoming_dir = incoming_dir_path.resolve()
    try:
        src = (incoming_dir / filename.lstrip("/")).resolve()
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

    def test_absolute_path_with_leading_slash_does_not_override_base_dir(self):
        with tempfile.TemporaryDirectory() as tmpdir:
            base_path = Path(tmpdir)
            incoming_dir = base_path / "incoming"
            incoming_dir.mkdir()

            # Create a secret file outside incoming_dir
            secret_file = base_path / "secret.txt"
            secret_file.write_text("sensitive data")

            # Attempt absolute path deletion with leading slash
            abs_path_attempt = str(secret_file)
            result = remove_incoming_file(abs_path_attempt, incoming_dir)

            self.assertFalse(result, "Absolute path file removal should return False")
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


class TestLogPathSecurity(unittest.TestCase):
    def test_log_viewer_handles_path_traversal_with_http_exception(self):
        from app import create_app, AppState
        from fastapi.testclient import TestClient

        state = AppState()
        config = {"data_dir": "/tmp", "incoming_dir": "/tmp/incoming"}
        app = create_app(state, config)
        client = TestClient(app)

        response = client.get("/logs/..%2F..%2Fetc%2Fpasswd")
        self.assertEqual(response.status_code, 400)
        self.assertIn("invalid log filename", response.json().get("detail", ""))

    def test_log_path_prevents_path_traversal(self):
        from app import log_path

        with tempfile.TemporaryDirectory() as tmpdir:
            data_dir = Path(tmpdir)
            logs_dir = data_dir / "logs"
            logs_dir.mkdir()

            # Legitimate filename should resolve inside logs_dir
            p = log_path(str(data_dir), "sample_job", "mkv")
            self.assertEqual(p, (logs_dir / "sample_job.mkv.log").resolve())

            # Absolute path override attempt should not escape logs_dir
            p_abs = log_path(str(data_dir), "/etc/passwd", "mkv")
            self.assertTrue(p_abs.is_relative_to(logs_dir.resolve()))
            self.assertEqual(p_abs, (logs_dir / "etc/passwd.mkv.log").resolve())

            # Path traversal attempt with .. should raise ValueError
            with self.assertRaises(ValueError):
                log_path(str(data_dir), "../../etc/passwd", "mkv")

    def test_log_path_handled_safely_in_job_detail(self):
        from app import log_path

        with tempfile.TemporaryDirectory() as tmpdir:
            data_dir = str(tmpdir)
            filename = "../../etc/passwd"
            # Simulating api_job_detail handling
            zoom_info = {}
            for stage in ("mkv", "zmbc"):
                try:
                    p = log_path(data_dir, filename, stage)
                    if p.exists():
                        zoom_info[stage] = "found"
                except ValueError:
                    continue
            self.assertEqual(zoom_info, {})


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


class TestXSSPrevention(unittest.TestCase):
    def test_html_response_escapes_xss_payload(self):
        import html
        from app import create_app, AppState

        state = AppState()
        config = {"data_dir": "/tmp", "incoming_dir": "/tmp/incoming"}
        app = create_app(state, config)

        xss_payload = "<script>alert('xss')</script>"
        escaped_payload = html.escape(xss_payload)

        # Test video_info route with non-existent file containing XSS payload
        from fastapi.testclient import TestClient
        client = TestClient(app)

        response = client.get(f"/video/{xss_payload}")
        self.assertEqual(response.status_code, 404)
        self.assertIn(escaped_payload, response.text)
        self.assertNotIn(xss_payload, response.text)


class TestFFmpegConcatEscaping(unittest.TestCase):
    def test_escape_concat_path(self):
        from app import _escape_concat_path

        # Standard path
        self.assertEqual(_escape_concat_path("/tmp/video.avi"), "file '/tmp/video.avi'")

        # Path with single quote
        self.assertEqual(
            _escape_concat_path("/tmp/video's_test.avi"),
            "file '/tmp/video\\'s_test.avi'",
        )

        # Path with backslash
        self.assertEqual(
            _escape_concat_path(r"/tmp/video\test.avi"),
            r"file '/tmp/video\\test.avi'",
        )

        # Path with newlines
        self.assertEqual(
            _escape_concat_path("/tmp/video\n_test\r.avi"),
            "file '/tmp/video_test.avi'",
        )


if __name__ == "__main__":
    unittest.main()
