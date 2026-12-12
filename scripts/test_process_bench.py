import contextlib
import importlib.util
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "process_bench", Path(__file__).with_name("process-bench.py")
)
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)


class ProcessBenchTest(unittest.TestCase):
    def run_bench(self, mode, sample):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory) / "base.cpio"
            overlay = Path(directory) / "overlay.cpio"
            kernel = Path(directory) / "saeos"
            base.write_bytes(b"base")
            overlay.write_bytes(b"overlay")
            kernel.write_bytes(b"original kernel")
            argv = [
                "process-bench.py", "--initramfs", str(base), "--overlay", str(overlay),
                "--profile", "dev-kernel", "--mode", mode, "runner", str(kernel),
                "--", "-m", "4G",
            ]
            output = io.StringIO()
            with (
                patch.object(sys, "argv", argv),
                patch.object(bench.subprocess, "check_output", return_value="QEMU fixture\n"),
                patch.object(bench, "run_sample", side_effect=sample) as run_sample,
                contextlib.redirect_stdout(output),
            ):
                bench.main()
            self.assertEqual(run_sample.call_count, 3)
            self.assertEqual(base.read_bytes(), b"base")
            return output.getvalue()

    def test_medians_use_guest_elapsed_time_and_counts(self):
        elapsed = [1_000_000, 7_000_000, 3_000_000]

        def sample(args, image, kernel, qemu_args, index):
            self.assertEqual(image.read_bytes(), b"baseoverlay")
            self.assertEqual(qemu_args, ["-m", "4G"])
            self.assertEqual(args.profile, "dev-kernel")
            counts = {"fork-exit-wait": 1000, "true": 1000,
                      "clang-version": 100, "compile": 100, "link": 100}
            time = elapsed[index - 1]
            values = {}
            for name, count in counts.items():
                values[(name, "cold", 1)] = time
                values[(name, "warm", count)] = time * count
            values[("bash-configure", "single", 1)] = time * 2
            return values, {"exec_count": index * 10}

        output = self.run_bench("full", sample)
        self.assertRegex(output, r"fork-exit-wait\s+cold\s+1\s+3\.000\s+3\.000")
        self.assertRegex(output, r"clang-version\s+warm\s+100\s+300\.000\s+3\.000")
        self.assertRegex(output, r"bash-configure\s+single\s+1\s+6\.000\s+6\.000")
        self.assertRegex(output, r"exec_count\s+20\b")

    def test_missing_guest_measurement_fails(self):
        with self.assertRaisesRegex(ValueError, "unexpected timings"):
            self.run_bench("quick", lambda *_: ({}, {"exec_count": 1}))

    def test_quick_aggregates_without_configure(self):
        def sample(*_):
            counts = {"fork-exit-wait": 10, "true": 10,
                      "clang-version": 2, "compile": 2, "link": 2}
            timings = {}
            for name, count in counts.items():
                timings[(name, "cold", 1)] = 1_000_000
                timings[(name, "warm", count)] = 500_000 * count
            return timings, {"exec_count": 1}

        output = self.run_bench("quick", sample)
        self.assertIn("Quick mode skips Bash configure", output)
        self.assertRegex(output, r"link\s+warm\s+2\s+1\.000\s+0\.500")

    def test_boots_reuse_kernel_after_build_replaces_original(self):
        snapshots = []

        def sample(args, image, kernel, qemu_args, index):
            self.assertEqual(kernel.parent, image.parent)
            self.assertEqual(kernel.read_bytes(), b"original kernel")
            snapshots.append(kernel)
            if index == 1:
                replacement = args.kernel.with_suffix(".new")
                replacement.write_bytes(b"replacement kernel")
                replacement.replace(args.kernel)
            else:
                self.assertEqual(args.kernel.read_bytes(), b"replacement kernel")
            counts = {"fork-exit-wait": 10, "true": 10,
                      "clang-version": 2, "compile": 2, "link": 2}
            timings = {(name, phase, count if phase == "warm" else 1): 1_000_000
                       for name, count in counts.items() for phase in ("cold", "warm")}
            return timings, {"exec_count": 1}

        self.run_bench("quick", sample)
        self.assertEqual(len(set(snapshots)), 1)


if __name__ == "__main__":
    unittest.main()
