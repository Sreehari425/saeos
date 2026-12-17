# User programs, built for the SaeOS target (userspace/x86_64-saeos.json:
# static, SSE, linked with userspace/user.ld) with core and alloc built from
# source; installed by initramfs.toml. Each must be a static executable
# whose entry point is in its executable segment.
USER_PROGRAMS := hello usertest init getty login sh sshd coreutils
# The executables they produce (checked, and installed by initramfs.toml).
USER_BINARIES := sysctl hello usertest init getty login sh sshd ls cat echo mkdir rm mv ln mount umount sync stat id true false clear chvt chsh su lspci sleep play fbinfo fbtest modetest badapple ping ip curl
USER_TARGET := userspace/x86_64-saeos.json
USER_BUILD = cargo build --release -Zjson-target-spec \
	-Zbuild-std=core,alloc -Zbuild-std-features=compiler-builtins-mem \
	--target $(USER_TARGET)
userspace:
	$(USER_BUILD) $(addprefix -p ,$(USER_PROGRAMS))
	@for program in $(USER_BINARIES); do \
		./scripts/check-user-elf.sh target/x86_64-saeos/release/$$program || exit 1; \
	done
