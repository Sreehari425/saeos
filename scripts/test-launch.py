"""Check Make launch selection without building or starting a guest."""
import subprocess
import unittest


def dry(*args, valid=True):
    result = subprocess.run(
        ["make", "-n", "KVM=false", "FEATURES=serial", *args],
        capture_output=True, text=True,
    )
    if (result.returncode == 0) != valid:
        raise AssertionError((args, result.stderr))
    return result.stdout.strip()


class LaunchTests(unittest.TestCase):
    def test_native_builds(self):
        for goal in ("all", "bios", "uefi", "iso", "run", "dev", "debug", "mrproper"):
            with self.subTest(goal=goal):
                self.assertNotRegex(dry(goal), r"\bnix(?:-|\s)")
        self.assertIn("target/images/uefi/EFI/BOOT/BOOTX64.EFI", dry())
        self.assertIn("target/images/bios/saeos.bin", dry("BOOT=bios"))
        self.assertIn("--target x86_64-unknown-none", dry("bios", "BOOT=uefi"))
        self.assertIn("--target x86_64-unknown-uefi", dry("uefi", "BOOT=bios"))
        self.assertNotIn("result", dry("mrproper"))
        dry("image", "BOOT=bad", valid=False)

    def test_profiles(self):
        self.assertIn("--profile dev-kernel ", dry("dev"))
        for args in [("run",), ("dev", "BUILD=debug"), ("debug", "IMAGE=dev")]:
            output = dry(*args)
            self.assertIn("--profile dev ", output)
            self.assertIn("runner-uefi-x86_64.sh target/x86_64-unknown-uefi/debug/saeos.efi", output)
        self.assertNotIn("-S -gdb", dry("run", "BUILD=debug"))

    def test_common_machine(self):
        for action in ("run", "dev", "debug"):
            command = dry(action).splitlines()[-1]
            for part in ("uefi", "-m 2G -smp 1", "virtio-gpu-pci", "model=e1000",
                         "virtio-rng-pci", "virtio-blk-pci"):
                self.assertIn(part, command)
            self.assertEqual("-S -gdb" in command, action == "debug")

    def test_overrides(self):
        command = dry("run", "BOOT=bios", "BUILD=debug", "RUN_MEM=3G", "MEM=4G",
                      "SMP=2", "GPU=none", "NET=none", "DISK=none", "RNG=false",
                      "QEMU_ARGS=-cpu max").splitlines()[-1]
        self.assertIn("runner-bios", command)
        self.assertIn("-m 4G -smp 2", command)
        self.assertIn("-nic none", command)
        self.assertNotIn("virtio-", command)
        self.assertTrue(command.endswith("-cpu max"))
        self.assertIn("-m 3G", dry("run", "RUN_MEM=3G"))

    def test_images(self):
        for image in ("gpu", "sway", "wayland", "openssl", "dev", "base"):
            command = dry("debug", "IMAGE=" + image)
            self.assertIn("-S -gdb", command)
            self.assertIn("--features serial\n", command)
        self.assertIn("virtio-gpu-gl-pci", dry("dev", "GPU=virgl"))
        self.assertIn("run-qemu-ssh.sh", dry("run", "SSHD=true"))
        self.assertIn("initramfs-dev-gnu.cpio", dry("dev", "GNU_CORE_UTILS=y"))

    def test_rejections(self):
        for args in ("BOOT=bios GPU=gop", "BOOT=bios IMAGE=sway", "SSHD=true NET=none",
                     "SMP=0", "MEM=bad", "GPU=bad", "IMAGE=missing", "BUILD=bad"):
            dry("run", *args.split(), valid=False)
            dry("help", *args.split())


if __name__ == "__main__":
    unittest.main()
