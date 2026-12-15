"""Package the opt-in desktop and login fixtures over the Wayland image."""
from pathlib import Path
import argparse
import subprocess
import shutil
import re

parser = argparse.ArgumentParser()
parser.add_argument("base", type=Path)
parser.add_argument("output", type=Path)
parser.add_argument("--no-groups", action="store_true")
parser.add_argument("--sway", action="store_true")
parser.add_argument("--preserve-accounts", action="store_true")
args = parser.parse_args()
stage = args.output.with_suffix(".overlay")
stage.mkdir(parents=True, exist_ok=True)
etc = Path("initramfs/etc")
if args.preserve_accounts:
    files = {"saeos/desktop": "1\n"}
    manifest = []
else:
    groups = (etc / "group").read_text()
    if args.no_groups:
        groups = "".join(line.split(":", 3)[0] + ":!:" + line.split(":")[2] + ":\n"
                         for line in groups.splitlines())
    shadow = Path("configs/console.shadow").read_text().rstrip()
    files = {
        "passwd": (etc / "passwd").read_text().rstrip() + "\nguest:!:1001:1001:Guest:/home/guest:/bin/sh\n",
        "group": groups.rstrip() + "\nguest:!:1001:\n",
        "shadow": shadow + "\nguest:" + shadow.split(":", 1)[1] + "\n",
        "saeos/desktop": "1\n",
    }
    if not args.no_groups:
        files["saeos/ttys"] = (etc / "saeos/ttys").read_text().replace("console-policy", "password")

    manifest = ["[[directory]]\ntarget='/home/guest'\nmode=0o700\nuid=1001\ngid=1001\n"]
for path, contents in files.items():
    source = Path(path).name
    (stage / source).write_text(contents)
    mode = 0o600 if path == "shadow" else 0o644
    manifest.append(f"[[file]]\nsource='{source}'\ntarget='/etc/{path}'\nmode={mode:#o}\n")


def package(path, target, mode=0o644):
    source = path.resolve(strict=True)
    manifest.append(f"[[file]]\nsource='{source}'\ntarget='{target}'\nmode={mode:#o}\n")


if args.no_groups:
    package(args.output.parent / "probe", "/bin/probe", 0o755)

if args.sway:
    port = Path(__file__).parent
    root = args.output.parent
    usr = root / "sysroot/usr"
    package(port / "fonts.conf", "/etc/fonts/fonts.conf")
    package(port / "foot.ini", "/etc/xdg/foot/foot.ini")
    for font in (root / "src/dejavu-fonts-ttf/ttf").glob("DejaVuSansMono*.ttf"):
        package(font, "/usr/share/fonts/" + font.name)
    package(usr / "share/terminfo/f/foot", "/usr/share/terminfo/f/foot")
    # Traverse DT_NEEDED in the target sysroot only. The base image supplies
    # the runtime and the complete Wayland stack.
    provided = {"libc.so.1", "libwayland-client.so.0", "libwayland-cursor.so.0",
                "libwayland-server.so.0", "libpixman-1.so.0", "libxkbcommon.so.0",
                "libwlroots-0.18.so"}
    package(port / "sway.conf", "/etc/sway/config")
    for project in sorted((root / "src").iterdir()):
        for notice in sorted(project.iterdir()):
            if notice.is_file() and notice.name.startswith(("COPYING", "LICENSE")):
                package(notice, f"/usr/share/licenses/{project.name}/{notice.name}")
    for notice in ("FTL.TXT", "GPLv2.TXT"):
        package(root / "src/freetype/docs" / notice, "/usr/share/licenses/freetype/" + notice)
    pending = ["bin/foot", "bin/sway", "bin/swaymsg"]
    while pending:
        item = pending.pop()
        path = usr / item
        package(path, "/usr/" + item, 0o755)
        dynamic = subprocess.check_output(["readelf", "-d", path], text=True)
        for soname in re.findall(r"\(NEEDED\).*?\[(.*?)\]", dynamic):
            if soname not in provided:
                provided.add(soname)
                pending.append("lib/" + soname)

config = stage / "image.toml"
config.write_text("\n".join(manifest))
overlay = stage / "accounts.cpio"
subprocess.run(["target/debug/mkinitramfs", "build", config, "-o", overlay], check=True)
with args.output.open("wb") as output:
    for image in (args.base, overlay):
        with image.open("rb") as src:
            shutil.copyfileobj(src, output)
