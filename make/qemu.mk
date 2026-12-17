QEMU_ARGS ?=
# A sound card to hear: `make run SOUND=pipewire` (or pa, alsa, sdl, ...)
# adds a card played through that QEMU audio backend: AC'97, or HD Audio
# with SOUND_CARD=hda.
SOUND ?=
SOUND_CARD ?= ac97
# KVM: guests run on the host CPU instead of being emulated (TCG), many
# times faster. On wherever the host has /dev/kvm; `KVM=false` emulates.
KVM_AVAILABLE := $(if $(wildcard /dev/kvm),true,false)
KVM ?= $(KVM_AVAILABLE)
ifeq ($(KVM),true)
ifneq ($(KVM_AVAILABLE),true)
$(error KVM=true, but this host has no /dev/kvm (use KVM=false))
endif
ACCEL_ARGS := -accel kvm
else ifeq ($(KVM),false)
ACCEL_ARGS :=
else
$(error KVM must be true or false, not '$(KVM)')
endif
# Memory for `make run*`: QEMU's default 128 MiB is too little for a big
# initramfs (UEFI needs it in one piece, and the kernel unpacks a copy).
# QEMU_ARGS come after it, so `QEMU_ARGS="-m 4G"` still wins.
RUN_MEM ?= 1G
COMMA := ,
AC97_DEVICES = -device AC97$(COMMA)audiodev=snd
HDA_DEVICES = -device intel-hda -device hda-output$(COMMA)audiodev=snd
SOUND_DEVICES = $(if $(filter hda,$(SOUND_CARD)),$(HDA_DEVICES),$(AC97_DEVICES))
SOUND_ARGS = $(if $(SOUND),-audiodev $(SOUND)$(COMMA)id=snd $(SOUND_DEVICES))
