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


if __name__ == "__main__":
    unittest.main()
