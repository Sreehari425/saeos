# Fixed test and benchmark machines only.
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
DEV_RUN_MEM = $(if $(filter file,$(origin RUN_MEM)),4G,$(RUN_MEM))
DEV_RNG ?= -object rng-random,id=devrng,filename=/dev/urandom -device virtio-rng-pci,rng=devrng,disable-legacy=on
MULTI_GPU_A_DEVICE := -device virtio-gpu-pci,id=saeos-gpu-a,addr=0x05,disable-legacy=on,xres=1024,yres=768
MULTI_GPU_B = -device virtio-gpu$(1)-pci,id=saeos-gpu-b,addr=0x06,disable-legacy=on,xres=800,yres=600
VIRGL_GPU := -vga none $(call MULTI_GPU_B,-gl) -device VGA,addr=0x04 $(MULTI_GPU_A_DEVICE)
