"""Shared interactive machine for Make and installed SaeOS images."""

import os
from pathlib import Path
import re
import shlex
import sys
import tomllib

from disk import prepare

HERE = Path(__file__).resolve().parent
with (HERE.parent / "runtime.toml").open("rb") as stream:
    defaults = tomllib.load(stream)


def setting(name, section, key, choices=None):
    fallback = defaults[section][key]
    if isinstance(fallback, bool):
        fallback = str(fallback).lower()
    value = os.getenv(name, str(fallback))
    if choices and value not in choices.split():
        raise ValueError(f"{name} must be one of [{choices}], got {value!r}")
    return value


def storage():
    path = setting("DISK", "storage", "disk")
    return (
        None if path in ("", "none", "false") else path,
        setting("DISK_SIZE", "storage", "size"),
    )


def machine(boot, action, image, ssh, raw):
    memory = os.getenv("MEM", setting("RUN_MEM", "machine", "memory"))
    cpus = setting("SMP", "machine", "cpus")
    if not re.fullmatch("[1-9][0-9]*[kKmMgGtTpPeE]?", memory):
        raise ValueError("MEM must be a positive QEMU memory size such as 2G")
    if not re.fullmatch("[1-9][0-9]*", cpus):
        raise ValueError("SMP must be a positive integer")
    accel = setting("KVM", "machine", "kvm", "auto true false")
    available = os.access("/dev/kvm", os.R_OK | os.W_OK)
    if accel == "true" and not available:
        raise ValueError("KVM unavailable, use KVM=false")
    kvm = available and accel != "false"
    gpu = setting("GPU", "graphics", "gpu", "virtio virgl gop none")
    net = setting("NET", "network", "device", "e1000 none")
    rng = setting("RNG", "devices", "rng", "true false")
    backend = setting("SOUND", "audio", "backend")
    card = setting("SOUND_CARD", "audio", "card", "ac97 hda")
    disk, _ = storage()
    if boot not in ("bios", "uefi"):
        raise ValueError("BOOT must be bios or uefi")
    if gpu == "gop" and boot != "uefi":
        raise ValueError("GPU=gop requires BOOT=uefi")
    if image in ("wayland", "sway") and (boot != "uefi" or gpu == "none"):
        raise ValueError(f"IMAGE={image} needs BOOT=uefi and graphics")
    if ssh and (image != "base" or net != "e1000"):
        raise ValueError("SSH requires IMAGE=base NET=e1000")

    args = ["-m", memory, "-smp", cpus]
    drivers = [
        "serial",
        "keyboard",
        "rtc",
        "gpm",
        "framebuffer" if boot == "uefi" else "vga-text",
    ]
    if cpus != "1":
        drivers.append("smp")
    if kvm:
        args += ["-accel", "kvm"]
    if ssh and "-cpu" not in raw:
        args += ["-cpu", "host" if kvm else "max"]
    if gpu == "none":
        args += ["-vga", "none", "-display", "none"]
    elif gpu == "virgl":
        args += [
            "-display",
            setting("GPU_DISPLAY", "graphics", "display"),
            "-vga",
            "none",
            "-device",
            "virtio-gpu-gl-pci,id=saeos-gpu-b,addr=0x06,disable-legacy=on,xres=800,yres=600",
            "-device",
            "VGA,addr=0x04",
        ]
        drivers.append("virtio-gpu-virgl")
    else:
        args += ["-vga", "std"]
    if gpu in ("virtio", "virgl"):
        args += [
            "-device",
            "virtio-gpu-pci,id=saeos-gpu-a,addr=0x05,disable-legacy=on,xres=1024,yres=768",
        ]
        drivers.append("virtio-gpu")
    args += ["-nic", "none" if net == "none" else "user,model=e1000"]
    if net != "none":
        drivers.append(net)
    if rng == "true":
        args += [
            "-object",
            "rng-random,id=devrng,filename=/dev/urandom",
            "-device",
            "virtio-rng-pci,rng=devrng,disable-legacy=on",
        ]
        drivers.append("virtio-rng")
    if disk:
        args += [
            "-drive",
            "file=" + disk.replace(",", ",,") + ",format=raw,if=none,id=d0",
            "-device",
            "virtio-blk-pci,drive=d0,disable-legacy=on",
        ]
        drivers.append("virtio-blk")
    if backend:
        args += ["-audiodev", backend + ",id=snd"]
        args += (
            ["-device", "AC97,audiodev=snd"]
            if card == "ac97"
            else ["-device", "intel-hda", "-device", "hda-output,audiodev=snd"]
        )
        drivers.append(card)
    if action == "debug":
        args += ["-S", "-gdb", "tcp:127.0.0.1:1234", "-no-shutdown"]
    return args + raw, drivers


def main(mode, *params):
    if mode == "firmware":
        print(defaults["boot"]["firmware"])
        return
    disk, size = storage()
    if mode in ("mkdisk", "ensure-disk"):
        if disk:
            prepare(disk, size, replace=mode == "mkdisk")
        return
    if mode == "package":
        boot, root, *extra = params
        action, image, ssh = "run", "base", False
        kernel, archive = (
            ("saeos.elf", "initramfs.cpio")
            if boot == "bios"
            else ("EFI/BOOT/BOOTX64.EFI", "saeos/initramfs.cpio")
        )
        kernel = str(Path(root) / kernel)
        os.environ["INITRAMFS"] = str(Path(root) / archive)
    else:
        boot, action, image, ssh_flag, kernel = params
        ssh = ssh_flag == "true"
        extra = []
    raw = shlex.split(os.getenv("QEMU_ARGS", "")) + extra
    args, drivers = machine(boot, action, image, ssh, raw)
    command = [str(HERE / f"runner-{boot}-x86_64.sh"), kernel, *args]
    if ssh:
        command = ["bash", str(HERE / "run-qemu-ssh.sh"), *command]
    if mode == "check":
        return
    if mode == "make":
        features = set(os.environ["SAEOS_FEATURES"].split(","))
        if "virtio-gpu-virgl" in features:
            features.add("virtio-gpu")
        for driver in drivers:
            if driver not in features:
                print(
                    f"warning: {driver} disabled in .config (see make menuconfig)",
                    file=sys.stderr,
                )
    if os.getenv("SAEOS_PRINT_COMMAND") == "1":
        print(shlex.join(command))
        return
    if disk:
        prepare(disk, size)
    os.execvp(command[0], command)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (ValueError, OSError) as error:
        sys.exit(f"saeos: {error}")
