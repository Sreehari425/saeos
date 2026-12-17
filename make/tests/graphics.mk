# Sound: usertest plays tones on each sound card while QEMU records what
# the card outputs; check-wav.py then requires each tone, in order, at its
# pitch, unbroken (see the script). A wrong sample rate shows as a wrong
# pitch, a lost period as a phase jump.
SOUND_TONES := 440:1 440:0.5 1000:0.5 880:0.15 550:0.15 660:0.5
SOUND_RUN = CMDLINE='init=/test/bin/usertest -- sound' QEMU_TEST_EXPECT="usertest: sound PASS" \
	QEMU_TEST_POSTCHECK="./scripts/check-wav.py $(2) $(SOUND_TONES)" $(USER_TEST_RUN) $(1) -m 2G \
	-audiodev wav,id=snd,path=$(2) $(3)
# Each card on both boot paths; HD Audio on q35 too (the ICH9 controller).
Q35_HDA_DEVICES = -machine q35 -device ich9-intel-hda -device hda-output$(COMMA)audiodev=snd
sound-test: initramfs-test
	./scripts/check-wav.py --self-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call SOUND_RUN,$(BIOS_TEST_IMAGE),target/sound-bios-ac97.wav,$(AC97_DEVICES))
	$(call SOUND_RUN,$(BIOS_TEST_IMAGE),target/sound-bios-hda.wav,$(HDA_DEVICES))
	$(call SOUND_RUN,$(BIOS_TEST_IMAGE),target/sound-bios-q35-hda.wav,$(Q35_HDA_DEVICES))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call SOUND_RUN,$(UEFI_TEST_IMAGE),target/sound-uefi-ac97.wav,$(AC97_DEVICES))
	$(call SOUND_RUN,$(UEFI_TEST_IMAGE),target/sound-uefi-hda.wav,$(HDA_DEVICES))

# Framebuffer: usertest draws on /dev/fb0 (and a forked child through the
# inherited mapping, and a row with write()); QEMU screendumps taken at
# its markers must show that picture pixel for pixel, then the console
# back once it lets go (on BIOS: VGA text mode again, 720x400, with its
# font). BIOS gets Bochs VBE at exactly 960x720, UEFI the firmware's GOP
# mode.
FB_RUN = CMDLINE='saeos.tty=shared init=/test/bin/usertest -- fb $(3)' QEMU_TEST_EXPECT="$$(printf '%s\n' $(5) 'usertest: fb PASS')" \
	QEMU_TEST_SCREENDUMPS="$$(printf 'usertest: fb ready|%s\nusertest: fb released|%s' $(abspath $(2))-drawn.ppm $(abspath $(2))-console.ppm)" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py drawn $(2)-drawn.ppm $(3) && ./scripts/check-screen.py console $(2)-console.ppm $(4)" \
	$(USER_TEST_RUN) $(1) -m 2G
fb-test: initramfs-test
	./scripts/check-screen.py --self-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call FB_RUN,$(BIOS_TEST_IMAGE),target/fb-bios,960x720,720x400)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call FB_RUN,$(UEFI_TEST_IMAGE),target/fb-uefi,,,'Using firmware GOP framebuffer')

# Bad Apple's player on a generated clip (a square moving for 2 s, then a
# known last frame, over a 440 Hz tone): every frame drawn, under 100 ms
# behind the sound (`--check`), the last frame on screen pixel for pixel,
# and the tone recorded whole.
BADAPPLE_RUN = CMDLINE='init=/bin/badapple -- /test/clip.bav /test/clip.wav --check' \
	QEMU_TEST_EXPECT="$$(printf 'badapple: 61 frames\nbadapple: done')" \
	QEMU_TEST_SCREENDUMPS="badapple: done|$(abspath $(2))-final.ppm$(if $(3),|saeos-gpu)" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py bav-final $(2)-final.ppm && ./scripts/check-wav.py $(2).wav 440:2" \
	$(USER_TEST_RUN) $(1) -m 2G -audiodev wav,id=snd,path=$(2).wav $(AC97_DEVICES) $(3)
