import struct
import unittest
from app import parse_zmbc_header_from_bytes


class TestZmbcHeaderParsingSecurity(unittest.TestCase):
    def _create_header_bytes(self, version=1, audio_channels=2, audio_bits=16, audio_sample_rate=44100):
        # 12-byte ZMBC envelope: "ZMBC" + 4-byte total len + 4-byte chunk len/type
        envelope = b"ZMBC" + struct.pack("<II", 32, 0)

        # 32-byte content block:
        # offset 0..7: version(H), width(H), height(H), pixel_format(B), compression(B)
        hdr_video = struct.pack("<HHHBB", version, 320, 240, 1, 0)

        # offset 8..14: audio_codec(B), audio_channels(B), audio_bits(B), audio_sample_rate(I)
        hdr_audio = struct.pack("<BBBI", 1, audio_channels, audio_bits, audio_sample_rate)

        # offset 15..31: framerate_num(I), framerate_den(I), frame_count(I), flags(B), dar(B), gop_count(3B)
        hdr_meta = struct.pack("<IIIBB", 60, 1, 100, 0, 0) + b"\x01\x00\x00"

        return envelope + hdr_video + hdr_audio + hdr_meta

    def test_valid_header_parsing(self):
        data = self._create_header_bytes()
        header = parse_zmbc_header_from_bytes(data)
        self.assertIsNotNone(header)
        self.assertEqual(header["width"], 320)
        self.assertEqual(header["height"], 240)

    def test_reject_excessive_audio_channels(self):
        data = self._create_header_bytes(audio_channels=33)
        self.assertIsNone(parse_zmbc_header_from_bytes(data))

    def test_reject_excessive_audio_sample_rate(self):
        data = self._create_header_bytes(audio_sample_rate=1000001)
        self.assertIsNone(parse_zmbc_header_from_bytes(data))

    def test_reject_excessive_audio_bits(self):
        data = self._create_header_bytes(audio_bits=65)
        self.assertIsNone(parse_zmbc_header_from_bytes(data))


# ── Object policy ─────────────────────────────────────────────────────────────
# The upload token is public (compiled into the bundle), so these guard what
# a token holder can and cannot write. Route coroutines are called directly
# with a stub S3 client — no HTTP client dependency.

import asyncio
import io
import os

os.environ.setdefault("PRESIGN_API_TOKEN", "test-token")

import app as relay  # noqa: E402
from fastapi import HTTPException, UploadFile  # noqa: E402

relay.PRESIGN_API_TOKEN = "test-token"
relay.VALIDATE_UPLOADS = False
relay.GENERATE_THUMBGRID = False
relay.UPLOAD_MANIFEST = False
relay.STAMP_META = False
P = relay.OBJECT_KEY_PREFIX


class _NotFound(Exception):
    response = {"Error": {"Code": "404"}}


class StubS3:
    def __init__(self, existing=()):
        self.objects = {k: b"" for k in existing}
        self.puts = []

    def head_object(self, Bucket, Key):
        if Key not in self.objects:
            raise _NotFound()
        return {}

    def put_object(self, Bucket, Key, Body, ContentType, CacheControl):
        self.objects[Key] = Body
        self.puts.append((Key, ContentType, CacheControl))

    def upload_file(self, path, bucket, key, ExtraArgs):
        with open(path, "rb") as f:
            self.objects[key] = f.read()
        self.puts.append((key, ExtraArgs["ContentType"], ExtraArgs["CacheControl"]))


class FakeRequest:
    headers = {"authorization": "Bearer test-token"}


def _upload(stub, key, body=b"x", grant=""):
    relay._s3_client = stub
    f = UploadFile(file=io.BytesIO(body), filename=key.rsplit("/", 1)[-1])
    return asyncio.run(relay.upload_file(FakeRequest(), key=key, grant=grant, file=f))


