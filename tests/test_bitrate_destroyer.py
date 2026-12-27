from __future__ import annotations

from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import bitrate_destroyer as bd


@unittest.skipUnless(
    shutil.which("ffmpeg") and shutil.which("ffprobe"),
    "ffmpeg and ffprobe are required for integration tests",
)
class BitrateDestroyerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp_dir = tempfile.TemporaryDirectory()
        self.work = Path(self.tmp_dir.name)
        self.sample_wav = self.work / "test_melody.wav"
        # Synthesize a 4-second stereo 44.1 kHz two-tone baroque-interval test file (E5 + G#5)
        subprocess.run(
            [
                "ffmpeg",
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=659.25:sample_rate=44100:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=830.61:sample_rate=44100:duration=4",
                "-filter_complex",
                "[0:a][1:a]amerge=inputs=2,volume=-6dB",
                "-c:a",
                "pcm_s16le",
                str(self.sample_wav),
            ],
            check=True,
        )

    def tearDown(self) -> None:
        self.tmp_dir.cleanup()

    def test_default_dvla_dwp_preset_produces_8kbps_mono_mp3(self) -> None:
        out_mp3 = self.work / "out_8k.mp3"
        rc = bd.main([str(self.sample_wav), "-o", str(out_mp3)])
        self.assertEqual(rc, 0)
        self.assertTrue(out_mp3.is_file())

        stats = bd.probe_audio("ffprobe", out_mp3)
        self.assertEqual(stats.codec_name, "mp3")
        self.assertEqual(stats.sample_rate, 8000)
        self.assertEqual(stats.channels, 1)
        self.assertLessEqual(stats.bitrate_bps, 64_000)
        # Stream bitrate should be ~8 kbps (allow small container/ID3 overhead)
        self.assertLessEqual(stats.bitrate_bps, 12_000)
        self.assertGreater(stats.duration_sec, 3.5)

    def test_custom_bitrate_and_presets(self) -> None:
        for preset_name, target_br in (("office-pbx", "32k"), ("nuclear", "8k")):
            out_mp3 = self.work / f"out_{preset_name}.mp3"
            rc = bd.main(
                [
                    str(self.sample_wav),
                    "-p",
                    preset_name,
                    "-b",
                    target_br,
                    "--no-hum",
                    "--no-hiss",
                    "-o",
                    str(out_mp3),
                ]
            )
            self.assertEqual(rc, 0)
            stats = bd.probe_audio("ffprobe", out_mp3)
            self.assertEqual(stats.channels, 1)
            self.assertLessEqual(stats.bitrate_bps, 64_000)

    def test_loop_seconds_trims_and_repeats(self) -> None:
        out_mp3 = self.work / "looped.mp3"
        rc = bd.main(
            [
                str(self.sample_wav),
                "--loop-seconds",
                "1.5",
                "--loops",
                "3",
                "-o",
                str(out_mp3),
            ]
        )
        self.assertEqual(rc, 0)
        stats = bd.probe_audio("ffprobe", out_mp3)
        # 1.5s * 3 loops = ~4.5s
        self.assertAlmostEqual(stats.duration_sec, 4.5, delta=0.35)

    def test_fallback_when_optional_codecs_unavailable(self) -> None:
        # Simulate a minimal FFmpeg build with only pcm_s16le + libmp3lame
        minimal_encoders = {"pcm_s16le", "libmp3lame"}
        cmds, warnings = bd.plan_pipeline_commands(
            ffmpeg_bin="ffmpeg",
            input_path=self.sample_wav,
            output_path=self.work / "fallback.mp3",
            work_dir=self.work,
            preset=bd.PRESETS["dvla-dwp"],
            encoders=minimal_encoders,
        )
        self.assertEqual(len(cmds), 2)  # stage 1 PCM + stage 2 MP3
        self.assertGreaterEqual(len(warnings), 2)

    def test_dry_run_does_not_write_file(self) -> None:
        out_mp3 = self.work / "never_created.mp3"
        rc = bd.main([str(self.sample_wav), "-o", str(out_mp3), "--dry-run"])
        self.assertEqual(rc, 0)
        self.assertFalse(out_mp3.exists())

    def test_bitrate_only_skips_codec_chain(self) -> None:
        out_mp3 = self.work / "plain_8k.mp3"
        rc = bd.main(
            [str(self.sample_wav), "--bitrate-only", "-b", "8k", "-o", str(out_mp3)]
        )
        self.assertEqual(rc, 0)
        stats = bd.probe_audio("ffprobe", out_mp3)
        self.assertEqual(stats.codec_name, "mp3")
        self.assertEqual(stats.channels, 1)
        self.assertLessEqual(stats.bitrate_bps, 12_000)

        cmds, _ = bd.plan_pipeline_commands(
            ffmpeg_bin="ffmpeg",
            input_path=self.sample_wav,
            output_path=out_mp3,
            work_dir=self.work,
            preset=bd.PRESETS["dvla-dwp"],
            encoders={"libmp3lame", "pcm_alaw", "g726", "libopencore_amrnb"},
            bitrate_only=True,
        )
        self.assertEqual(len(cmds), 1)

    def test_chime_every_generates_valid_output(self) -> None:
        out_mp3 = self.work / "chimed.mp3"
        rc = bd.main(
            [str(self.sample_wav), "--chime-every", "1.5", "-o", str(out_mp3)]
        )
        self.assertEqual(rc, 0)
        stats = bd.probe_audio("ffprobe", out_mp3)
        self.assertEqual(stats.codec_name, "mp3")
        self.assertGreater(stats.duration_sec, 3.5)

    def test_output_format_wav(self) -> None:
        out_wav = self.work / "out_alaw.wav"
        rc = bd.main([str(self.sample_wav), "-f", "wav", "-o", str(out_wav)])
        self.assertEqual(rc, 0)
        stats = bd.probe_audio("ffprobe", out_wav)
        self.assertEqual(stats.codec_name, "pcm_alaw")
        self.assertEqual(stats.channels, 1)
        self.assertEqual(stats.sample_rate, 8000)

    def test_output_format_amr(self) -> None:
        if "libopencore_amrnb" not in bd.get_available_encoders("ffmpeg"):
            self.skipTest("FFmpeg build lacks libopencore_amrnb encoder")
        out_amr = self.work / "out_vocoder.amr"
        rc = bd.main([str(self.sample_wav), "-f", "amr", "-o", str(out_amr)])
        self.assertEqual(rc, 0)
        amr_stats = bd.probe_audio("ffprobe", out_amr)
        self.assertEqual(amr_stats.codec_name, "amr_nb")
        self.assertEqual(amr_stats.channels, 1)
        self.assertEqual(amr_stats.sample_rate, 8000)

    def test_rejects_non_finite_and_unbounded_numeric_cli_args(self) -> None:
        for bad_args in (
            [str(self.sample_wav), "--loop-seconds", "nan"],
            [str(self.sample_wav), "--loop-seconds", "99999"],
            [str(self.sample_wav), "--loop-seconds", "600", "--loops", "20"],
            [str(self.sample_wav), "--chime-every", "inf"],
            [str(self.sample_wav), "--chime-every", "99999"],
            [str(self.sample_wav), "--overdrive-db", "nan"],
            [str(self.sample_wav), "--overdrive-db", "999"],
            [str(self.sample_wav), "--loops", "999999"],
        ):
            with self.assertRaises(SystemExit) as ctx:
                bd.main(bad_args)
            self.assertEqual(ctx.exception.code, 2)

    def test_probe_audio_handles_malformed_ffprobe_metadata(self) -> None:
        from unittest.mock import patch

        fake_proc = subprocess.CompletedProcess(
            args=["ffprobe"],
            returncode=0,
            stdout='{"streams":[{"codec_name":"mp3","sample_rate":"N/A","channels":"bad","bit_rate":"N/A"}],"format":{"duration":"N/A","size":"bad","bit_rate":"N/A"}}',
            stderr="",
        )
        with patch("bitrate_destroyer.subprocess.run", return_value=fake_proc):
            stats = bd.probe_audio("ffprobe", self.sample_wav)
        self.assertEqual(stats.duration_sec, 0.0)
        self.assertEqual(stats.sample_rate, 0)
        self.assertEqual(stats.channels, 0)
        self.assertGreater(stats.size_bytes, 0)

    def test_handles_leading_dash_filename_safely(self) -> None:
        dash_input = self.work / "-dash_track.wav"
        shutil.copy(self.sample_wav, dash_input)
        out_mp3 = self.work / "dash_out.mp3"
        rc = bd.main([str(dash_input), "--bitrate-only", "-o", str(out_mp3)])
        self.assertEqual(rc, 0)
        self.assertTrue(out_mp3.is_file())

    def test_batch_mode_rejects_existing_file_as_output_directory(self) -> None:
        second_wav = self.work / "second.wav"
        shutil.copy(self.sample_wav, second_wav)
        existing_file = self.work / "not_a_dir.mp3"
        existing_file.write_bytes(b"placeholder")
        rc = bd.main(
            [str(self.sample_wav), str(second_wav), "-o", str(existing_file)]
        )
        self.assertEqual(rc, 1)

    def test_amr_fallback_path_and_strict_mode(self) -> None:
        # Simulate FFmpeg without libopencore_amrnb -> falls back to libgsm with warning
        cmds, warnings = bd.plan_pipeline_commands(
            ffmpeg_bin="ffmpeg",
            input_path=self.sample_wav,
            output_path=self.work / "fallback_amr.mp3",
            work_dir=self.work,
            preset=bd.PRESETS["dvla-dwp"],
            encoders={"pcm_alaw", "g726", "libgsm", "libmp3lame"},
        )
        self.assertTrue(any("libopencore_amrnb" in w for w in warnings))
        self.assertTrue(any("libgsm" in part for cmd in cmds for part in cmd))

        # strict_codecs=True raises cleanly when libopencore_amrnb is missing
        with self.assertRaises(bd.BitrateDestroyerError):
            bd.plan_pipeline_commands(
                ffmpeg_bin="ffmpeg",
                input_path=self.sample_wav,
                output_path=self.work / "strict_amr.mp3",
                work_dir=self.work,
                preset=bd.PRESETS["dvla-dwp"],
                encoders={"pcm_alaw", "g726", "libmp3lame"},
                strict_codecs=True,
            )

    def test_python_presets_match_shared_presets_json(self) -> None:
        import json

        catalog_path = Path(bd.__file__).with_name("presets.json")
        self.assertTrue(catalog_path.is_file())
        data = json.loads(catalog_path.read_text(encoding="utf-8"))
        by_id = {entry["id"]: entry for entry in data["presets"]}
        for name, preset in bd.PRESETS.items():
            self.assertIn(name, by_id)
            self.assertEqual(preset.mp3_bitrate, by_id[name]["mp3_bitrate"])
            self.assertEqual(preset.highpass_hz, by_id[name]["highpass_hz"])
            self.assertEqual(preset.lowpass_hz, by_id[name]["lowpass_hz"])

    def test_corrupt_media_and_missing_stream_leave_no_partial_output(self) -> None:
        from unittest.mock import patch

        corrupt = self.work / "corrupt.mp3"
        corrupt.write_bytes(b"not valid audio data")
        out_mp3 = self.work / "should_not_exist.mp3"
        with self.assertRaises(bd.BitrateDestroyerError):
            bd.destroy_audio_file(corrupt, out_mp3, bd.PRESETS["dvla-dwp"])
        self.assertFalse(out_mp3.exists())
        self.assertEqual(list(self.work.glob(".bitrate_destroyer_*")), [])

        empty_streams = subprocess.CompletedProcess(
            args=["ffprobe"], returncode=0, stdout='{"streams":[]}', stderr=""
        )
        with patch("bitrate_destroyer.subprocess.run", return_value=empty_streams):
            with self.assertRaises(bd.BitrateDestroyerError):
                bd.probe_audio("ffprobe", self.sample_wav)

        bad_json = subprocess.CompletedProcess(
            args=["ffprobe"], returncode=0, stdout="{not-json", stderr=""
        )
        with patch("bitrate_destroyer.subprocess.run", return_value=bad_json):
            with self.assertRaises(bd.BitrateDestroyerError):
                bd.probe_audio("ffprobe", self.sample_wav)

        with patch(
            "bitrate_destroyer.subprocess.run",
            side_effect=subprocess.TimeoutExpired(cmd="ffprobe", timeout=1),
        ):
            with self.assertRaises(bd.BitrateDestroyerError):
                bd.probe_audio("ffprobe", self.sample_wav, timeout_sec=1)

    def test_atomic_output_replaces_existing_file(self) -> None:
        out_mp3 = self.work / "already_exists.mp3"
        out_mp3.write_bytes(b"stale previous content")
        _, out_stats, _ = bd.destroy_audio_file(
            self.sample_wav,
            out_mp3,
            bd.PRESETS["dvla-dwp"],
            bitrate_only=True,
        )
        self.assertIsNotNone(out_stats)
        self.assertEqual(out_stats.codec_name, "mp3")
        self.assertNotEqual(out_mp3.read_bytes(), b"stale previous content")
        self.assertEqual(list(self.work.glob(".bitrate_destroyer_*")), [])

    def test_pipeline_hardening_flags_present(self) -> None:
        cmds, _ = bd.plan_pipeline_commands(
            ffmpeg_bin="ffmpeg",
            input_path=self.sample_wav,
            output_path=self.work / "hardened.mp3",
            work_dir=self.work,
            preset=bd.PRESETS["nuclear"],
            encoders={"pcm_alaw", "g726", "libgsm", "libopencore_amrnb", "libmp3lame"},
        )
        for cmd in cmds:
            pairs = list(zip(cmd, cmd[1:]))
            self.assertIn(("-protocol_whitelist", "file,pipe"), pairs)
        final_pairs = list(zip(cmds[-1], cmds[-1][1:]))
        self.assertIn(("-map_metadata", "-1"), final_pairs)


if __name__ == "__main__":
    unittest.main()