badapple-test: initramfs-test
	./scripts/bav.py --self-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test
	$(call BADAPPLE_RUN,$(BIOS_TEST_IMAGE),target/badapple-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test
	$(call BADAPPLE_RUN,$(UEFI_TEST_IMAGE),target/badapple-uefi)

# VirtIO uses its own scanout while the standard VGA/GOP console keeps drawing.
VIRTIO_GPU := -vga std -device virtio-gpu-pci$(COMMA)id=saeos-gpu$(COMMA)disable-legacy=on$(COMMA)xres=1024$(COMMA)yres=768
GPU_TARGET = $(abspath $(2))
GPU_FB_RUN = CMDLINE='saeos.tty=shared init=/test/bin/usertest -- fb-virtio' QEMU_TEST_EXPECT='usertest: fb PASS' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'usertest: fb console baseline|$(GPU_TARGET)-console-before.ppm' \
		'usertest: fb ready|$(GPU_TARGET)-console-during.ppm' 'usertest: fb ready|$(GPU_TARGET)-drawn.ppm|saeos-gpu' \
		'usertest: fb released|$(GPU_TARGET)-released.ppm|saeos-gpu' 'usertest: fbtest picture|$(GPU_TARGET)-fbtest.ppm|saeos-gpu')" \
	QEMU_TEST_POSTCHECK="cmp $(2)-drawn.ppm $(2)-released.ppm && \
		./scripts/check-screen.py drawn $(2)-drawn.ppm 1024x768 && \
		./scripts/check-screen.py fbtest $(2)-fbtest.ppm 1024x768 && \
		./scripts/check-screen.py console-active $(2)-console-during.ppm $(2)-console-before.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G $(VIRTIO_GPU)

virtio-gpu-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_FB_RUN,$(BIOS_TEST_IMAGE),target/virtio-gpu-bios)
	$(call BADAPPLE_RUN,$(BIOS_TEST_IMAGE),target/virtio-badapple-bios,$(VIRTIO_GPU))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_FB_RUN,$(UEFI_TEST_IMAGE),target/virtio-gpu-uefi)
	$(call BADAPPLE_RUN,$(UEFI_TEST_IMAGE),target/virtio-badapple-uefi,$(VIRTIO_GPU))

# Fixed PCI slots and distinct modes let the guest verify which node maps to which card.
MULTI_GPU_A_DEVICE := -device virtio-gpu-pci,id=saeos-gpu-a,addr=0x05,disable-legacy=on,xres=1024,yres=768
MULTI_GPU_A := -vga std -nic none $(MULTI_GPU_A_DEVICE)
MULTI_GPU_B = -device virtio-gpu$(1)-pci,id=saeos-gpu-b,addr=0x06,disable-legacy=on,xres=800,yres=600
MULTI_FB_TEST = saeos.tty=shared init=/test/bin/usertest
MULTI_FB_PASS := usertest: fb-multi PASS
MULTI_FB_READY := usertest: fb-multi both open
MULTI_FB_CLOSED := usertest: fb-multi A closed

