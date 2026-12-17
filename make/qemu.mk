QEMU_ARGS ?=
# A sound card to hear: `make run SOUND=pipewire` (or pa, alsa, sdl, ...)
# adds a card played through that QEMU audio backend: AC'97, or HD Audio
# with SOUND_CARD=hda.
SOUND ?=
SOUND_CARD ?= ac97
# KVM: guests run on the host CPU instead of being emulated (TCG), many
# times faster. On wherever the host has /dev/kvm; `KVM=false` emulates.
KVM_AVAILABLE := $(shell test -r /dev/kvm && test -w /dev/kvm && echo true || echo false)
KVM ?= $(KVM_AVAILABLE)
ifeq ($(KVM),true)
ifneq ($(KVM_AVAILABLE),true)
ACCEL_ARGS = $(error KVM=true, but this host has no /dev/kvm (use KVM=false))
else
ACCEL_ARGS := -accel kvm
endif
else ifeq ($(KVM),false)
ACCEL_ARGS :=
else
ACCEL_ARGS = $(error KVM must be true or false, not '$(KVM)')
endif
# Legacy memory setting for tests and benchmarks.
RUN_MEM ?= 1G
COMMA := ,
AC97_DEVICES = -device AC97$(COMMA)audiodev=snd
HDA_DEVICES = -device intel-hda -device hda-output$(COMMA)audiodev=snd
SOUND_DEVICES = $(if $(filter hda,$(SOUND_CARD)),$(HDA_DEVICES),$(AC97_DEVICES))
SOUND_ARGS = $(if $(SOUND),-audiodev $(SOUND)$(COMMA)id=snd $(SOUND_DEVICES))
DEV_RUN_MEM = $(if $(filter file,$(origin RUN_MEM)),4G,$(RUN_MEM))
DEV_RNG ?= -object rng-random,id=devrng,filename=/dev/urandom -device virtio-rng-pci,rng=devrng,disable-legacy=on
MULTI_GPU_A_DEVICE := -device virtio-gpu-pci,id=saeos-gpu-a,addr=0x05,disable-legacy=on,xres=1024,yres=768
MULTI_GPU_B = -device virtio-gpu$(1)-pci,id=saeos-gpu-b,addr=0x06,disable-legacy=on,xres=800,yres=600
VIRGL_GPU := -vga none $(call MULTI_GPU_B,-gl) -device VGA,addr=0x04 $(MULTI_GPU_A_DEVICE)

# Interactive hardware only. Tests compose their own device lists.
BOOT ?= uefi
MEM ?= $(if $(filter file,$(origin RUN_MEM)),2G,$(RUN_MEM))
SMP ?= 1
GPU ?= virtio
GPU_DISPLAY ?= sdl,gl=core
NET ?= e1000
RNG ?= true

DISPLAY_virtio = -vga std $(MULTI_GPU_A_DEVICE)
DISPLAY_virgl = -display '$(GPU_DISPLAY)' $(VIRGL_GPU)
DISPLAY_gop = -vga std
DISPLAY_none = -vga none -display none
NETWORK_e1000 = -nic user,model=e1000
NETWORK_none = -nic none
LAUNCH_ARGS = -m $(MEM) -smp $(SMP) $(ACCEL_ARGS) $(DEBUG_CPU) \
	$(DISPLAY_$(GPU)) $(NETWORK_$(NET)) $(if $(filter true,$(RNG)),$(DEV_RNG)) \
	$(DISK_ARGS) $(SOUND_ARGS) $(if $(filter debug,$@),-S -gdb tcp:127.0.0.1:1234 -no-shutdown) $(QEMU_ARGS)

# Compare against the features resolved after olddefconfig, without adding any.
LAUNCH_DRIVERS = serial keyboard rtc gpm $(if $(filter uefi,$(BOOT)),framebuffer,vga-text) \
	$(if $(filter virtio virgl,$(GPU)),virtio-gpu) $(if $(filter virgl,$(GPU)),virtio-gpu-virgl) \
	$(filter e1000,$(NET)) $(if $(filter true,$(RNG)),virtio-rng) $(if $(DISK_ENABLED),virtio-blk) \
	$(if $(SOUND),$(SOUND_CARD)) $(if $(filter-out 1,$(SMP)),smp)