class TestObjectPolicy(unittest.TestCase):
    def _status(self, fn):
        try:
            fn()
        except HTTPException as e:
            return e.status_code
        return 200

    def test_manifest_and_arbitrary_names_are_refused(self):
        for name in ("manifest.json", "x.html", "x.json", "x.avif", "x.zmbc.html", "a b.zmbc", "x\n.zmbc"):
            self.assertEqual(self._status(lambda: _upload(StubS3(), P + name)), 400, name)

    def test_a_new_video_is_stored_with_server_headers_and_returns_a_grant(self):
        stub = StubS3()
        res = _upload(stub, P + "demo.zmbc", b"zmbc-bytes")
        self.assertEqual(stub.puts, [(P + "demo.zmbc", "application/octet-stream", "public, max-age=31536000, immutable")])
        self.assertTrue(relay._grant_valid(P + "demo.zmbc", res["grant"]))

    def test_an_existing_video_is_never_overwritten(self):
        stub = StubS3(existing=[P + "demo.zmbc"])
        self.assertEqual(self._status(lambda: _upload(stub, P + "demo.zmbc")), 409)
        self.assertEqual(stub.puts, [])

    def test_a_thumbgrid_needs_the_grant_of_its_own_video(self):
        stub = StubS3(existing=[P + "victim.zmbc"])
        self.assertEqual(self._status(lambda: _upload(stub, P + "victim-thumbgrid.avif")), 403)
        other = relay._make_grant(P + "mine.zmbc")
        self.assertEqual(self._status(lambda: _upload(stub, P + "victim-thumbgrid.avif", grant=other)), 403)
        for video_key in ("victim.zmbc", "victim.mkv"):
            ok = relay._make_grant(P + video_key)
            _upload(stub, P + "victim-thumbgrid.avif", b"avif", grant=ok)
            self.assertEqual(stub.puts[-1][1], "image/avif")

    def test_a_poster_needs_the_grant_of_its_own_video(self):
        stub = StubS3(existing=[P + "victim.mkv"])
        self.assertEqual(self._status(lambda: _upload(stub, P + "victim.thumb.avif")), 403)
        grant = relay._make_grant(P + "victim.mkv")
        _upload(stub, P + "victim.thumb.avif", b"avif", grant=grant)
        self.assertEqual(stub.puts[-1][1], "image/avif")

    def test_a_sidecar_upload_skips_server_grid_generation(self):
        # Regression: the server-side grid renderer ran for sidecars too and
        # asserted on the video-only temp file, returning 500 for every AVIF.
        stub = StubS3(existing=[P + "victim.mkv"])
        grant = relay._make_grant(P + "victim.mkv")
        old_validate, old_grid = relay.VALIDATE_UPLOADS, relay.GENERATE_THUMBGRID
        relay.VALIDATE_UPLOADS = relay.GENERATE_THUMBGRID = True
        try:
            _upload(stub, P + "victim-thumbgrid.avif", b"avif", grant=grant)
        finally:
            relay.VALIDATE_UPLOADS, relay.GENERATE_THUMBGRID = old_validate, old_grid
        self.assertEqual(stub.puts[-1][0], P + "victim-thumbgrid.avif")

    def test_expired_or_forged_grants_fail(self):
        key = P + "v.zmbc"
        old = relay._make_grant(key, now=0)
        self.assertFalse(relay._grant_valid(key, old))
        self.assertFalse(relay._grant_valid(key, "9999999999.deadbeef"))
        self.assertFalse(relay._grant_valid(key, "garbage"))

    def test_metadata_must_be_a_small_json_object(self):
        stub = StubS3()
        self.assertEqual(self._status(lambda: _upload(stub, P + "v.meta.json", b"not json")), 422)
        self.assertEqual(self._status(lambda: _upload(stub, P + "v.meta.json", b"[1,2]")), 422)
        self.assertEqual(self._status(lambda: _upload(stub, P + "v.meta.json", b"{}" + b" " * (300 * 1024))), 413)
        _upload(stub, P + "v.meta.json", b'{"title": "ok"}')
        self.assertEqual(stub.puts[-1][1:], ("application/json", "public, max-age=86400, stale-while-revalidate=3600"))

    def test_client_content_type_is_ignored(self):
        # The route no longer accepts Content-Type / Cache-Control at all.
        import inspect
        params = inspect.signature(relay.upload_file).parameters
        self.assertNotIn("content_type", params)
        self.assertNotIn("cache_control", params)

    def test_sidecar_manifest_fields_are_type_checked(self):
        got = relay._sidecar_manifest_fields({
            "title": {"x": 1}, "pouet_id": "12a", "ranked": True, "popularity": "hi",
            "tags": "not-a-list", "groups": ["A", 3, " B ", ""], "visibility": "everyone",
            "description": "d" * 5000, "platform": "DOS",
        })
        self.assertEqual(got, {"groups": ["A", "B"], "description": "d" * 2000, "platform": "DOS"})
        self.assertEqual(relay._sidecar_manifest_fields({"pouet_id": "42", "visibility": "unlisted"}),
                         {"pouet_id": 42, "visibility": "unlisted"})

    def test_non_finite_floats_sanitized_in_sidecars(self):
        got = relay._sidecar_manifest_fields({
            "title": "Valid Title",
            "popularity": float("nan"),
        })
        self.assertNotIn("popularity", got)

        got_inf = relay._sidecar_manifest_fields({
            "title": "Valid Title",
            "popularity": float("inf"),
        })
        self.assertNotIn("popularity", got_inf)

        const = relay._sidecar_const_fields({
            "popularity": float("nan"),
            "voteavg": "nan",
        })
        self.assertEqual(const, [])

    def test_sidecar_const_fields_handles_untrusted_types(self):
        # Must not raise KeyError or TypeError on malformed/nested types for groups, platforms, or title
        got = relay._sidecar_const_fields({
            "title": {"nested": "dict"},
            "group": {"x": 1},
            "groups": {"a": 1},
            "platforms": 123,
            "platform": True,
            "pouet_id": 42,
        })
        self.assertEqual(got, [("pouet_id", "42")])

        # Valid strings/lists are extracted correctly
        got_valid = relay._sidecar_const_fields({
            "title": "My Demo",
            "groups": ["My Group", "Other Group"],
            "platforms": ["DOS", "Windows"],
            "type": "64k",
        })
        self.assertEqual(dict(got_valid), {
            "title": "My Demo",
            "author": "My Group",
            "platform": "DOS",
            "type": "64k",
        })

    def test_oversized_upload_is_refused_from_content_length(self):
        async def run():
            class R:
                method = "POST"
                class url:
                    path = "/upload"
                headers = {"content-length": str(relay.MAX_UPLOAD_BYTES + 10 * 1024 * 1024)}
            async def never(_):
                raise AssertionError("body must not be read")
            return await relay._limit_upload_body(R(), never)
        self.assertEqual(asyncio.run(run()).status_code, 413)


