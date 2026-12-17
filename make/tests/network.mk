# IPv4 client regressions use the emulated 82540EM and an isolated user network.
NET_NIC := -device e1000,netdev=saenet,mac=52:54:00:12:34:56
NET_USER := -netdev user,id=saenet,restrict=on,ipv6=off $(NET_NIC)
# Slirp omits the gateway and DNS options when restrict=on.
NET_DHCP := -netdev user,id=saenet,ipv6=off $(NET_NIC)
NET_STATIC := net=static net.addr=10.0.2.15/24 net.gateway=10.0.2.2
NET_INIT := init=/test/bin/usertest -- net
NET_EXPECT := usertest: net PASS

define net_tests
	CMDLINE='$(NET_STATIC) $(NET_INIT) static' QEMU_TEST_EXPECT="$$(printf '3 packets transmitted, 3 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(NET_USER)
	CMDLINE='$(NET_INIT) dhcp' QEMU_TEST_EXPECT="$$(printf '3 packets transmitted, 3 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(NET_DHCP)
	CMDLINE='$(NET_STATIC) $(NET_INIT) timeout' QEMU_TEST_EXPECT="$$(printf '1 packets transmitted, 0 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(NET_USER)
endef

net-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	$(call net_tests,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	$(call net_tests,$(UEFI_TEST_IMAGE))

# The DNS fixture uses a private inherited socket, with no external resolver.
define net_peer_test
	CMDLINE='net=static net.addr=192.0.2.15/24 net.dns=192.0.2.53 $(NET_INIT) $(or $(2),hostname)' \
	    QEMU_TEST_TIMEOUT=25 QEMU_TEST_EXPECT="$$(printf 'PING ping[.]test [(]192[.]0[.]2[.]2[)]\n1 packets transmitted, 1 received\n$(NET_EXPECT)$(if $(2),\nusertest: rng ready)')" \
	    INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/net-peer.py ./scripts/run-qemu-test.sh $(1) -m 2G $(or $(3),-cpu max)
endef

net-peer-test: net-test
	$(call net_peer_test,$(BIOS_TEST_IMAGE))
	$(call net_peer_test,$(UEFI_TEST_IMAGE))

# A local HTTP server and a localhost-only forwarding rule exercise both TCP directions.
define tcp_test
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/tcp-test.py ./scripts/run-qemu-test.sh $(1) -m 2G $(or $(2),-cpu max)
endef

tcp-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	$(call tcp_test,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	$(call tcp_test,$(UEFI_TEST_IMAGE))

ssh-test: initramfs-test
	python3 scripts/test_ssh_probe.py
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/ssh-test.py $(BIOS_TEST_IMAGE)
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000
	INITRAMFS=$(INITRAMFS_TEST_IMAGE) python3 ./scripts/ssh-test.py $(UEFI_TEST_IMAGE)

RNG_NO_CPU := -cpu max$(COMMA)-rdrand
RNG_VIRTIO := $(RNG_NO_CPU) -object rng-random$(COMMA)id=hostrng$(COMMA)filename=/dev/urandom -device virtio-rng-pci$(COMMA)rng=hostrng$(COMMA)disable-legacy=on

define rng_tests
	CMDLINE='init=/test/bin/usertest -- rng' QEMU_TEST_TIMEOUT=25 QEMU_TEST_EXPECT='usertest: rng ready' $(USER_TEST_RUN) $(1) -m 2G -cpu max -nic none
	$(call net_peer_test,$(1),hostname-rng,$(RNG_VIRTIO))
	$(call tcp_test,$(1),$(RNG_VIRTIO))
	CMDLINE='$(NET_INIT) dhcp-no-rng' QEMU_TEST_TIMEOUT=25 QEMU_TEST_EXPECT="$$(printf 'usertest: rng unavailable\n3 packets transmitted, 3 received\n$(NET_EXPECT)')" $(USER_TEST_RUN) $(1) -m 2G $(RNG_NO_CPU) $(NET_DHCP)
endef

rng-test: initramfs-test
	cargo build -p $(KERNEL) --target $(BIOS_TARGET) --features $(BIOS_TEST_FEATURES),user-test,e1000,virtio-rng
	$(call rng_tests,$(BIOS_TEST_IMAGE))
	cargo build -p $(KERNEL) --target $(UEFI_TARGET) --features $(UEFI_TEST_FEATURES),user-test,e1000,virtio-rng
	$(call rng_tests,$(UEFI_TEST_IMAGE))