define MULTI_FB_RUNS
	CMDLINE='$(MULTI_FB_TEST) -- fb-multi' QEMU_TEST_EXPECT='$(MULTI_FB_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: fb-multi console baseline|$(abspath $(2))-console-before.ppm' \
		'$(MULTI_FB_READY)|$(abspath $(2))-console-during.ppm' \
		'$(MULTI_FB_READY)|$(abspath $(2))-a.ppm|saeos-gpu-a' \
		'$(MULTI_FB_READY)|$(abspath $(2))-b.ppm|saeos-gpu-b' \
		'$(MULTI_FB_CLOSED)|$(abspath $(2))-a-closed.ppm|saeos-gpu-a' \
		'$(MULTI_FB_CLOSED)|$(abspath $(2))-b-updated.ppm|saeos-gpu-b' \
		'usertest: fb-multi fbtest B|$(abspath $(2))-fbtest-b.ppm|saeos-gpu-b')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-a.ppm 1024x768 ff0000 && \
		./scripts/check-screen.py solid $(2)-b.ppm 800x600 0000ff && \
		cmp $(2)-a.ppm $(2)-a-closed.ppm && ./scripts/check-screen.py solid $(2)-b-updated.ppm 800x600 00ff00 && \
		./scripts/check-screen.py fbtest $(2)-fbtest-b.ppm 800x600 && \
		./scripts/check-screen.py console-active $(2)-console-during.ppm $(2)-console-before.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=00:06.0 -- fb-multi swap' QEMU_TEST_EXPECT='$(MULTI_FB_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=boot -- fb-multi boot' QEMU_TEST_EXPECT='$(MULTI_FB_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=00:1f.7 saeos.test.fb-fail=00:05.0 -- fb-multi fault' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'fb: saeos.fb=00:1f.7 unavailable' 'invalid VirtIO GPU completion descriptor or length' '$(MULTI_FB_PASS)')" \
	QEMU_TEST_SCREENDUMPS='$(MULTI_FB_CLOSED)|$(abspath $(2))-b-after-fault.ppm|saeos-gpu-b' \
	QEMU_TEST_POSTCHECK='./scripts/check-screen.py solid $(2)-b-after-fault.ppm 800x600 00ff00' \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
endef

fb-multi-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call MULTI_FB_RUNS,$(BIOS_TEST_IMAGE),target/fb-multi-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call MULTI_FB_RUNS,$(UEFI_TEST_IMAGE),target/fb-multi-uefi)

MODESET_PASS := usertest: modeset PASS

define MODESET_RUNS
	CMDLINE='$(MULTI_FB_TEST) -- modeset' QEMU_TEST_EXPECT='$(MODESET_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: modeset wide red|$(abspath $(2))-red.ppm|saeos-gpu-a' \
		'usertest: modeset wide red|$(abspath $(2))-other-blue.ppm|saeos-gpu-b' \
		'usertest: modeset invalid preserved|$(abspath $(2))-invalid.ppm|saeos-gpu-a' \
		'usertest: modeset wide green|$(abspath $(2))-green.ppm|saeos-gpu-a' \
		'usertest: modeset wide green|$(abspath $(2))-other-green.ppm|saeos-gpu-b' \
		'usertest: modeset small yellow|$(abspath $(2))-yellow.ppm|saeos-gpu-a' \
		'usertest: modeset legacy restored|$(abspath $(2))-restored.ppm|saeos-gpu-a')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-red.ppm 1280x720 ff0000 && \
		./scripts/check-screen.py solid $(2)-other-blue.ppm 800x600 0000ff && \
		cmp $(2)-red.ppm $(2)-invalid.ppm && \
		./scripts/check-screen.py solid $(2)-green.ppm 1280x720 00ff00 && \
		./scripts/check-screen.py solid $(2)-other-green.ppm 800x600 00ff00 && \
		./scripts/check-screen.py solid $(2)-yellow.ppm 1024x768 ffff00 && \
		./scripts/check-screen.py solid $(2)-restored.ppm 1024x768 ffffff" \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.test.fb-fail=00:05.0 -- modeset fault' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'invalid VirtIO GPU completion descriptor or length' '$(MODESET_PASS)')" \
	QEMU_TEST_SCREENDUMPS='usertest: modeset fault isolated|$(abspath $(2))-fault.ppm|saeos-gpu-b' \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-fault.ppm 800x600 00ff00" \
	$(USER_TEST_RUN) $(1) -m 2G $(MULTI_GPU_A) $(call MULTI_GPU_B)
endef

modeset-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call MODESET_RUNS,$(BIOS_TEST_IMAGE),target/modeset-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call MODESET_RUNS,$(UEFI_TEST_IMAGE),target/modeset-uefi)

GPU_BATCH_A := -vga std -nic none -device '{"driver":"virtio-gpu-pci","id":"saeos-gpu-a","addr":"0x05","disable-legacy":"on","max_outputs":2,"outputs":[{"name":"Head A","xres":1024,"yres":768},{"name":"Head B","xres":800,"yres":600}]}'
GPU_BATCH_PASS := usertest: gpu modeset PASS