# ── AV1 renditions (`.mkv`) ───────────────────────────────────────────────────
# An MKV carrying AV1 video + Opus audio is accepted, checked with
# `zmbc-inspect container`, stored, and given the same sidecar grant as a
# `.zmbc` so the uploader can stage its in-pass grid and poster. When it has
# no staged grid the relay renders one, which is what makes a catalog poller list
# the rendition. The validator/thumbnailer are stubbed here; the real checks
# run in `zmbc-inspect`'s own suite and in the end-to-end upload test.


class TestAv1MkvUploads(unittest.TestCase):
    def setUp(self):
        self._validate_uploads = relay.VALIDATE_UPLOADS
        self._thumbgrid = relay.GENERATE_THUMBGRID
        self._manifest = relay.UPLOAD_MANIFEST
        # ON, so the assertions below prove the per-kind gating rather than
        # a suite-wide default that happens to be off.
        relay.VALIDATE_UPLOADS = True
        relay.GENERATE_THUMBGRID = True
        relay.UPLOAD_MANIFEST = True
        self._real_container = relay.validate_container
        self._real_zmbc = relay.validate_zmbc
        self._real_generate = relay.generate_thumbgrid
        self.checked: list[str] = []
        self.grids: list[str] = []

    def tearDown(self):
        relay.VALIDATE_UPLOADS = self._validate_uploads
        relay.GENERATE_THUMBGRID = self._thumbgrid
        relay.UPLOAD_MANIFEST = self._manifest
        relay.validate_container = self._real_container
        relay.validate_zmbc = self._real_zmbc
        relay.generate_thumbgrid = self._real_generate

    def _status(self, fn):
        try:
            fn()
        except HTTPException as e:
            return e.status_code
        return 200

    def _stub_validator(self, ok=True, detail="VALID: demo.mkv — 320x200 AV1 + Opus"):
        def fake_container(path):
            self.checked.append(path)
            self.assertTrue(os.path.exists(path), "the spooled upload is what gets checked")
            return ok, detail

        def must_not_run(_path):
            self.fail("a .mkv must go through `container`, not the .zmbc validator")

        relay.validate_container = fake_container
        relay.validate_zmbc = must_not_run

    def _stub_grid(self, avif=b"grid-bytes"):
        def fake_generate(path):
            self.grids.append(path)
            return avif

        relay.generate_thumbgrid = fake_generate

    def test_an_av1_mkv_is_validated_stored_and_catalogued_with_a_grid(self):
        self._stub_validator()
        self._stub_grid()
        stub = StubS3()
        res = _upload(stub, P + "demo.mkv", body=b"mkv-bytes")
        self.assertEqual(len(self.checked), 1, "the rendition is validated once")
        self.assertEqual(
            stub.puts,
            [
                (P + "demo.mkv", "video/x-matroska", "public, max-age=31536000, immutable"),
                (P + "demo-thumbgrid.avif", "image/avif", "public, max-age=31536000, immutable"),
            ],
            "the rendition and the server-rendered grid are stored",
        )
        self.assertEqual(stub.objects[P + "demo.mkv"], b"mkv-bytes", "bytes relayed verbatim")
        self.assertEqual(len(self.grids), 1, "the grid is rendered once, from the spooled upload")
        self.assertTrue(relay._grant_valid(P + "demo.mkv", res["grant"]),
                        "the rendition gets the grant its sidecars need")

    def test_an_mkv_that_fails_the_av1_check_is_rejected(self):
        self._stub_validator(
            ok=False,
            detail="video track codec is 'V_MPEG4/ISO/AVC', expected 'V_AV1' (AV1)",
        )
        stub = StubS3()
        status = self._status(lambda: _upload(stub, P + "h264.mkv", body=b"mkv-bytes"))
        self.assertEqual(status, 422)
        self.assertEqual(stub.puts, [], "a rejected rendition never reaches the bucket")

    def test_an_existing_mkv_is_never_overwritten(self):
        self._stub_validator()
        stub = StubS3(existing=[P + "demo.mkv"])
        self.assertEqual(
            self._status(lambda: _upload(stub, P + "demo.mkv", body=b"mkv-bytes")), 409
        )

    def test_the_container_subcommand_is_what_the_relay_runs(self):
        calls = []

        class Proc:
            returncode = 0
            stdout = "VALID: demo.mkv — 320x200 V_AV1, A_OPUS, 12.0s"
            stderr = ""

        def fake_run(argv, **kwargs):
            calls.append(argv)
            return Proc()

        original = relay.subprocess.run
        relay.subprocess.run = fake_run
        try:
            ok, detail = relay.validate_container("/tmp/x.mkv")
            self.assertTrue(ok)
            self.assertIn("V_AV1", detail)
            self.assertEqual(calls, [[relay.ZMBC_INSPECT_BIN, "container", "/tmp/x.mkv"]])
            relay.validate_zmbc("/tmp/x.zmbc")
            self.assertEqual(
                calls[-1],
                [relay.ZMBC_INSPECT_BIN, "validate", "/tmp/x.zmbc"],
                ".zmbc uploads keep their own check",
            )
        finally:
            relay.subprocess.run = original


if __name__ == "__main__":
    unittest.main()