define GPU_BATCH_RUNS
	CMDLINE='$(MULTI_FB_TEST) saeos.test.gpu-delay=00:05.0 -- gpu-modeset' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: gpu modeset baseline|$(abspath $(2))-a-old.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset baseline|$(abspath $(2))-b-old.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset invalid preserved|$(abspath $(2))-a-invalid.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset invalid preserved|$(abspath $(2))-b-invalid.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset flipped|$(abspath $(2))-a-wide.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset flipped|$(abspath $(2))-b-new.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset restored|$(abspath $(2))-a-restored.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset restored|$(abspath $(2))-b-restored.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset one released|$(abspath $(2))-a-released.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset one released|$(abspath $(2))-b-still-drawing.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset async damage first|$(abspath $(2))-damage-first.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset async damage second|$(abspath $(2))-damage-second.ppm|saeos-gpu-a|0')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-a-old.ppm 1024x768 ff0000 && \
		./scripts/check-screen.py solid $(2)-b-old.ppm 800x600 0000ff && \
		cmp $(2)-a-old.ppm $(2)-a-invalid.ppm && cmp $(2)-b-old.ppm $(2)-b-invalid.ppm && \
		./scripts/check-screen.py solid $(2)-a-wide.ppm 1280x720 ffff00 && \
		./scripts/check-screen.py solid $(2)-b-new.ppm 800x600 00ff00 && \
		./scripts/check-screen.py solid $(2)-a-restored.ppm 1024x768 ffffff && \
		./scripts/check-screen.py solid $(2)-b-restored.ppm 800x600 0000ff && \
		cmp $(2)-a-restored.ppm $(2)-a-released.ppm && \
		./scripts/check-screen.py solid $(2)-b-still-drawing.ppm 800x600 ff00ff && \
		./scripts/check-screen.py split $(2)-damage-first.ppm 1280x720 204080 204080 ff0000 && \
		./scripts/check-screen.py split $(2)-damage-second.ppm 1280x720 112233 112233 00ff00" \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.test.gpu-delay=00:05.0 saeos.test.gpu-fail=00:05.0 -- gpu-modeset fault' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'invalid VirtIO GPU completion descriptor or length' '$(GPU_BATCH_PASS)')" \
	QEMU_TEST_SCREENDUMPS='usertest: gpu modeset fault isolated|$(abspath $(2))-other.ppm|saeos-gpu-b' \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py solid $(2)-other.ppm 800x600 9966ff" \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.test.gpu-reserve-fail=00:05.0 -- gpu-modeset reserve' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' \
		'usertest: gpu modeset reserve preserved|$(abspath $(2))-a-reserve.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset reserve preserved|$(abspath $(2))-b-reserve.ppm|saeos-gpu-a|1' \
		'usertest: gpu modeset reserve retry|$(abspath $(2))-a-retry.ppm|saeos-gpu-a|0' \
		'usertest: gpu modeset reserve retry|$(abspath $(2))-b-retry.ppm|saeos-gpu-a|1')" \
	QEMU_TEST_POSTCHECK="cmp $(2)-a-restored.ppm $(2)-a-reserve.ppm && cmp $(2)-b-restored.ppm $(2)-b-reserve.ppm && \
		cmp $(2)-a-wide.ppm $(2)-a-retry.ppm && cmp $(2)-b-new.ppm $(2)-b-retry.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=boot -- gpu-modeset boot' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
	CMDLINE='$(MULTI_FB_TEST) saeos.fb=00:06.0 -- gpu-modeset pci' QEMU_TEST_EXPECT='$(GPU_BATCH_PASS)' \
	$(USER_TEST_RUN) $(1) -m 2G $(GPU_BATCH_A) $(call MULTI_GPU_B)
endef

gpu-modeset-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_BATCH_RUNS,$(BIOS_TEST_IMAGE),target/gpu-modeset-bios)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu
	$(call GPU_BATCH_RUNS,$(UEFI_TEST_IMAGE),target/gpu-modeset-uefi)

VIRGL_TEST_DISPLAY ?= sdl,gl=core
# Realize the GL console first for SDL and leave the default NIC slot free.
VIRGL_GPU := -vga none $(call MULTI_GPU_B,-gl) -device VGA,addr=0x04 $(MULTI_GPU_A_DEVICE)
VIRGL_RUN = CMDLINE='$(MULTI_FB_TEST) saeos.test.virgl -- fb-multi virgl' QEMU_TEST_DISPLAY='$(VIRGL_TEST_DISPLAY)' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'virgl: 00:06.0 red and green readbacks PASS' '$(MULTI_FB_PASS)')" \
	$(USER_TEST_RUN) $(1) -m 2G -nic none $(VIRGL_GPU)

# QMP screendump can read the 2D surfaces. The GL scanout is a texture,
# so check the host's SET_SCANOUT trace alongside the guest's fenced commits.
define VIRGL_MODESET_RUN
	CMDLINE='$(MULTI_FB_TEST) saeos.test.virgl -- modeset virgl' QEMU_TEST_DISPLAY='$(VIRGL_TEST_DISPLAY)' \
	QEMU_TEST_EXPECT="$$(printf '%s\n' 'virgl: 00:06.0 red and green readbacks PASS' '$(MODESET_PASS)' \
		'virtio_gpu_cmd_set_scanout id 0, res 0x[3-9a-f][0-9a-f]*, w 1280, h 720' \
		'virtio_gpu_cmd_set_scanout id 0, res 0x[3-9a-f][0-9a-f]*, w 1024, h 768')" \
	$(USER_TEST_RUN) $(1) -m 2G -nic none $(VIRGL_GPU) -trace enable=virtio_gpu_cmd_set_scanout
endef

virtio-gpu-virgl-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu-virgl
	$(call VIRGL_RUN,$(BIOS_TEST_IMAGE))
	$(call VIRGL_MODESET_RUN,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,virtio-gpu-virgl
	$(call VIRGL_RUN,$(UEFI_TEST_IMAGE))
	$(call VIRGL_MODESET_RUN,$(UEFI_TEST_IMAGE))

# Bad Apple itself, from the original video (ffmpeg; not part of the
# tests): initramfs/badapple/ (git-ignored), played by `badapple`.
BAD_APPLE_SRC ?= ../bad-apple-terminal/data
badapple-data:
	./scripts/make-badapple.py $(BAD_APPLE_SRC) initramfs/badapple

# A hybrid ISO (scripts/make-iso.sh) that boots under BIOS and UEFI, as a
# CD or written to a USB stick, with CMDLINE built in. Its tools (GRUB,
# xorriso, mtools, dosfstools) come with `nix develop`.
.PHONY: compositor-test
define COMPOSITOR_RUN
	CMDLINE='saeos.test.seat-overflow init=/test/bin/usertest -- compositor' QEMU_TEST_EXPECT="$$(printf '%s\n' 'seat: activation survives input overflow' 'usertest: compositor PASS')" \
	QEMU_TEST_KEY_STEPS="$$(printf '%s\n' 'compositor: tty1 clients|ctrl-alt-f2' 'compositor: tty2 frame|x' 'compositor: tty2 key|ctrl-alt-f1')" \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'compositor: tty1 clients|$(abspath $(2))-clients.ppm|saeos-gpu-a' 'compositor: tty2 frame|$(abspath $(2))-tty2.ppm|saeos-gpu-a' 'compositor: tty1 resumed|$(abspath $(2))-resumed.ppm|saeos-gpu-a' 'compositor: tty1 console restored|$(abspath $(2))-text.ppm')" \
	QEMU_TEST_POSTCHECK="./scripts/check-screen.py split $(2)-clients.ppm 1024x768 ff0000 00ff00 && \
		./scripts/check-screen.py solid $(2)-tty2.ppm 1024x768 0000ff && \
		./scripts/check-screen.py split $(2)-resumed.ppm 1024x768 000000 00ff00 0000ff && \
		./scripts/check-screen.py console $(2)-text.ppm" \
	$(USER_TEST_RUN) $(1) -m 2G -vga std -nic none $(MULTI_GPU_A_DEVICE) $(3)
endef

compositor-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	$(call COMPOSITOR_RUN,$(BIOS_TEST_IMAGE),target/compositor-bios)
	CMDLINE='init=/test/bin/usertest -- local-backlog' QEMU_TEST_EXPECT='usertest: local backlog PASS' $(USER_TEST_RUN) $(BIOS_TEST_IMAGE) -m 2G -vga std -nic none
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(subst $(COMMA)keyboard,,$(UEFI_TEST_FEATURES)),usb-keyboard,user-test,virtio-gpu
	$(call COMPOSITOR_RUN,$(UEFI_TEST_IMAGE),target/compositor-uefi,-device qemu-xhci$(COMMA)id=xhci -device usb-kbd$(COMMA)bus=xhci.0$(COMMA)usb_version=1)

.PHONY: gpu-topology-test
gpu-topology-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,virtio-gpu
	CMDLINE='$(MULTI_FB_TEST) -- gpu-topology' QEMU_TEST_EXPECT='usertest: gpu topology PASS' \
	QEMU_TEST_DISPLAY=dbus QEMU_TEST_DBUS_RESIZE="$$(printf '%s\n' 'usertest: gpu topology waiting for connection|2 800 600' 'usertest: gpu topology waiting for resize|1 1152 864')" \
	QEMU_TEST_SCREENDUMPS="$$(printf '%s\n' 'usertest: gpu topology resized|$(abspath target/topology-resized.ppm)|saeos-gpu-a|0' 'usertest: gpu topology resized|$(abspath target/topology-connected.ppm)|saeos-gpu-a|1')" \
	QEMU_TEST_POSTCHECK='./scripts/check-screen.py solid target/topology-resized.ppm 1152x864 663399 && ./scripts/check-screen.py solid target/topology-connected.ppm 1024x768 408080' \
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) dbus-run-session -- ./scripts/run-qemu-test.sh $(BIOS_TEST_IMAGE) -m 2G -vga std -nic none $(MULTI_GPU_A_DEVICE),max_outputs=2
